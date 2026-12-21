// Copyright 2026 The Matrix.org Foundation C.I.C.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for that specific language governing permissions and
// limitations under the License.

//! A subscriber for `tracing` that handles logs from the Matrix Rust SDK.
//!
//! The SDK's logging needs are a bit different to the typical `tracing`
//! application: we need to
//!
//! - separate out logs from different accounts (for privacy/compliance reasons)
//! - potentially send logs to multiple destinations depending on configuration
//! - dynamically reload log configuration at runtime, if necessary
//! - (probably other stuff too)
//!
//! While it is theoretically possible to do lots of this with the
//! `tracing-subscriber` `Layer` abstraction (and its various trimmings), it
//! gets confusing quite quickly, and e.g. logging to different accounts where
//! the accounts may be added and removed at runtime is tricky to easily
//! do without a hefty dollop of bodging.
//!
//! This module therefore implements our own `SdkLogger` subscriber, which wraps
//! a `tracing` `Subscriber` (usually just a `Registry`, but we can also stick
//! the sentry Layer on top of it if necessary) with inlined logic to handle all
//! of these various things. It is hoped that this is simpler to understand and
//! maintain than cobbling together a towering heap of `tracing` abstractions!

use std::{
    backtrace::Backtrace,
    fmt,
    fmt::Debug,
    io::Write,
    sync::{Arc, Mutex},
    thread,
};

use tracing::{Level, error};
use tracing_core::{
    Event, Field, Metadata, Subscriber,
    field::Visit,
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{
    field::RecordFields,
    fmt::{
        FormatFields, FormattedFields,
        format::{DefaultFields, Writer as TracingFmtWriter},
        time::FormatTime,
    },
    registry::LookupSpan,
};

use crate::platform::{LogTarget, writer::MultiAccountWriter};

/// A magic span name that causes the `SdkLogger` to consider all logs within
/// that span to pertain to the account and device ids attached to the span.
///
/// Spans with this name should have two string fields, `user_id` and
/// `device_id`. Other fields will be ignored (and generate a stderr log message
/// at runtime).
pub const MULTI_ACCOUNT_SPAN_NAME: &str = "__current_account";
/// The span name used by the `SdkLogger`'s panic hook to log panic details.
pub const PANIC_SPAN_NAME: &str = "__rust_panic";

/// A tracing `Subscriber` that handles Matrix SDK logs, including logs from
/// multiple accounts.
pub struct SdkLogger<S> {
    inner: S,
    log_levels: Vec<(LogTarget, Level)>,
    writer: Option<Arc<Mutex<MultiAccountWriter>>>,
    log_to_stderr: bool,
}

impl<S> SdkLogger<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    /// Create a new `SdkLogger`.
    pub fn new(
        inner: S,
        log_levels: Vec<(LogTarget, Level)>,
        writer: Option<Arc<Mutex<MultiAccountWriter>>>,
        log_to_stderr: bool,
    ) -> Self {
        Self::register_panic_hook();

        Self { inner, log_levels, writer, log_to_stderr }
    }

    /// Register a panic hook to log panics with `tracing`.
    ///
    /// The logged panic event has a `name` of `PANIC_SPAN_NAME`, guaranteeing
    /// it will be logged. The panics are logged in a similar format to the
    /// standard library's default panic hook. Backtraces are always
    /// captured, regardless of the value of `RUST_BACKTRACE`.
    fn register_panic_hook() {
        std::panic::set_hook(Box::new(|info| {
            // No need to do unsafe setenv when this method exists!
            let backtrace = Backtrace::force_capture();

            let thread = thread::current();

            let location = match info.location() {
                Some(loc) => format_args!("{}:{}", loc.file(), loc.line()),
                None => format_args!("<unknown location>"),
            };

            let msg = match info.payload().downcast_ref::<&'static str>() {
                Some(s) => *s,
                None => match info.payload().downcast_ref::<String>() {
                    Some(s) => &**s,
                    None => "Box<Any>",
                },
            };

            // Mimic the default panic hook format as best we can.
            error!(
                name: PANIC_SPAN_NAME,
                "thread '{}' ({:?}) panicked at {}:\n{}\n{}",
                thread.name().unwrap_or("<unknown>"),
                thread.id(),
                location,
                msg,
                backtrace
            );
        }))
    }

    /// Format the `event` as a log line. Returns a tuple of the timestamp bit,
    /// and the main log line bit (to enable the former to be skipped for
    /// log destinations that don't need them).
    ///
    /// This method mainly exists so we can use `?` with all the `fmt::Result`s
    /// everywhere.
    fn format_event(&self, event: &Event<'_>) -> Result<FormattedEvent, fmt::Error> {
        let meta = event.metadata();

        let mut timestamp_and_level = String::new();
        let mut timestamp_w = TracingFmtWriter::new(&mut timestamp_and_level);

        format_timestamp(&mut timestamp_w)?;
        timestamp_w.write_char(' ')?;

        // For info and warn, add a padding space to the left
        write!(timestamp_w, "{:>5} ", meta.level())?;

        let mut formatted_line = String::new();
        let mut line_w = TracingFmtWriter::new(&mut formatted_line);

        write!(line_w, "{}: ", meta.target())?;

        DefaultFields::new().format_fields(line_w, event)?;
        // The function signature of `format_fields` precludes sharing the
        // writer, so we have to recreate it... Just tracing things, I
        // suppose.
        let mut line_w = TracingFmtWriter::new(&mut formatted_line);

        if let Some(filename) = meta.file() {
            line_w.write_str(" | ")?;
            write_filename(&mut line_w, filename)?;
            if let Some(line_number) = meta.line() {
                write!(line_w, ":{line_number}")?;
            }
        }

        // Look up the current span (if there is one) and print them to the log
        // line. Along the way, if we encounter a span with account
        // details, store them.
        let mut account_details = None;

        if let Some(span_ref) =
            self.inner.current_span().into_inner().and_then(|(id, _)| self.inner.span(&id))
        {
            let scope = span_ref.scope();

            line_w.write_str(" | spans: ")?;

            let mut first = true;

            for span in scope.from_root() {
                if let Some(details) = span.extensions().get::<AccountDetails>() {
                    account_details = Some(details.clone());
                    // Don't log the account details as part of the span tree.
                    continue;
                }

                if !first {
                    line_w.write_str(" > ")?;
                }

                first = false;

                write!(line_w, "{}", span.name())?;

                if let Some(fields) = &span.extensions().get::<FormattedFields<DefaultFields>>()
                    && !fields.is_empty()
                {
                    write!(line_w, "{{{fields}}}")?;
                }
            }
        }

        Ok(FormattedEvent {
            timestamp_and_level,
            line: formatted_line,
            destination: account_details,
        })
    }
}

fn format_timestamp(writer: &mut tracing_subscriber::fmt::format::Writer<'_>) -> std::fmt::Result {
    if tracing_subscriber::fmt::time::SystemTime.format_time(writer).is_err() {
        writer.write_str("<unknown time>")?;
    }
    Ok(())
}

fn write_filename(
    writer: &mut tracing_subscriber::fmt::format::Writer<'_>,
    filename: &str,
) -> std::fmt::Result {
    const CRATES_IO_PATH_MATCHER: &str = ".cargo/registry/src/index.crates.io";
    let crates_io_filename = filename
        .split_once(CRATES_IO_PATH_MATCHER)
        .and_then(|(_, rest)| rest.split_once('/').map(|(_, rest)| rest));

    if let Some(filename) = crates_io_filename {
        writer.write_str("<crates.io>/")?;
        writer.write_str(filename)
    } else {
        writer.write_str(filename)
    }
}

struct FormattedEvent {
    timestamp_and_level: String,
    line: String,
    destination: Option<AccountDetails>,
}

impl<S> Subscriber for SdkLogger<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        // The special account details span is always enabled.
        if metadata.name() == MULTI_ACCOUNT_SPAN_NAME {
            return true;
        }
        // Panics are also always logged.
        if metadata.name() == PANIC_SPAN_NAME {
            return true;
        }
        // Otherwise, check our configured log levels.
        for (target, level) in self.log_levels.iter() {
            if metadata.target().starts_with(target.as_str()) && metadata.level() >= level {
                return true;
            }
        }
        // Nothing matched; disable this callsite.
        false
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let id = self.inner.new_span(span);
        let span_ref = self.inner.span(&id).unwrap();

        // If the span holds account details, record them in an account details
        // extension. Otherwise, format all the fields and store them in
        // a `FormattedFields`.
        if span.metadata().name() == MULTI_ACCOUNT_SPAN_NAME {
            let account_details = AccountDetails::new_from_fields(&span);
            span_ref.extensions_mut().insert(account_details);
        } else {
            let mut ff = FormattedFields::<DefaultFields>::new(String::new());
            // Encountering an error inside the logging machinery itself is kind
            // of unfortunate. Just ignore these (we don't even get
            // any error information anyway).
            let _ = DefaultFields::new().format_fields(ff.as_writer(), span);
            span_ref.extensions_mut().insert(ff);
        }

        id
    }

    fn record(&self, id: &Id, values: &Record<'_>) {
        self.inner.record(id, values);

        // Update any span extensions that we added earlier with the new values
        // to record.
        if let Some(span_ref) = self.inner.span(id) {
            if let Some(ad) = span_ref.extensions_mut().get_mut::<AccountDetails>() {
                ad.extend_with(values);
            }

            if let Some(ff) = span_ref.extensions_mut().get_mut::<FormattedFields<DefaultFields>>()
            {
                let _ = DefaultFields::new().format_fields(ff.as_writer(), values);
            }
        }
    }

    fn record_follows_from(&self, span: &Id, follows: &Id) {
        self.inner.record_follows_from(span, follows);
    }

    fn event(&self, event: &Event<'_>) {
        let Ok(FormattedEvent { timestamp_and_level, line, destination }) =
            self.format_event(event)
        else {
            return;
        };

        if self.log_to_stderr {
            let prefix = match &destination {
                Some(AccountDetails { user_id: Some(u), device_id: Some(d) }) => {
                    format!("({u} device {d}) ")
                }
                Some(AccountDetails { user_id: Some(u), device_id: None }) => {
                    format!("({u}) ")
                }
                _ => String::new(),
            };
            eprintln!("{timestamp_and_level} {prefix}{line}");
        }

        // TODO(eta): figure out a decent solution for android logcat

        if let Some(w) = self.writer.as_ref() {
            let mut _writer = w.lock().unwrap();
            let writer = match _writer.make_writer(destination) {
                Ok(w) => w,
                Err(e) => {
                    eprintln!("[SdkLogger] failed to make writer: {e}");
                    return;
                }
            };

            // Write out the log line!
            if let Err(e) = writer
                .write_all(timestamp_and_level.as_bytes())
                .and_then(|()| writer.write_all(line.as_bytes()))
            {
                eprintln!("[SdkLogger] failed to write log line: {e}");
            }
        }
    }

    fn enter(&self, span: &Id) {
        self.inner.enter(span);
    }

    fn exit(&self, span: &Id) {
        self.inner.exit(span);
    }
}

/// Details of the currently-active user account for a logging span.
#[derive(Default, Clone, Eq, PartialEq, Hash, Debug)]
pub(super) struct AccountDetails {
    /// The user's matrix id.
    pub(super) user_id: Option<String>,
    /// The user's device id.
    pub(super) device_id: Option<String>,
}

impl AccountDetails {
    /// Make a new `AccountDetails` using the field values in `values`.
    fn new_from_fields(values: &impl RecordFields) -> Self {
        let mut ret = Self::default();
        ret.extend_with(values);
        ret
    }

    /// Add the information in the field `values` to this set of account
    /// details.
    fn extend_with(&mut self, values: &impl RecordFields) {
        values.record(&mut AccountDetailsVisitor { out: self });
    }
}

/// A visitor to extract user and device ID details from a multi-account span.
struct AccountDetailsVisitor<'a> {
    out: &'a mut AccountDetails,
}

impl<'a> Visit for AccountDetailsVisitor<'a> {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "user_id" {
            self.out.user_id = Some(value.to_owned());
        }
        if field.name() == "device_id" {
            self.out.device_id = Some(value.to_owned());
        }
    }

    // This is a required method, but if we're getting called, someone's made a
    // span with a weird field, so complain to hopefully alert the
    // programmer to their mistake.
    fn record_debug(&mut self, field: &Field, _: &dyn Debug) {
        eprintln!(
            "[SdkLogger] AccountDetailsVisitor::record_debug called with field {}",
            field.name()
        );
    }
}
