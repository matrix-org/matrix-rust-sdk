// Copyright 2023 The Matrix.org Foundation C.I.C.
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
// See the License for the specific language governing permissions and
// limitations under the License.

use std::{
    fmt::Debug,
    mem,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use bytesize::ByteSize;
use eyeball::SharedObservable;
use http::{
    Method,
    header::{
        AUTHORIZATION, CONTENT_LENGTH, COOKIE, LOCATION, PROXY_AUTHORIZATION, WWW_AUTHENTICATE,
    },
};
#[cfg(not(target_family = "wasm"))]
use reqwest::Certificate;
use reqwest::tls;
use ruma::api::{IncomingResponse, IncomingResponseExt as _, error::FromHttpResponseError};
use tracing::{debug, info, warn};
use url::Url;

use super::{
    DEFAULT_REQUEST_TIMEOUT, HttpClient, TransmissionProgress,
    client_certificate::{ClientCertificate, ClientCertificateRouter},
    response_to_http_response,
};
use crate::{
    HttpResult,
    config::RequestConfig,
    error::{HttpError, RetryKind},
};

impl HttpClient {
    pub(super) async fn send_request<R>(
        &self,
        request: http::Request<Bytes>,
        config: RequestConfig,
        send_progress: SharedObservable<TransmissionProgress>,
    ) -> HttpResult<R>
    where
        R: IncomingResponse,
        HttpError: From<FromHttpResponseError<R::EndpointError>>,
    {
        // some functions split out so they only get compiled once, not
        // monomorphized per request type
        fn make_backoff(config: &RequestConfig) -> ExponentialBuilder {
            // These values were picked because we used to use the `backoff`
            // crate, those were defined here:
            // https://docs.rs/backoff/0.4.0/backoff/default/index.html
            let mut backoff = ExponentialBuilder::new()
                .with_min_delay(Duration::from_millis(500))
                .with_max_delay(Duration::from_secs(60))
                .with_total_delay(Some(Duration::from_secs(15 * 60)))
                .without_max_times();

            // Let's now apply any override the user or the SDK might have set.
            if let Some(max_delay) = config.max_retry_time {
                backoff = backoff.with_max_delay(max_delay)
            }

            if let Some(max_times) = config.retry_limit {
                // Backon behaves a bit differently to our own handcrafted max
                // retry logic. We were counting from one while `backon` counts
                // from zero.
                backoff = backoff.with_max_times(max_times.saturating_sub(1))
            }

            backoff
        }
        async fn send_request_inner(
            http_client: &HttpClient,
            request: &http::Request<Bytes>,
            timeout: Option<Duration>,
            retry_count: &AtomicU64,
            send_progress: SharedObservable<TransmissionProgress>,
        ) -> HttpResult<http::Response<Bytes>> {
            let num_attempt = retry_count.fetch_add(1, Ordering::SeqCst);
            debug!(num_attempt, "Sending request");
            let before = ruma::time::Instant::now();

            let response = execute_request(http_client, request, timeout, send_progress).await?;

            let request_duration = ruma::time::Instant::now().saturating_duration_since(before);

            let status_code = response.status();
            let response_size = ByteSize(response.body().len().try_into().unwrap_or(u64::MAX));
            tracing::Span::current()
                .record("status", status_code.as_u16())
                .record("response_size", response_size.display().si_short().to_string())
                .record("request_duration", tracing::field::debug(request_duration));

            // Record interesting headers. If you add more headers, ensure
            // they're not confidential.
            for (header_name, header_value) in response.headers() {
                let header_name = header_name.as_str().to_lowercase();

                // Header added in case of OAuth 2.0 authentication failure, so
                // we can correlate failures with a Sentry event emitted by the
                // OAuth 2.0 authentication server.
                if header_name == "x-sentry-event-id" {
                    tracing::Span::current()
                        .record("sentry_event_id", header_value.to_str().unwrap_or("<???>"));
                }
            }

            Ok(response)
        }
        fn adjust_backoff(
            err: &HttpError,
            backon_suggested_timeout: Option<Duration>,
            has_retry_limit: bool,
        ) -> Option<Duration> {
            match err.retry_kind() {
                RetryKind::Transient { retry_after } => {
                    // This bit is somewhat tricky but it's necessary so we
                    // respect the `max_times` limit from `backon`.
                    //
                    // The exponential backoff in `backon` is implemented as an
                    // iterator that returns `None` when we hit the `max_times`
                    // limit; if it returned `None`, that means we ran out of
                    // attempts. So it's necessary to only override the
                    // `backon_suggested_timeout` if it's `Some`.
                    if backon_suggested_timeout.is_some() {
                        retry_after.or(backon_suggested_timeout)
                    } else {
                        None
                    }
                }
                RetryKind::Permanent => None,
                RetryKind::NetworkFailure => {
                    // If we ran into a network failure, only retry if there's
                    // some retry limit associated to this request's
                    // configuration; otherwise, we would end up running an
                    // infinite loop of network requests in offline mode.
                    if has_retry_limit { backon_suggested_timeout } else { None }
                }
            }
        }

        let retry_count = AtomicU64::new(1);

        let send_request = || {
            let send_progress = send_progress.clone();
            async {
                let response =
                    send_request_inner(self, &request, config.timeout, &retry_count, send_progress)
                        .await?;
                let (parts, body) = response.into_parts();
                let response: http::Response<&[u8]> = http::Response::from_parts(parts, &body);
                R::try_from_http_response(response).map_err(HttpError::from)
            }
        };

        let has_retry_limit = config.retry_limit.is_some();

        send_request
            .retry(make_backoff(&config))
            .adjust(|err, backon_suggested_timeout| {
                adjust_backoff(err, backon_suggested_timeout, has_retry_limit)
            })
            .notify(|error, duration| {
                warn!("Error {error:?} received, will retry in {duration:?}");
            })
            .await
    }
}

#[cfg(not(target_family = "wasm"))]
impl HttpClient {
    /// Create a new client, using `settings` to configure the underlying
    /// [`reqwest::Client`] and `request_config` as the default config of
    /// each request, including its timeouts.
    pub fn with_settings(
        mut settings: HttpSettings,
        request_config: RequestConfig,
    ) -> Result<Self, HttpError> {
        settings.apply_timeouts(&request_config);
        let inner = settings.make_client()?;
        let client_certificate = ClientCertificateRouter::new(settings)?;
        Ok(Self::from_parts(inner, client_certificate, request_config))
    }
}

/// Interval between two HTTP/2 PING frames sent on a connection, used to
/// detect connections which became dead, for instance after a network change.
#[cfg(not(target_family = "wasm"))]
const HTTP2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(10);

/// Time to wait for the acknowledgement of an HTTP/2 PING frame before closing
/// the connection.
#[cfg(not(target_family = "wasm"))]
const HTTP2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(not(target_family = "wasm"))]
/// Settings used to build the underlying [`reqwest::Client`].
#[derive(Clone, Debug)]
pub struct HttpSettings {
    /// Accept invalid TLS certificates. Dangerous, only use for testing.
    pub disable_ssl_verification: bool,
    /// URL of a proxy to route all requests through.
    pub proxy: Option<String>,
    /// User agent to send, defaults to `matrix-rust-sdk`.
    pub user_agent: Option<String>,
    /// Total timeout for a request. Overridden by the [`RequestConfig`] the
    /// client is built with.
    pub(crate) timeout: Option<Duration>,
    /// Timeout for each read operation. Overridden by the [`RequestConfig`]
    /// the client is built with.
    pub(crate) read_timeout: Option<Duration>,
    /// Extra root certificates to trust.
    pub additional_root_certificates: Vec<Certificate>,
    /// Only trust `additional_root_certificates`, not the built-in ones.
    pub disable_built_in_root_certificates: bool,
    /// A client certificate to present to the homeserver, if it requires
    /// mutual TLS (mTLS).
    ///
    /// It is only presented to the origins of the homeserver: when used by a
    /// [`Client`](crate::Client), the homeserver URL, the server name and
    /// the OAuth 2.0 authorization server, and the origins of
    /// `client_certificate_origins`. See [`ClientCertificate`] for the
    /// limitations.
    pub client_certificate: Option<ClientCertificate>,
    /// Additional origins to which `client_certificate` may be presented.
    ///
    /// The path of the URLs is ignored. Only `https` URLs are used.
    pub client_certificate_origins: Vec<Url>,
}

#[cfg(not(target_family = "wasm"))]
impl Default for HttpSettings {
    fn default() -> Self {
        Self {
            disable_ssl_verification: false,
            proxy: None,
            user_agent: None,
            timeout: Some(DEFAULT_REQUEST_TIMEOUT),
            read_timeout: None,
            additional_root_certificates: Default::default(),
            disable_built_in_root_certificates: false,
            client_certificate: None,
            client_certificate_origins: Default::default(),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl HttpSettings {
    /// Use the timeouts of `request_config`, since `reqwest` only supports
    /// setting a read timeout on the whole client, not per request.
    pub(crate) fn apply_timeouts(&mut self, request_config: &RequestConfig) {
        self.timeout = request_config.timeout;
        self.read_timeout = request_config.read_timeout;
    }

    /// Build a client with the specified configuration.
    ///
    /// It doesn't present the client certificate, see
    /// [`HttpSettings::make_client_with_certificate()`].
    pub(crate) fn make_client(&self) -> Result<reqwest::Client, HttpError> {
        let mut http_client = self.client_builder()?;

        if self.disable_ssl_verification {
            warn!("SSL verification disabled in the HTTP client!");
            http_client = http_client.danger_accept_invalid_certs(true);
        }

        http_client = if self.disable_built_in_root_certificates {
            info!("Built-in root certificates disabled in the HTTP client.");
            http_client.tls_certs_only(self.additional_root_certificates.clone())
        } else {
            http_client.tls_certs_merge(self.additional_root_certificates.clone())
        };

        Ok(http_client.build()?)
    }

    /// The builder of a client with the specified configuration, except the
    /// TLS settings.
    pub(crate) fn client_builder(&self) -> Result<reqwest::ClientBuilder, reqwest::Error> {
        let user_agent = self.user_agent.clone().unwrap_or_else(|| "matrix-rust-sdk".to_owned());
        let mut http_client = reqwest::Client::builder()
            .user_agent(user_agent)
            // As recommended by BCP 195. See:
            // https://datatracker.ietf.org/doc/bcp195/
            .min_tls_version(tls::Version::TLS_1_2)
            // Send HTTP/2 PING frames so that a connection which became dead
            // (e.g. after a network change) is detected and removed from the
            // pool, instead of new requests being multiplexed on it until the
            // OS times out the socket. Idle connections are pinged too, so the
            // first request after a network change isn't stuck. This has no
            // effect on HTTP/1.1 connections. See:
            // https://github.com/matrix-org/matrix-rust-sdk/issues/7542
            .http2_keep_alive_interval(HTTP2_KEEP_ALIVE_INTERVAL)
            .http2_keep_alive_timeout(HTTP2_KEEP_ALIVE_TIMEOUT)
            .http2_keep_alive_while_idle(true);

        if let Some(timeout) = self.timeout {
            http_client = http_client.timeout(timeout);
        }

        if let Some(read_timeout) = self.read_timeout {
            http_client = http_client.read_timeout(read_timeout);
        }

        if let Some(p) = &self.proxy {
            info!(proxy_url = p, "Setting the proxy for the HTTP client");
            http_client = http_client.proxy(reqwest::Proxy::all(p.as_str())?);
        }

        Ok(http_client)
    }
}

pub(super) async fn execute_request(
    http_client: &HttpClient,
    request: &http::Request<Bytes>,
    timeout: Option<Duration>,
    send_progress: SharedObservable<TransmissionProgress>,
) -> Result<http::Response<Bytes>, HttpError> {
    use std::convert::Infallible;

    use futures_util::stream;

    let client_certificate_client = http_client.client_certificate_client_for(request.uri());

    let original_request = request;
    let request = request.clone();
    let request = {
        let mut request = if send_progress.subscriber_count() != 0 {
            let content_length = request.body().len();
            send_progress.update(|p| p.total += content_length);

            // Make sure any concurrent futures in the same task get a chance to
            // also add to the progress total before the first chunks are pulled
            // out of the body stream.
            tokio::task::yield_now().await;

            let mut req = reqwest::Request::try_from(request.map(|body| {
                let chunks = stream::iter(BytesChunks::new(body, 8192).map(
                    move |chunk| -> Result<_, Infallible> {
                        send_progress.update(|p| p.current += chunk.len());
                        Ok(chunk)
                    },
                ));
                reqwest::Body::wrap_stream(chunks)
            }))?;

            // When streaming the request, reqwest / hyper doesn't know how
            // large the body is, so it doesn't set the content-length header
            // (required by some servers). Set it manually.
            req.headers_mut().insert(CONTENT_LENGTH, content_length.into());

            req
        } else {
            reqwest::Request::try_from(request)?
        };

        *request.timeout_mut() = timeout;
        request
    };

    let response = match &client_certificate_client {
        Some(client) => {
            let response = client.execute(request).await?;

            match redirect_outside_client_certificate_scope(
                http_client,
                original_request,
                &response,
                timeout,
            ) {
                Some(redirect) => {
                    debug!(
                        "Following a redirect outside of the client certificate's scope, \
                         without the client certificate"
                    );
                    http_client.inner.execute(redirect).await?
                }
                None => response,
            }
        }
        None => http_client.inner.execute(request).await?,
    };

    Ok(response_to_http_response(response).await?)
}

/// If `response` redirects to an origin to which the client certificate
/// must not be presented, the request to follow the redirect without it.
///
/// Only `GET` and `HEAD` requests are followed, like media downloads. The
/// headers with credentials are removed.
fn redirect_outside_client_certificate_scope(
    http_client: &HttpClient,
    request: &http::Request<Bytes>,
    response: &reqwest::Response,
    timeout: Option<Duration>,
) -> Option<reqwest::Request> {
    if !matches!(*request.method(), Method::GET | Method::HEAD)
        || !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
    {
        return None;
    }

    let location = response.headers().get(LOCATION)?.to_str().ok()?;
    let url = response.url().join(location).ok()?;

    // Redirects within the scope were followed, unless there were too many.
    if !matches!(url.scheme(), "http" | "https")
        || http_client.client_certificate.scope().allows(&url)
    {
        return None;
    }

    let mut redirect = reqwest::Request::new(request.method().clone(), url);
    *redirect.timeout_mut() = timeout;

    for (name, value) in request.headers() {
        if ![AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION, WWW_AUTHENTICATE].contains(name) {
            redirect.headers_mut().append(name, value.clone());
        }
    }

    Some(redirect)
}

struct BytesChunks {
    bytes: Bytes,
    size: usize,
}

impl BytesChunks {
    fn new(bytes: Bytes, size: usize) -> Self {
        assert_ne!(size, 0);
        Self { bytes, size }
    }
}

impl Iterator for BytesChunks {
    type Item = Bytes;

    fn next(&mut self) -> Option<Self::Item> {
        if self.bytes.is_empty() {
            None
        } else if self.bytes.len() < self.size {
            Some(mem::take(&mut self.bytes))
        } else {
            Some(self.bytes.split_to(self.size))
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::BytesChunks;

    #[test]
    fn test_bytes_chunks() {
        let bytes = Bytes::new();
        assert!(BytesChunks::new(bytes, 1).collect::<Vec<_>>().is_empty());

        let bytes = Bytes::from_iter([1, 2]);
        assert_eq!(BytesChunks::new(bytes, 2).collect::<Vec<_>>(), [Bytes::from_iter([1, 2])]);

        let bytes = Bytes::from_iter([1, 2]);
        assert_eq!(BytesChunks::new(bytes, 3).collect::<Vec<_>>(), [Bytes::from_iter([1, 2])]);

        let bytes = Bytes::from_iter([1, 2, 3]);
        assert_eq!(
            BytesChunks::new(bytes, 1).collect::<Vec<_>>(),
            [Bytes::from_iter([1]), Bytes::from_iter([2]), Bytes::from_iter([3])]
        );

        let bytes = Bytes::from_iter([1, 2, 3]);
        assert_eq!(
            BytesChunks::new(bytes, 2).collect::<Vec<_>>(),
            [Bytes::from_iter([1, 2]), Bytes::from_iter([3])]
        );

        let bytes = Bytes::from_iter([1, 2, 3, 4]);
        assert_eq!(
            BytesChunks::new(bytes, 2).collect::<Vec<_>>(),
            [Bytes::from_iter([1, 2]), Bytes::from_iter([3, 4])]
        );
    }
}
