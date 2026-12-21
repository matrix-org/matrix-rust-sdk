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

//! Tools for writing per-account log files, with automatic rotation and garbage
//! collection.

use std::{
    collections::{HashMap, hash_map::Entry},
    fmt::Display,
    fs,
    fs::{File, OpenOptions},
    io,
    io::Write,
    mem,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use jiff::{
    RoundMode, Span, ToSpan, Unit, ZonedDateTime,
    civil::{DateTime, DateTimeRound},
};

use crate::platform::{TracingFileConfiguration, subscriber::AccountDetails};

/// Characters that should not be in filenames.
const BAD_CHARACTERS: [char; 2] = ['/', '\\'];

/// How frequently to rotate the logs.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct RotationFrequency(Unit);

/// Get a timespan representing one of whatever `unit` is.
///
/// Quite why this isn't a native `jiff` function eludes me, but here we are.
fn one_unit(unit: Unit) -> Span {
    match unit {
        Unit::Year => 1.year(),
        Unit::Month => 1.month(),
        Unit::Week => 1.week(),
        Unit::Day => 1.day(),
        Unit::Hour => 1.hour(),
        Unit::Minute => 1.minute(),
        Unit::Second => 1.second(),
        Unit::Millisecond => 1.millisecond(),
        Unit::Microsecond => 1.microsecond(),
        Unit::Nanosecond => 1.nanosecond(),
    }
}

impl RotationFrequency {
    /// Rotate the logs hourly.
    pub const HOURLY: Self = Self(Unit::Hour);

    /// Get the start and end of the current time period in this rotation
    /// frequency.
    ///
    /// For example, if the logs should rotate hourly, this will be the start
    /// and end of the current hour.
    fn current_rotation(&self, now: DateTime) -> (DateTime, DateTime) {
        let start = now
            .round(DateTimeRound::new().smallest(self.0).mode(RoundMode::Floor))
            .expect("datetime calculation error in MultiAccountLogger");
        let end = now + one_unit(self.0);

        (start, end)
    }

    /// Format a time according to this rotation frequency, such that times from
    /// different time periods have different formatted values.
    fn format_time(&self, now: DateTime) -> impl Display {
        now.strftime(match self.0 {
            Unit::Year => "%Y",
            Unit::Month => "%Y-%m",
            Unit::Week => "%G-W%V",
            Unit::Day => "%Y-%m-%d",
            Unit::Hour => "%Y-%m-%d-%H-%M",
            Unit::Minute => "%Y-%m-%d-%H-%M",
            // using any of the rest of these will lead to misery anyway
            _ => "%Y-%m-%d-%H-%M-%S",
        })
    }
}

pub struct MultiAccountWriter {
    /// The currently open log files, indexed by account information.
    ///
    /// `None` denotes the "catchall log destination", to be used when log
    /// messages don't specify any account information.
    ///
    /// When we try and log information for a new `AccountDetails`, this map is
    /// consulted and a new file opened if one doesn't yet exist.
    ///
    /// FIXME(eta): In future, this could maybe just be a pure hash without
    /// storing the actual             details to save a small bit of
    /// memory.
    files: HashMap<Option<AccountDetails>, File>,
    /// The start and end of the current rotation period. This is used to
    /// determine when to rotate the log files.
    ///
    /// Storing the start is important because the clock may jump backwards
    /// (especially with e.g. daylight savings time).
    current_rotation: (DateTime, DateTime),
    /// How frequently to rotate log files.
    rotation_frequency: RotationFrequency,
    /// How many bytes on disk log files currently use.
    size_used: u64,

    /// The path under which log files are stored.
    base_path: PathBuf,
    /// A prefix prepended to all log files we create. Files without the prefix
    /// will be ignored.
    file_prefix: String,
    /// A suffix prepended to all log files we create. Files without the suffix
    /// will be ignored.
    file_suffix: String,
    /// A maximum age for each log file. Files older than this will be deleted
    /// at rotation time.
    max_age: Option<Duration>,
    /// The maximum amount of disk space in bytes that all log files should take
    /// up.
    ///
    /// If more bytes than this are used, log files will be deleted,
    /// oldest-first.
    max_size_bytes: Option<u64>,
}

impl MultiAccountWriter {
    /// Create a new `MultiAccountLogger` from the provided configuration.
    pub fn new(config: TracingFileConfiguration) -> io::Result<Self> {
        let mut ret = Self::new_inner(config);
        ret.rotate()?;

        Ok(ret)
    }

    /// Reconfigure the writer with the new configuration.
    pub fn reconfigure(&mut self, config: TracingFileConfiguration) -> io::Result<()> {
        let new = Self::new_inner(config);
        let _ = mem::replace(self, new);
        self.rotate()?;

        Ok(())
    }

    fn new_inner(config: TracingFileConfiguration) -> Self {
        Self {
            files: HashMap::new(),
            current_rotation: (Default::default(), Default::default()),
            // FIXME(eta): maybe make this configurable? It wasn't before!
            rotation_frequency: RotationFrequency::HOURLY,
            size_used: 0,
            base_path: config.path.into(),
            file_prefix: config.file_prefix,
            file_suffix: config.file_suffix.unwrap_or_else(|| ".log".to_owned()),
            max_age: config.max_age_seconds.map(Duration::from_secs),
            max_size_bytes: config.max_total_size_bytes,
        }
    }

    /// Obtain a writer for the provided set of account details.
    pub fn make_writer(
        &mut self,
        for_details: Option<AccountDetails>,
    ) -> io::Result<&mut impl Write> {
        if self.should_rotate() {
            self.rotate()?;
        }

        // This awkward construction is due to the borrow checker. We need to
        // use the Entry API in order to return a value that has the
        // lifetime of `&mut self`, but we also want to be able to call
        // `format_file_path` (the `self` borrow of which would conflict with
        // the live entry value). So we check wheher we'll need the new
        // file path in advance and construct it if so.

        let new_path =
            (!self.files.contains_key(&for_details)).then(|| self.format_file_path(&for_details));

        match self.files.entry(for_details) {
            Entry::Occupied(o) => Ok(o.into_mut()),
            Entry::Vacant(v) => {
                let file = OpenOptions::new().create(true).append(true).open(new_path.unwrap())?;
                Ok(v.insert(file))
            }
        }
    }

    /// Calculate a file path to use for logs for the provided account in the
    /// current rotation.
    fn format_file_path(&self, for_details: &Option<AccountDetails>) -> PathBuf {
        let details_part = match for_details {
            Some(AccountDetails { user_id: Some(u), device_id: None }) => {
                format_args!("-{}", u.replace(BAD_CHARACTERS, "_"))
            }
            Some(AccountDetails { user_id: Some(u), device_id: Some(d) }) => format_args!(
                "-{}-{}",
                u.replace(BAD_CHARACTERS, "_"),
                d.replace(BAD_CHARACTERS, "_")
            ),
            _ => format_args!(""),
        };

        let time = self.rotation_frequency.format_time(self.current_rotation.0);
        let filename = format!("{}{}-{}{}", self.file_prefix, details_part, time, self.file_suffix);

        self.base_path.join(filename)
    }

    /// Check to see whether it's time to rotate the log files.
    fn should_rotate(&self) -> bool {
        let now = ZonedDateTime::now().datetime();

        // Rotate if we are no longer within our time range.
        !(now > self.current_rotation.0 && now < self.current_rotation.1)
    }

    /// Rotate the log files. This closes all the open files, recalculates the
    /// current time period, and enforces the configured maximum log file
    /// size and age limits if they exist.
    fn rotate(&mut self) -> io::Result<()> {
        // Close all the open files in an orderly fashion (since they're now
        // going to be out of date). This also conveniently
        // garbage-collects no longer used accounts.
        for (_, file) in self.files.drain() {
            file.sync_all()?;
        }

        // Update our current rotations.
        let now = ZonedDateTime::now().datetime();
        self.current_rotation = self.rotation_frequency.current_rotation(now);

        // Read our logging directory to figure out what files we can prune.
        let mut current_total_size = 0u64;
        let mut files = fs::read_dir(&self.base_path)?
            .filter_map(|ent| {
                let entry = ent.ok()?;
                let kind = entry.file_type().ok()?;
                // We shouldn't use any non-UTF-8 characters in our own
                // filenames, so we can safely ignore anything
                // that isn't valid as a &str.
                let os_filename = entry.file_name();
                let filename = os_filename.to_str()?;

                // Ignore non-files and symlinks (we don't make these).
                if !kind.is_file() || kind.is_symlink() {
                    return None;
                }

                // Ignore files that don't match our configuration.
                if !(filename.starts_with(&self.file_prefix)
                    && filename.ends_with(&self.file_suffix))
                {
                    return None;
                }

                let metadata = entry.metadata().ok()?;
                let ctime = metadata.created().ok()?;
                let size = metadata.size();

                current_total_size += size;

                Some((entry.path(), size, ctime))
            })
            .collect::<Vec<_>>();

        // Sort by creation time, so that we can delete in this order.
        files.sort_by_key(|&(_, _, ctime)| ctime);

        let time_cutoff = self.max_age.map(|max| SystemTime::now() - max);

        for (path, size, ctime) in files.iter() {
            let delete_for_size = self
                .max_size_bytes
                .map(|configured_total| current_total_size > configured_total)
                .unwrap_or(false);
            let delete_for_time =
                time_cutoff.as_ref().map(|cutoff| ctime <= cutoff).unwrap_or(false);

            // If we need to delete for either time or size reasons (or both),
            // do so. On the other hand, if both reasons are false,
            // we can stop here.
            if delete_for_time || delete_for_size {
                fs::remove_file(path)?;
                current_total_size = current_total_size.saturating_sub(*size);
            } else {
                break;
            }
        }

        self.size_used = current_total_size;

        Ok(())
    }
}
