// Copyright 2025 The Matrix.org Foundation C.I.C.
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

use std::sync::{Arc, RwLock};

use futures_util::StreamExt;
use matrix_sdk::{
    Account,
    encryption::{
        Encryption,
        identities::UserIdentity,
        verification::{
            CancelInfo as SdkCancelInfo, SasState, SasVerification, VerificationRequest,
            VerificationRequestState,
        },
    },
    ruma::events::key::verification::VerificationMethod,
};
use matrix_sdk_common::{SendOutsideWasm, SyncOutsideWasm};
use ruma::UserId;
use tracing::{error, warn};

use crate::{
    client::UserProfile, error::ClientError, runtime::get_runtime_handle, utils::Timestamp,
};

#[derive(uniffi::Object)]
pub struct SessionVerificationEmoji {
    symbol: String,
    description: String,
}

#[matrix_sdk_ffi_macros::export]
impl SessionVerificationEmoji {
    pub fn symbol(&self) -> String {
        self.symbol.clone()
    }

    pub fn description(&self) -> String {
        self.description.clone()
    }
}

#[derive(uniffi::Enum)]
pub enum SessionVerificationData {
    Emojis { emojis: Vec<Arc<SessionVerificationEmoji>>, indices: Vec<u8> },
    Decimals { values: Vec<u16> },
}

/// Details about the incoming verification request
#[derive(uniffi::Record)]
pub struct SessionVerificationRequestDetails {
    sender_profile: UserProfile,
    flow_id: String,
    device_id: String,
    device_display_name: Option<String>,
    /// First time this device was seen in milliseconds since epoch.
    first_seen_timestamp: Timestamp,
}

/// Information about why a verification was cancelled
#[derive(uniffi::Record, Clone)]
pub struct SessionVerificationCancelInfo {
    reason: String,
    cancel_code: String,
    cancelled_by_us: bool,
}

impl From<SdkCancelInfo> for SessionVerificationCancelInfo {
    fn from(info: SdkCancelInfo) -> Self {
        Self {
            reason: info.reason().to_owned(),
            cancel_code: info.cancel_code().as_str().to_owned(),
            cancelled_by_us: info.cancelled_by_us(),
        }
    }
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait SessionVerificationControllerDelegate: SyncOutsideWasm + SendOutsideWasm {
    fn did_receive_verification_request(&self, details: SessionVerificationRequestDetails);
    /// The other side accepted a verification request we sent.
    fn did_accept_verification_request(&self);
    fn did_start_sas_verification(&self);
    fn did_receive_verification_data(&self, data: SessionVerificationData);
    fn did_fail(&self);
    fn did_cancel(&self);
    fn did_finish(&self);
}

pub type Delegate = Arc<RwLock<Option<Arc<dyn SessionVerificationControllerDelegate>>>>;

#[derive(Clone, uniffi::Object)]
pub struct SessionVerificationController {
    encryption: Encryption,
    user_identity: UserIdentity,
    account: Account,
    delegate: Delegate,
    verification_request: Arc<RwLock<Option<VerificationRequest>>>,
    sas_verification: Arc<RwLock<Option<SasVerification>>>,
    request_cancel_info: Arc<RwLock<Option<SessionVerificationCancelInfo>>>,
    sas_cancel_info: Arc<RwLock<Option<SessionVerificationCancelInfo>>>,
}

#[matrix_sdk_ffi_macros::export]
impl SessionVerificationController {
    pub fn set_delegate(&self, delegate: Option<Box<dyn SessionVerificationControllerDelegate>>) {
        *self.delegate.write().unwrap() = delegate.map(Arc::from);
    }

    /// Set this particular request as the currently active one and register for
    /// events pertaining it.
    ///
    /// - `sender_id` - The user requesting verification.
    /// - `flow_id` - - The ID that uniquely identifies the verification flow.
    pub async fn acknowledge_verification_request(
        &self,
        sender_id: String,
        flow_id: String,
    ) -> Result<(), ClientError> {
        let sender_id = UserId::parse(sender_id.clone())?;

        let verification_request = self
            .encryption
            .get_verification_request(&sender_id, flow_id)
            .await
            .ok_or(ClientError::from_str("Unknown session verification request", None))?;

        self.set_ongoing_verification_request(verification_request)
    }

    /// Accept the previously acknowledged verification request
    pub async fn accept_verification_request(&self) -> Result<(), ClientError> {
        let verification_request = self.verification_request.read().unwrap().clone();

        if let Some(verification_request) = verification_request {
            let methods = vec![VerificationMethod::SasV1];
            verification_request.accept_with_methods(methods).await?;
        }

        Ok(())
    }

    /// Request verification for the current device
    pub async fn request_device_verification(&self) -> Result<(), ClientError> {
        let methods = vec![VerificationMethod::SasV1];
        let verification_request =
            self.user_identity.request_verification_with_methods(methods).await?;

        self.set_ongoing_verification_request(verification_request)
    }

    /// Request verification for the given user
    pub async fn request_user_verification(&self, user_id: String) -> Result<(), ClientError> {
        let user_id = UserId::parse(user_id)?;

        let user_identity = self
            .encryption
            .get_user_identity(&user_id)
            .await?
            .ok_or(ClientError::from_str("Unknown user identity", None))?;

        if user_identity.is_verified() {
            return Err(ClientError::from_str("User is already verified", None));
        }

        let methods = vec![VerificationMethod::SasV1];

        let verification_request = user_identity.request_verification_with_methods(methods).await?;

        self.set_ongoing_verification_request(verification_request)
    }

    /// Transition the current verification request into a SAS verification
    /// flow.
    pub async fn start_sas_verification(&self) -> Result<(), ClientError> {
        let verification_request = self.verification_request.read().unwrap().clone();

        let Some(verification_request) = verification_request else {
            return Err(ClientError::from_str("Verification request missing.", None));
        };

        // Either side may send the `m.key.verification.start`. If the other
        // side already did, the flow is handled by
        // `listen_to_verification_request_changes` and starting our own
        // would replace the SAS we already accepted.
        if matches!(verification_request.state(), VerificationRequestState::Transitioned { .. }) {
            return Ok(());
        }

        match verification_request.start_sas().await {
            Ok(Some(verification)) => {
                *self.sas_verification.write().unwrap() = Some(verification.clone());

                if let Some(delegate) = Self::current_delegate(&self.delegate) {
                    delegate.did_start_sas_verification()
                }

                let delegate = self.delegate.clone();
                get_runtime_handle().spawn(Self::listen_to_sas_verification_changes(
                    verification,
                    delegate,
                    self.sas_cancel_info.clone(),
                ));
            }
            _ => {
                if let Some(delegate) = Self::current_delegate(&self.delegate) {
                    delegate.did_fail()
                }
            }
        }

        Ok(())
    }

    /// Confirm that the short auth strings match on both sides.
    pub async fn approve_verification(&self) -> Result<(), ClientError> {
        let sas_verification = self.sas_verification.read().unwrap().clone();

        let Some(sas_verification) = sas_verification else {
            return Err(ClientError::from_str("SAS verification missing", None));
        };

        Ok(sas_verification.confirm().await?)
    }

    /// Reject the short auth string
    pub async fn decline_verification(&self) -> Result<(), ClientError> {
        let sas_verification = self.sas_verification.read().unwrap().clone();

        let Some(sas_verification) = sas_verification else {
            return Err(ClientError::from_str("SAS verification missing", None));
        };

        Ok(sas_verification.mismatch().await?)
    }

    /// Cancel the current verification request
    pub async fn cancel_verification(&self) -> Result<(), ClientError> {
        let verification_request = self.verification_request.read().unwrap().clone();

        let Some(verification_request) = verification_request else {
            return Err(ClientError::from_str("Verification request missing.", None));
        };

        Ok(verification_request.cancel().await?)
    }

    /// Get the cancel info for the verification request, if it was cancelled
    pub fn request_cancel_info(&self) -> Option<SessionVerificationCancelInfo> {
        self.request_cancel_info.read().unwrap().clone()
    }

    /// Get the cancel info for the SAS verification, if it was cancelled
    pub fn sas_cancel_info(&self) -> Option<SessionVerificationCancelInfo> {
        self.sas_cancel_info.read().unwrap().clone()
    }
}

impl SessionVerificationController {
    pub(crate) fn new(
        encryption: Encryption,
        user_identity: UserIdentity,
        account: Account,
    ) -> Self {
        SessionVerificationController {
            encryption,
            user_identity,
            account,
            delegate: Arc::new(RwLock::new(None)),
            verification_request: Arc::new(RwLock::new(None)),
            sas_verification: Arc::new(RwLock::new(None)),
            request_cancel_info: Arc::new(RwLock::new(None)),
            sas_cancel_info: Arc::new(RwLock::new(None)),
        }
    }

    /// Ask the controller to process an incoming request based on the sender
    /// and flow identifier. It will fetch the request, verify that it's in the
    /// correct state and then and notify the delegate.
    pub(crate) async fn process_incoming_verification_request(
        &self,
        sender: &UserId,
        flow_id: impl AsRef<str>,
    ) {
        let cross_signing_status = self.encryption.cross_signing_status().await;

        if sender != self.user_identity.user_id() {
            if !cross_signing_status.as_ref().is_some_and(|status| status.is_complete()) {
                error!(
                    "Cannot verify other users until our own device's cross-signing status \
                     is complete: {cross_signing_status:?}"
                );
                return;
            }
        } else if !cross_signing_status.as_ref().is_some_and(|status| status.has_self_signing) {
            // Signing one of our own devices needs the private self-signing
            // key. Not having it is only fine while we are the session that is
            // about to be verified. If we are already verified the flow could
            // only fail, so don't surface the request at all.
            let we_are_verified = self
                .encryption
                .get_own_device()
                .await
                .ok()
                .flatten()
                .is_some_and(|device| device.is_cross_signed_by_owner());

            if we_are_verified {
                error!(
                    "Cannot verify another one of our devices, this session is missing \
                     the private self-signing key: {cross_signing_status:?}"
                );
                return;
            }
        }

        let Some(request) = self.encryption.get_verification_request(sender, flow_id).await else {
            error!("Failed retrieving verification request");
            return;
        };

        let VerificationRequestState::Requested { other_device_data, .. } = request.state() else {
            error!("Received verification request event but the request is in the wrong state.");
            return;
        };

        let Ok(sender_profile) = UserProfile::fetch(&self.account, sender).await else {
            error!("Failed fetching user profile for verification request");
            return;
        };

        if let Some(delegate) = Self::current_delegate(&self.delegate) {
            delegate.did_receive_verification_request(SessionVerificationRequestDetails {
                sender_profile,
                flow_id: request.flow_id().into(),
                device_id: other_device_data.device_id().into(),
                device_display_name: other_device_data.display_name().map(str::to_owned),
                first_seen_timestamp: other_device_data.first_time_seen_ts().into(),
            });
        }
    }

    fn set_ongoing_verification_request(
        &self,
        verification_request: VerificationRequest,
    ) -> Result<(), ClientError> {
        if let Some(ongoing_verification_request) =
            self.verification_request.read().unwrap().clone()
            && !ongoing_verification_request.is_done()
            && !ongoing_verification_request.is_cancelled()
        {
            return Err(ClientError::from_str("There is another verification flow ongoing.", None));
        }

        *self.verification_request.write().unwrap() = Some(verification_request.clone());

        get_runtime_handle().spawn(Self::listen_to_verification_request_changes(
            verification_request,
            self.sas_verification.clone(),
            self.delegate.clone(),
            self.request_cancel_info.clone(),
            self.sas_cancel_info.clone(),
        ));

        Ok(())
    }

    /// Clone the current delegate out of the lock, releasing the read guard
    /// before it is returned. Callbacks must never be invoked while the guard
    /// is held: a delegate that detaches itself via `set_delegate` (which takes
    /// the write guard) would otherwise deadlock. See issue #6669.
    fn current_delegate(
        delegate: &Delegate,
    ) -> Option<Arc<dyn SessionVerificationControllerDelegate>> {
        delegate.read().unwrap().clone()
    }

    async fn listen_to_verification_request_changes(
        verification_request: VerificationRequest,
        sas_verification: Arc<RwLock<Option<SasVerification>>>,
        delegate: Delegate,
        request_cancel_info: Arc<RwLock<Option<SessionVerificationCancelInfo>>>,
        sas_cancel_info: Arc<RwLock<Option<SessionVerificationCancelInfo>>>,
    ) {
        let mut stream = verification_request.changes();

        while let Some(state) = stream.next().await {
            match state {
                VerificationRequestState::Transitioned { verification } => {
                    let Some(verification) = verification.sas() else {
                        error!("Invalid, non-sas verification flow. Returning.");
                        return;
                    };

                    *sas_verification.write().unwrap() = Some(verification.clone());

                    if verification.accept().await.is_ok() {
                        if let Some(current_delegate) = Self::current_delegate(&delegate) {
                            current_delegate.did_start_sas_verification()
                        }

                        get_runtime_handle().spawn(Self::listen_to_sas_verification_changes(
                            verification,
                            delegate.clone(),
                            sas_cancel_info.clone(),
                        ));
                    } else if let Some(current_delegate) = Self::current_delegate(&delegate) {
                        current_delegate.did_fail()
                    }
                }
                // Only notify when the other side accepted our request. When we are the
                // ones accepting, the state changes before our `m.key.verification.ready`
                // is sent, so callers must rely on `accept_verification_request` returning.
                VerificationRequestState::Ready { .. } if verification_request.we_started() => {
                    if let Some(current_delegate) = Self::current_delegate(&delegate) {
                        current_delegate.did_accept_verification_request()
                    }
                }
                VerificationRequestState::Cancelled(cancel_info) => {
                    let info = SessionVerificationCancelInfo::from(cancel_info);
                    warn!(
                        "Verification request cancelled: code={}, reason={}, by_us={}",
                        info.cancel_code, info.reason, info.cancelled_by_us
                    );
                    *request_cancel_info.write().unwrap() = Some(info);
                    if let Some(current_delegate) = Self::current_delegate(&delegate) {
                        current_delegate.did_cancel();
                    }

                    // The request can't change anymore.
                    break;
                }
                // The request can't change anymore. Stop listening, otherwise this task
                // would keep the request, and the `Client` it holds, alive forever: the
                // stream only ends once the request is dropped.
                VerificationRequestState::Done => break,
                _ => {}
            }
        }
    }

    async fn listen_to_sas_verification_changes(
        sas: SasVerification,
        delegate: Delegate,
        sas_cancel_info: Arc<RwLock<Option<SessionVerificationCancelInfo>>>,
    ) {
        let mut stream = sas.changes();

        while let Some(state) = stream.next().await {
            match state {
                SasState::KeysExchanged { emojis, decimals } => {
                    if let Some(current_delegate) = Self::current_delegate(&delegate) {
                        if let Some(emojis) = emojis {
                            current_delegate.did_receive_verification_data(
                                SessionVerificationData::Emojis {
                                    emojis: emojis
                                        .emojis
                                        .into_iter()
                                        .map(|emoji| {
                                            Arc::new(SessionVerificationEmoji {
                                                symbol: emoji.symbol.to_owned(),
                                                description: emoji.description.to_owned(),
                                            })
                                        })
                                        .collect(),
                                    indices: emojis.indices.to_vec(),
                                },
                            );
                        } else {
                            current_delegate.did_receive_verification_data(
                                SessionVerificationData::Decimals {
                                    values: vec![decimals.0, decimals.1, decimals.2],
                                },
                            )
                        }
                    }
                }
                SasState::Done { .. } => {
                    if let Some(current_delegate) = Self::current_delegate(&delegate) {
                        current_delegate.did_finish()
                    }
                    break;
                }
                SasState::Cancelled(cancel_info) => {
                    let info = SessionVerificationCancelInfo::from(cancel_info);
                    warn!(
                        "SAS verification cancelled: code={}, reason={}, by_us={}",
                        info.cancel_code, info.reason, info.cancelled_by_us
                    );
                    *sas_cancel_info.write().unwrap() = Some(info);
                    if let Some(current_delegate) = Self::current_delegate(&delegate) {
                        current_delegate.did_cancel()
                    }
                    break;
                }
                SasState::Created { .. }
                | SasState::Started { .. }
                | SasState::Accepted { .. }
                | SasState::Confirmed => (),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, RwLock};

    use super::{
        Delegate, SessionVerificationController, SessionVerificationControllerDelegate,
        SessionVerificationData, SessionVerificationRequestDetails,
    };

    /// A delegate that detaches itself from within a callback. The only
    /// documented way to detach is `set_delegate(None)`, which takes the
    /// delegate write guard. Mirrors the deadlock repro from issue #6669.
    struct ReentrantDelegate {
        slot: Delegate,
    }

    impl SessionVerificationControllerDelegate for ReentrantDelegate {
        fn did_cancel(&self) {
            *self.slot.write().unwrap() = None;
        }
        fn did_receive_verification_request(&self, _: SessionVerificationRequestDetails) {}
        fn did_accept_verification_request(&self) {}
        fn did_start_sas_verification(&self) {}
        fn did_receive_verification_data(&self, _: SessionVerificationData) {}
        fn did_fail(&self) {}
        fn did_finish(&self) {}
    }

    #[test]
    fn invoking_a_callback_does_not_hold_the_delegate_read_guard() {
        let slot: Delegate = Arc::new(RwLock::new(None));
        *slot.write().unwrap() = Some(Arc::new(ReentrantDelegate { slot: slot.clone() }));

        // `current_delegate` must release the read guard before the callback
        // runs. If it held the guard, the re-entrant `set_delegate` (write
        // guard) inside `did_cancel` would deadlock here.
        if let Some(delegate) = SessionVerificationController::current_delegate(&slot) {
            delegate.did_cancel();
        }

        assert!(slot.read().unwrap().is_none(), "delegate should have detached itself");
    }

    /// Device B accepts the verification request that device A sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn approving_after_simultaneous_starts_confirms_the_winning_sas_as_responder() {
        approve_after_simultaneous_starts(false).await;
    }

    /// Device B sends the verification request and device A accepts it.
    #[tokio::test(flavor = "multi_thread")]
    async fn approving_after_simultaneous_starts_confirms_the_winning_sas_as_requester() {
        approve_after_simultaneous_starts(true).await;
    }

    /// Devices A and B both send `m.key.verification.start`, and A's start
    /// reaches B while B's own `/sendToDevice` request is still in flight. A's
    /// device ID sorts lower, so A's SAS wins and replaces B's. Approving on B
    /// must then confirm A's SAS, the one whose emoji are shown, so that the
    /// verification completes.
    ///
    /// B is our device, the one using the `SessionVerificationController`. A is
    /// the other device, and uses the SDK directly.
    async fn approve_after_simultaneous_starts(we_request: bool) {
        use std::{future::poll_fn, pin::pin, sync::Mutex, task::Poll, time::Duration};

        use matrix_sdk::{
            Client,
            encryption::verification::{SasState, VerificationRequest, VerificationRequestState},
            test_utils::{
                mocks::{MatrixMockServer, encryption::PendingToDeviceMessages},
                wiremock::{Mock, ResponseTemplate, matchers},
            },
        };
        use ruma::{owned_device_id, owned_user_id};

        let server = MatrixMockServer::new().await;
        server.mock_crypto_endpoints_preset().await;

        let user_id = owned_user_id!("@alice:example.org");
        // Device B, whose start loses because its device ID sorts higher.
        let ours = server
            .client_builder_for_crypto_end_to_end(&user_id, &owned_device_id!("BBBBBBBBBB"))
            .build()
            .await;
        // Device A, whose start wins.
        let other = server
            .client_builder_for_crypto_end_to_end(&user_id, &owned_device_id!("AAAAAAAAAA"))
            .build()
            .await;

        // Upload both devices' keys and let each one learn about the other.
        server.mock_sync().ok_and_run(&ours, |_| {}).await;
        server.mock_sync().ok_and_run(&other, |_| {}).await;
        ours.encryption().bootstrap_cross_signing(None).await.unwrap();
        for client in [&ours, &other] {
            server
                .mock_sync()
                .ok_and_run(client, |b| {
                    b.add_change_device(&user_id);
                })
                .await;
        }

        let queue: Arc<Mutex<PendingToDeviceMessages>> = Arc::default();
        let _capture = server.capture_put_to_device_traffic(queue.clone()).await;
        // Once verified, a device asks all its other devices for secrets; the
        // capture above only handles messages addressed to one device.
        let _to_all_devices = Mock::given(matchers::method("PUT"))
            .and(matchers::path_regex(r"/sendToDevice/"))
            .and(matchers::body_string_contains(r#""*""#))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .with_priority(1)
            .mount_as_scoped(server.server())
            .await;

        // Sync the queued to-device messages, and send what the client replies.
        let deliver = async |client: &Client| {
            server.sync_back_pending_to_device_messages(queue.clone(), client).await;
            server.mock_sync().ok_and_run(client, |_| {}).await;
        };

        // One device requests the verification, the other one accepts it.
        let (requester, responder) = if we_request { (&ours, &other) } else { (&other, &ours) };
        let requested = requester
            .encryption()
            .get_device(&user_id, responder.device_id().unwrap())
            .await
            .unwrap()
            .unwrap()
            .request_verification()
            .await
            .unwrap();
        deliver(responder).await;
        let received = responder
            .encryption()
            .get_verification_request(&user_id, requested.flow_id())
            .await
            .expect("the responder should have received the verification request");
        let (request, other_request) =
            if we_request { (requested, received.clone()) } else { (received.clone(), requested) };

        let user_identity = ours.encryption().get_user_identity(&user_id).await.unwrap().unwrap();
        let controller =
            SessionVerificationController::new(ours.encryption(), user_identity, ours.account());
        controller.set_ongoing_verification_request(request.clone()).unwrap();
        received.accept().await.unwrap();
        deliver(requester).await;

        // A starts the SAS first; its start is now on its way to B.
        other_request.start_sas().await.unwrap().expect("the other device started a SAS");

        // Send B's own start, but don't let the call return before A's arrived.
        let mut start = pin!(controller.start_sas_verification());
        poll_fn(|cx| {
            assert!(start.as_mut().poll(cx).is_pending(), "our start should still be in flight");
            match request.state() {
                VerificationRequestState::Transitioned { .. } => Poll::Ready(()),
                _ => Poll::Pending,
            }
        })
        .await;
        deliver(&ours).await;
        // Wait for B's request listener to store A's SAS.
        while !controller
            .sas_verification
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|sas| !matches!(sas.state(), SasState::Created { .. }))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        start.await.unwrap();

        let sas = |request: &VerificationRequest| match request.state() {
            VerificationRequestState::Transitioned { verification } => verification.sas().unwrap(),
            state => panic!("the request should use a SAS, it is {state:?}"),
        };
        let (winner, theirs) = (sas(&request), sas(&other_request));

        // Exchange the keys of A's SAS, then A confirms.
        tokio::time::timeout(Duration::from_secs(120), async {
            while !(winner.can_be_presented() && theirs.can_be_presented()) {
                deliver(&other).await;
                deliver(&ours).await;
            }
        })
        .await
        .expect("both sides should have exchanged keys");
        theirs.confirm().await.unwrap();
        deliver(&ours).await;

        // The user compares the emoji and approves on B.
        controller.approve_verification().await.unwrap();
        deliver(&other).await;

        assert!(
            theirs.is_done(),
            "approving did not confirm the SAS the request uses, so the other device got no MAC \
             and is stuck in {:?}",
            theirs.state()
        );
    }
}
