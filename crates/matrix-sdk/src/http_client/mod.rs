// Copyright 2020 The Matrix.org Foundation C.I.C.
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
    any::type_name,
    borrow::Cow,
    fmt::Debug,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::{BufMut, Bytes, BytesMut};
use bytesize::ByteSize;
use eyeball::SharedObservable;
use futures_util::{StreamExt, future::Either};
use http::Method;
use matrix_sdk_base::SendOutsideWasm;
use ruma::api::{
    IncomingResponse, OutgoingRequest, OutgoingRequestExt, SupportedVersions,
    auth_scheme::{self, AuthScheme, SendAccessToken},
    error::{DeserializationError, FromHttpResponseError, IntoHttpError},
    path_builder,
};
use tokio::sync::{Semaphore, SemaphorePermit};
use tracing::{Instrument, debug, error, field::debug, trace};

use crate::{HttpResult, config::RequestConfig, error::HttpError};

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(target_family = "wasm")]
mod wasm;

#[cfg(not(target_family = "wasm"))]
pub use native::HttpSettings;

pub(crate) const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The minimum granularity of transfer progress updates emitted via the
/// `RequestObserver`, in bytes.
///
/// Currently this is only used on sending.
#[cfg(not(target_family = "wasm"))]
pub(crate) const PROGRESS_GRANULARITY_BYTES: usize = 8192;

#[derive(Clone, Debug)]
struct MaybeSemaphore(Arc<Option<Semaphore>>);

#[allow(dead_code)] // false-positive lint: we never use it but only hold it for the drop
struct MaybeSemaphorePermit<'a>(Option<SemaphorePermit<'a>>);

impl MaybeSemaphore {
    fn new(max: Option<NonZeroUsize>) -> Self {
        let inner = max.map(|i| Semaphore::new(i.into()));
        MaybeSemaphore(Arc::new(inner))
    }

    async fn acquire(&self) -> MaybeSemaphorePermit<'_> {
        match self.0.as_ref() {
            Some(inner) => {
                // This can only ever error if the semaphore was closed, which
                // we never do, so we can safely ignore any error case
                MaybeSemaphorePermit(inner.acquire().await.ok())
            }
            None => MaybeSemaphorePermit(None),
        }
    }
}

/// An HTTP client that sends requests with the retry and concurrency limits
/// of a [`RequestConfig`].
#[derive(Clone, Debug)]
pub struct HttpClient {
    pub(crate) inner: reqwest::Client,
    pub(crate) request_config: RequestConfig,
    concurrent_request_semaphore: MaybeSemaphore,
    next_request_id: Arc<AtomicU64>,
}

impl HttpClient {
    pub(crate) fn new(inner: reqwest::Client, request_config: RequestConfig) -> Self {
        HttpClient {
            inner,
            request_config,
            concurrent_request_semaphore: MaybeSemaphore::new(
                request_config.max_concurrent_requests,
            ),
            next_request_id: AtomicU64::new(0).into(),
        }
    }

    /// The underlying [`reqwest::Client`].
    pub fn raw(&self) -> &reqwest::Client {
        &self.inner
    }

    fn get_request_id(&self) -> String {
        let request_id = self.next_request_id.fetch_add(1, Ordering::SeqCst);
        format!("REQ-{request_id}")
    }

    fn serialize_request<R>(
        &self,
        request: R,
        config: RequestConfig,
        homeserver: String,
        access_token: Option<&str>,
        path_builder_input: <R::PathBuilder as path_builder::PathBuilder>::Input<'_>,
    ) -> Result<http::Request<Bytes>, IntoHttpError>
    where
        R: OutgoingRequest + Debug,
        R::Authentication: SupportedAuthScheme,
    {
        trace!(request_type = type_name::<R>(), "Serializing request");

        let send_access_token = match access_token {
            Some(access_token) => match (config.force_auth, config.skip_auth) {
                (true, true) | (true, false) => SendAccessToken::Always(access_token),
                (false, true) => SendAccessToken::None,
                (false, false) => SendAccessToken::IfRequired(access_token),
            },
            None => SendAccessToken::None,
        };
        let authentication_input = R::Authentication::authentication_input(send_access_token);

        let request = request
            .try_into_http_request::<BytesMut>(
                &homeserver,
                authentication_input,
                path_builder_input,
            )?
            .map(|body| body.freeze());

        Ok(request)
    }

    pub(crate) fn send<R>(
        &self,
        request: R,
        config: Option<RequestConfig>,
        homeserver: String,
        access_token: Option<&str>,
        path_builder_input: <R::PathBuilder as path_builder::PathBuilder>::Input<'_>,
        observer: RequestObserver,
    ) -> impl Future<Output = Result<R::IncomingResponse, HttpError>>
    where
        R: OutgoingRequest + Debug,
        R::Authentication: SupportedAuthScheme,
        HttpError: From<FromHttpResponseError<R::EndpointError>>,
    {
        let config = config.unwrap_or(self.request_config);

        async move {
            let request = self
                .serialize_request(request, config, homeserver, access_token, path_builder_input)
                .map_err(HttpError::IntoHttp)?;
            self.send_http_request::<R::IncomingResponse>(request, config, observer).await
        }
        .instrument(make_span(self, &config))
    }

    /// Send an already built HTTP request and return the body of the
    /// response.
    ///
    /// The request goes through the same machinery as the Matrix API
    /// requests: it's retried according to the [`RequestConfig`], and
    /// concurrent requests are limited the same way.
    ///
    /// If `config` is `None`, the default config of this client is used.
    pub fn send_raw(
        &self,
        request: http::Request<Bytes>,
        config: Option<RequestConfig>,
    ) -> impl Future<Output = Result<Vec<u8>, HttpError>> {
        let config = config.unwrap_or(self.request_config);

        async move {
            let response =
                self.send_http_request::<RawResponse>(request, config, Default::default()).await?;
            Ok(response.0)
        }
        .instrument(make_span(self, &config))
    }

    async fn send_http_request<R>(
        &self,
        request: http::Request<Bytes>,
        config: RequestConfig,
        observer: RequestObserver,
    ) -> Result<R, HttpError>
    where
        R: IncomingResponse,
        HttpError: From<FromHttpResponseError<R::EndpointError>>,
    {
        // some functions split out so they only get compiled once, not
        // monomorphized per response type
        fn record_request_uri_and_size(request: &http::Request<Bytes>) {
            let method = request.method();

            let mut uri_parts = request.uri().clone().into_parts();

            // Erase the query parameters for the sake of secrecy (in case a
            // token is present).
            if let Some(path_and_query) = &mut uri_parts.path_and_query {
                *path_and_query =
                    path_and_query.path().try_into().expect("path is valid PathAndQuery");
            }

            let uri = http::Uri::from_parts(uri_parts).expect("created from valid URI");

            let span = tracing::Span::current();
            span.record("method", debug(method)).record("uri", uri.to_string());

            // POST, PUT, PATCH are the only methods that are reasonably used in
            // conjunction with request bodies
            if [Method::POST, Method::PUT, Method::PATCH].contains(method) {
                let request_size = request.body().len().try_into().unwrap_or(u64::MAX);
                span.record(
                    "request_size",
                    ByteSize(request_size).display().si_short().to_string(),
                );
            }
        }
        // these macros expand to a lot of code, also want to skip
        // monomorphization for them even though they might look super simple
        fn log_got_response() {
            debug!("Got response");
        }
        fn log_error(e: &HttpError) {
            error!("Error while sending request: {e:?}");
        }

        record_request_uri_and_size(&request);

        // will be automatically dropped at the end of this function
        let _handle = self.concurrent_request_semaphore.acquire().await;

        // There's a bunch of state in send_request, factor out a pinned
        // inner future to reduce the size of futures that await this
        // function.
        match Box::pin(self.send_request::<R>(request, config, observer)).await {
            Ok(response) => {
                log_got_response();
                Ok(response)
            }
            Err(e) => {
                log_error(&e);
                Err(e)
            }
        }
    }
}

// Split out so it only gets compiled once, not monomorphized per request type.
fn make_span(client: &HttpClient, config: &RequestConfig) -> tracing::Span {
    tracing::info_span!(
        "send",
        uri = tracing::field::Empty,
        ?config,
        method = tracing::field::Empty,
        request_id = client.get_request_id(),
        request_size = tracing::field::Empty,
        request_duration = tracing::field::Empty,
        status = tracing::field::Empty,
        response_size = tracing::field::Empty,
        sentry_event_id = tracing::field::Empty
    )
}

/// The raw body of a response to a request sent with
/// [`HttpClient::send_raw()`].
struct RawResponse(Vec<u8>);

impl IncomingResponse for RawResponse {
    type EndpointError = ruma::api::error::Error;

    fn try_from_http_response_inner(
        response: http::Response<&[u8]>,
    ) -> Result<Self, DeserializationError> {
        Ok(Self(response.body().to_vec()))
    }
}

/// A way to observe an HTTP request's progress.
///
/// If a field is `Some`, periodic updates for its part of the request flow will
/// be emitted.
#[derive(Clone, Debug, Default)]
pub struct RequestObserver {
    /// An observer for the upload half of the request (sending the request body
    /// to the server).
    pub send: Option<SharedObservable<TransmissionProgress>>,
    /// An observer for the download half of the request (receiving the response
    /// body).
    pub recv: Option<SharedObservable<TransmissionProgress>>,
    /// Whether an attempt to send the request is in flight, and must not be
    /// interrupted.
    pub(crate) in_flight: InFlightFlag,
}

/// A flag that tells whether an attempt to send an HTTP request is in flight,
/// i.e. whether the server may be processing it.
///
/// It isn't set before the first attempt, nor while waiting to retry after a
/// failed attempt.
#[derive(Clone, Debug, Default)]
pub(crate) struct InFlightFlag(Arc<AtomicBool>);

impl InFlightFlag {
    /// Whether an attempt is in flight.
    pub(crate) fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Set the flag, until the returned guard is dropped.
    pub(crate) fn set(&self) -> InFlightGuard {
        self.0.store(true, Ordering::SeqCst);
        InFlightGuard(self.clone())
    }
}

/// Resets an [`InFlightFlag`] when dropped.
pub(crate) struct InFlightGuard(InFlightFlag);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::SeqCst);
    }
}

/// Progress of sending or receiving a payload.
#[derive(Clone, Copy, Debug, Default)]
pub struct TransmissionProgress {
    /// How many bytes were already transferred.
    pub current: usize,
    /// How many bytes there are in total.
    ///
    /// If the total size of the payload is not known or not yet known, this
    /// will be 0.
    pub total: usize,
}

async fn response_to_http_response(
    mut response: reqwest::Response,
    recv_progress: Option<SharedObservable<TransmissionProgress>>,
) -> Result<http::Response<Bytes>, reqwest::Error> {
    let status = response.status();
    // Get the content length before the headers are drained below.
    //
    // We document that `0` means "unknown" for the total field of a
    // `TransmissionProgress`, so this is fine for now. In future, we might
    // want to expose the underlying `SizeHint` so e.g. compressed downloads
    // don't have an unknown progress bar.
    let content_length = response.content_length().unwrap_or(0);

    let mut http_builder = http::Response::builder().status(status);
    let headers = http_builder.headers_mut().expect("Can't get the response builder headers");

    for (k, v) in response.headers_mut().drain() {
        if let Some(key) = k {
            headers.insert(key, v);
        }
    }

    let body = if let Some(observable) = recv_progress {
        observable.update(|o| o.total = content_length as usize);

        Either::Left(async move {
            let mut out = BytesMut::with_capacity(content_length as usize);
            let mut stream = response.bytes_stream();

            while let Some(chunk) = stream.next().await.transpose()? {
                // A chunk is probably big enough to send a progress update for
                // each one.
                observable.update(|o| o.current += chunk.len());
                out.put(chunk);
            }

            Ok(out.freeze())
        })
    } else {
        Either::Right(response.bytes())
    }
    .await?;

    Ok(http_builder.body(body).expect("Can't construct a response using the given body"))
}

/// Marker trait to identify the authentication schemes that the
/// [`Client`](crate::Client) supports.
///
/// This trait can also be implemented for custom [`AuthScheme`]s if necessary.
pub trait SupportedAuthScheme: AuthScheme {
    /// Get the [`AuthScheme::Input`] from the access token.
    fn authentication_input(access_token: SendAccessToken<'_>) -> Self::Input<'_>;
}

impl SupportedAuthScheme for auth_scheme::NoAccessToken {
    fn authentication_input(access_token: SendAccessToken<'_>) -> Self::Input<'_> {
        access_token
    }
}

impl SupportedAuthScheme for auth_scheme::AccessToken {
    fn authentication_input(access_token: SendAccessToken<'_>) -> Self::Input<'_> {
        access_token
    }
}

impl SupportedAuthScheme for auth_scheme::AccessTokenOptional {
    fn authentication_input(access_token: SendAccessToken<'_>) -> Self::Input<'_> {
        access_token
    }
}

impl SupportedAuthScheme for auth_scheme::AppserviceToken {
    fn authentication_input(access_token: SendAccessToken<'_>) -> Self::Input<'_> {
        access_token
    }
}

impl SupportedAuthScheme for auth_scheme::AppserviceTokenOptional {
    fn authentication_input(access_token: SendAccessToken<'_>) -> Self::Input<'_> {
        access_token
    }
}

impl SupportedAuthScheme for auth_scheme::NoAuthentication {
    fn authentication_input(_access_token: SendAccessToken<'_>) -> Self::Input<'_> {}
}

/// Marker trait to identify the path builders that the
/// [`Client`](crate::Client) supports.
///
/// This trait can also be implemented for custom
/// [`PathBuilder`](path_builder::PathBuilder)s if necessary.
pub trait SupportedPathBuilder: path_builder::PathBuilder {
    /// Get the [`PathBuilder::Input`](path_builder::PathBuilder::Input) from
    /// the [`Client`](crate::Client).
    fn get_path_builder_input(
        client: &crate::Client,
        skip_auth: bool,
    ) -> impl Future<Output = HttpResult<Self::Input<'static>>> + SendOutsideWasm;
}

impl SupportedPathBuilder for path_builder::VersionHistory {
    async fn get_path_builder_input(
        client: &crate::Client,
        skip_auth: bool,
    ) -> HttpResult<Cow<'static, SupportedVersions>> {
        // We always enable "failsafe" mode for the GET /versions requests in
        // this function. It disables trying to refresh the access token for
        // those requests, to avoid possible deadlocks.

        if !client.auth_ctx().has_valid_access_token() {
            // Try to get the value in the cache.
            if let Ok(Some(versions)) = client.supported_versions_cached().await {
                return Ok(Cow::Owned(versions));
            }

            // The request will skip auth so we might not get all the supported
            // features, so just fetch the supported versions and don't cache
            // them.
            let response = client.fetch_server_versions_inner(true, None).await?;

            Ok(Cow::Owned(response.as_supported_versions()))
        } else if skip_auth {
            let cached_versions = client.supported_versions_cached().await;

            let versions = if let Ok(Some(versions)) = cached_versions {
                versions
            } else {
                // If we're skipping auth we might not get all the supported
                // features, so just fetch the versions and don't cache them.
                let request_config = RequestConfig::default().retry_limit(5).skip_auth();
                let response =
                    client.fetch_server_versions_inner(true, Some(request_config)).await?;

                response.as_supported_versions()
            };

            Ok(Cow::Owned(versions))
        } else {
            client.supported_versions_inner(true).await.map(Cow::Owned)
        }
    }
}

impl SupportedPathBuilder for path_builder::SinglePath {
    async fn get_path_builder_input(_client: &crate::Client, _skip_auth: bool) -> HttpResult<()> {
        Ok(())
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::{
        num::NonZeroUsize,
        sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        },
        time::Duration,
    };

    use matrix_sdk_common::executor::spawn;
    use matrix_sdk_test::async_test;
    use wiremock::{Request, ResponseTemplate};

    use crate::{http_client::RequestConfig, test_utils::mocks::MatrixMockServer};

    #[async_test]
    async fn test_ensure_concurrent_request_limit_is_observed() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| {
                builder.request_config(
                    RequestConfig::default().max_concurrent_requests(NonZeroUsize::new(5)),
                )
            })
            .build()
            .await;

        let counter = Arc::new(AtomicU8::new(0));
        let inner_counter = counter.clone();

        server
            .mock_who_am_i()
            .respond_with(move |_req: &Request| {
                inner_counter.fetch_add(1, Ordering::SeqCst);
                // we stall the requests
                ResponseTemplate::new(200).set_delay(Duration::from_secs(60))
            })
            .mount()
            .await;

        let bg_task = spawn(async move {
            futures_util::future::join_all((0..10).map(|_| client.whoami())).await
        });

        // give it some time to issue the requests
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_eq!(
            counter.load(Ordering::SeqCst),
            5,
            "More requests passed than the limit we configured"
        );
        bg_task.abort();
    }

    #[async_test]
    async fn test_ensure_no_max_concurrent_request_does_not_limit() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| {
                builder.request_config(RequestConfig::default().max_concurrent_requests(None))
            })
            .build()
            .await;

        let counter = Arc::new(AtomicU8::new(0));
        let inner_counter = counter.clone();

        server
            .mock_who_am_i()
            .respond_with(move |_req: &Request| {
                inner_counter.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_delay(Duration::from_secs(60))
            })
            .mount()
            .await;

        let bg_task = spawn(async move {
            futures_util::future::join_all((0..254).map(|_| client.whoami())).await
        });

        // give it some time to issue the requests
        tokio::time::sleep(Duration::from_secs(1)).await;

        assert_eq!(counter.load(Ordering::SeqCst), 254, "Not all requests passed through");
        bg_task.abort();
    }
}
