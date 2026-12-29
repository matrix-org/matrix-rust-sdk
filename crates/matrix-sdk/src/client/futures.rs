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

#![deny(unreachable_pub)]

use std::{fmt::Debug, future::IntoFuture};

use eyeball::{SharedObservable, Subscriber};
use js_int::UInt;
use matrix_sdk_common::{SendOutsideWasm, SyncOutsideWasm, boxed_into_future};
use ruma::api::{
    OutgoingRequest,
    client::media,
    error::{ErrorKind, FromHttpResponseError},
    path_builder::PathBuilder,
};
use tracing::{error, trace};

use super::super::Client;
use crate::{
    Error, RefreshTokenError, TransmissionProgress,
    config::RequestConfig,
    error::{HttpError, HttpResult},
    http_client::{InFlightFlag, RequestObserver, SupportedAuthScheme, SupportedPathBuilder},
    media::MediaError,
};

/// `IntoFuture` returned by [`Client::send`].
#[allow(missing_debug_implementations)]
pub struct SendRequest<R> {
    pub(crate) client: Client,
    pub(crate) request: R,
    pub(crate) config: Option<RequestConfig>,
    pub(crate) observer: RequestObserver,
}

impl<R> SendRequest<R> {
    /// Add an observable to track upload progress.
    ///
    /// The observable value will be periodically updated as the request
    /// progresses.
    pub fn with_send_progress_observable(
        mut self,
        send_progress: SharedObservable<TransmissionProgress>,
    ) -> Self {
        self.observer.send = Some(send_progress);
        self
    }

    /// Add an observable to track download progress.
    ///
    /// The observable value will be periodically updated as the request
    /// progresses.
    pub fn with_recv_progress_observable(
        mut self,
        recv_progress: SharedObservable<TransmissionProgress>,
    ) -> Self {
        self.observer.recv = Some(recv_progress);
        self
    }

    /// Convenience function to call `with_send_progress_observable` with an
    /// `Option`.
    pub fn with_send_progress_observable_opt(
        mut self,
        send_progress: Option<SharedObservable<TransmissionProgress>>,
    ) -> Self {
        self.observer.send = send_progress;
        self
    }

    /// Convenience function to call `with_recv_progress_observable` with an
    /// `Option`.
    pub fn with_recv_progress_observable_opt(
        mut self,
        recv_progress: Option<SharedObservable<TransmissionProgress>>,
    ) -> Self {
        self.observer.recv = recv_progress;
        self
    }

    /// Use the given flag to tell whether an attempt to send this request is in
    /// flight.
    pub(crate) fn with_in_flight_flag(mut self, in_flight: InFlightFlag) -> Self {
        self.observer.in_flight = in_flight;
        self
    }

    /// Use the given [`RequestConfig`] for this send request, instead of the
    /// one provided by default.
    pub fn with_request_config(mut self, request_config: impl Into<Option<RequestConfig>>) -> Self {
        self.config = request_config.into();
        self
    }

    /// Get a subscriber to observe the progress of sending the request body.
    ///
    /// If an observable was not added with `with_send_progress_observable`, one
    /// is added to the request.
    pub fn subscribe_to_send_progress(&mut self) -> Subscriber<TransmissionProgress> {
        self.observer.send.get_or_insert_default().subscribe()
    }

    /// Get a subscriber to observe the progress of downloading the server's
    /// response.
    ///
    /// If an observable was not added with `with_recv_progress_observable`, one
    /// is added to the request.
    pub fn subscribe_to_recv_progress(&mut self) -> Subscriber<TransmissionProgress> {
        self.observer.recv.get_or_insert_default().subscribe()
    }
}

impl<R> IntoFuture for SendRequest<R>
where
    R: OutgoingRequest + Clone + Debug + SendOutsideWasm + SyncOutsideWasm + 'static,
    R::Authentication: SupportedAuthScheme,
    R::PathBuilder: SupportedPathBuilder,
    for<'a> <R::PathBuilder as PathBuilder>::Input<'a>: SendOutsideWasm + SyncOutsideWasm,
    R::IncomingResponse: SendOutsideWasm + SyncOutsideWasm,
    HttpError: From<FromHttpResponseError<R::EndpointError>>,
{
    type Output = HttpResult<R::IncomingResponse>;
    boxed_into_future!();

    fn into_future(self) -> Self::IntoFuture {
        enum RetryRequest {
            Yes,
            No,
        }

        // split out so this only get compiled once, not monomorphized per
        // request type
        async fn handle_unknown_token_error(
            e: &HttpError,
            client: &Client,
        ) -> HttpResult<RetryRequest> {
            // An `M_UNKNOWN_TOKEN` error can potentially be fixed with a token
            // refresh.
            let Some(ErrorKind::UnknownToken(unknown_token_data)) = e.client_api_error_kind()
            else {
                return Ok(RetryRequest::No);
            };

            trace!("Token refresh: Unknown token error received.");

            // If automatic token refresh isn't supported, there is nothing more
            // to do.
            if !client.inner.auth_ctx.handle_refresh_tokens {
                trace!("Token refresh: Automatic refresh disabled.");
                client.broadcast_unknown_token(unknown_token_data);
                return Ok(RetryRequest::No);
            }

            // The access token we have right now was never rejected, retrying
            // is enough.
            if client.auth_ctx().has_valid_access_token() {
                trace!("Token refresh: The current access token is not the rejected one.");
                return Ok(RetryRequest::Yes);
            }

            // Try to refresh the token and retry the request.
            if let Err(refresh_error) = client.refresh_access_token().await {
                match &refresh_error {
                    RefreshTokenError::RefreshTokenRequired => {
                        trace!("Token refresh: The session doesn't have a refresh token.");
                        // Refreshing access tokens is not supported by this
                        // `Session`, ignore.
                        client.broadcast_unknown_token(unknown_token_data);
                        Ok(RetryRequest::No)
                    }

                    RefreshTokenError::OAuth(_) | RefreshTokenError::MatrixAuth(_) => {
                        if let Some(rejection) = refresh_error.session_rejection() {
                            error!(
                                "Token refresh: the refresh token was rejected: {refresh_error}"
                            );
                            // The refresh was denied, signal to sign out the
                            // user.
                            client.broadcast_unknown_token(&rejection);
                        } else {
                            trace!("Token refresh: the refresh request itself failed.");
                        }
                        Err(HttpError::RefreshToken(refresh_error))
                    }
                }
            } else {
                trace!("Token refresh: Refresh succeeded, retrying request.");
                Ok(RetryRequest::Yes)
            }
        }

        let Self { client, request, config, observer } = self;

        Box::pin(async move {
            let res = client.send_inner(request.clone(), config, observer.clone()).await;

            if let Err(e) = &res
                && let RetryRequest::Yes = handle_unknown_token_error(e, &client).await?
            {
                return client.send_inner(request, config, observer).await;
            }

            res
        })
    }
}

/// `IntoFuture` used to send media upload requests. It wraps another
/// [`SendRequest`], checking its size will be accepted by the homeserver before
/// uploading.
#[allow(missing_debug_implementations)]
pub struct SendMediaUploadRequest {
    send_request: SendRequest<media::create_content::v3::Request>,
}

impl SendMediaUploadRequest {
    pub fn new(request: SendRequest<media::create_content::v3::Request>) -> Self {
        Self { send_request: request }
    }

    /// Add an observable to track upload progress.
    ///
    /// The observable value will be periodically updated as the request
    /// progresses.
    pub fn with_send_progress_observable(
        mut self,
        send_progress: SharedObservable<TransmissionProgress>,
    ) -> Self {
        self.send_request = self.send_request.with_send_progress_observable(send_progress);
        self
    }

    /// Convenience function to call `with_send_progress_observable` with an
    /// `Option`.
    pub fn with_send_progress_observable_opt(
        mut self,
        send_progress: Option<SharedObservable<TransmissionProgress>>,
    ) -> Self {
        self.send_request = self.send_request.with_send_progress_observable_opt(send_progress);
        self
    }

    /// Get a subscriber to observe the progress of sending the request body.
    ///
    /// If an observable was not added with `with_send_progress_observable`, one
    /// is added to the request.
    pub fn subscribe_to_send_progress(&mut self) -> Subscriber<TransmissionProgress> {
        self.send_request.subscribe_to_send_progress()
    }
}

impl IntoFuture for SendMediaUploadRequest {
    type Output = Result<media::create_content::v3::Response, Error>;
    boxed_into_future!();

    fn into_future(self) -> Self::IntoFuture {
        let request_length = self.send_request.request.file.len();
        let client = self.send_request.client.clone();
        let send_request = self.send_request;

        Box::pin(async move {
            let max_upload_size = client.load_or_fetch_max_upload_size().await?;
            let request_length = UInt::new_wrapping(request_length as u64);
            if request_length > max_upload_size {
                return Err(Error::Media(MediaError::MediaTooLargeToUpload {
                    max: max_upload_size,
                    current: request_length,
                }));
            }

            send_request.into_future().await.map_err(Into::into)
        })
    }
}
