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

#[cfg(feature = "experimental-prelude")]
use std::ops::Deref;
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Debug,
    path::PathBuf,
    pin::pin,
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::{Context as _, anyhow};
#[cfg(not(target_family = "wasm"))]
use matrix_sdk::media::MediaFileHandle as SdkMediaFileHandle;
pub use matrix_sdk::sliding_sync::Version as SdkSlidingSyncVersion;
use matrix_sdk::{
    Account, AuthApi, AuthSession, Client as MatrixClient, Error, SessionChange, SessionTokens,
    Subscriber, ToDeviceMessage as SdkToDeviceMessage,
    authentication::oauth::{
        ClientId, OAuthAuthorizationData, OAuthError as SdkOAuthError, OAuthSession,
        qrcode::QrCodeLoginSupport,
    },
    deserialized_responses::RawAnySyncOrStrippedTimelineEvent,
    event_cache::SearchBackfillStrategy,
    executor::AbortOnDrop,
    media::{
        DefaultMediaFetcher, MediaFormat, MediaRequestParameters, MediaRetentionPolicy,
        MediaThumbnailSettings,
    },
    ruma::{
        EventEncryptionAlgorithm, RoomId, TransactionId, UInt, UserId,
        api::client::{
            account::request_openid_token,
            discovery::get_authorization_server_metadata::v1::Prompt as RumaOAuthPrompt,
            membership::get_mutual_rooms,
            presence::get_presence,
            push::{EmailPusherData, PusherIds, PusherInit, PusherKind as RumaPusherKind},
            retention::{RoomIdOrAllRooms, get_retention_configuration},
            room::{Visibility, create_room},
            session::get_login_types,
            user_directory::search_users,
        },
        events::{
            AnyInitialStateEvent, InitialStateEvent,
            room::{
                avatar::RoomAvatarEventContent, encryption::RoomEncryptionEventContent,
                message::MessageType,
            },
        },
        serde::Raw,
    },
    store::RoomLoadSettings as SdkRoomLoadSettings,
    sync::{Notification, SyncNotifications},
    task_monitor::BackgroundTaskFailureReason,
};
#[cfg(feature = "sqlite")]
use matrix_sdk::{
    EVENT_CACHE_STORE_DATABASE_NAME, MEDIA_STORE_DATABASE_NAME, STATE_STORE_DATABASE_NAME,
};
#[cfg(feature = "experimental-x509-identity-verification")]
use matrix_sdk_base::crypto::x509::RawX509Signature;
use matrix_sdk_common::{
    SendOutsideWasm, SyncOutsideWasm, cross_process_lock::CrossProcessLockConfig, stream::StreamExt,
};
use matrix_sdk_ui::{
    notification_client::{
        NotificationClient as MatrixNotificationClient,
        NotificationProcessSetup as MatrixNotificationProcessSetup,
    },
    spaces::SpaceService as UISpaceService,
    unable_to_decrypt_hook::UtdHookManager,
};
use mime::Mime;
use oauth2::Scope;
use ruma::{
    MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedMxcUri, OwnedServerName, RoomAliasId,
    RoomOrAliasId, ServerName,
    api::{
        client::{
            alias::get_alias,
            delayed_events::update_delayed_event::UpdateAction,
            discovery::get_authorization_server_metadata::v1::{
                AccountManagementActionData, DeviceDeleteData, DeviceViewData,
            },
            profile::{AvatarUrl, Call, DisplayName, ProfileFieldName, StaticProfileField, Status},
            room::create_room::{RoomPowerLevelsContentOverride, v3::CreationContent},
            rtc::RtcTransport as RumaRtcTransport,
            uiaa::{self, EmailUserIdentifier, Password, UserIdentifier},
        },
        error::ErrorKind,
    },
    events::{
        AnyMessageLikeEventContent, AnyStrippedStateEvent, AnySyncTimelineEvent,
        AnyToDeviceEventContent, GlobalAccountDataEvent as RumaGlobalAccountDataEvent,
        RoomAccountDataEvent as RumaRoomAccountDataEvent, RoomAccountDataEventType,
        ToDeviceEventType,
        direct::DirectEventContent,
        fully_read::FullyReadEventContent,
        identity_server::IdentityServerEventContent,
        ignored_user_list::IgnoredUserListEventContent,
        key::verification::request::ToDeviceKeyVerificationRequestEvent,
        marked_unread::{MarkedUnreadEventContent, UnstableMarkedUnreadEventContent},
        push_rules::PushRulesEventContent,
        room::{
            history_visibility::RoomHistoryVisibilityEventContent,
            join_rules::{
                AllowRule as RumaAllowRule, JoinRule as RumaJoinRule, RoomJoinRulesEventContent,
            },
            member::MembershipState,
            message::{OriginalSyncRoomMessageEvent, Relation},
        },
        secret_storage::{
            default_key::SecretStorageDefaultKeyEventContent, key::SecretStorageKeyEventContent,
        },
        tag::TagEventContent,
    },
    push::{HttpPusherData as RumaHttpPusherData, PushFormat as RumaPushFormat},
    room::RoomType,
    to_device::DeviceIdOrAllDevices,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue as RawJsonValue};
use tokio::sync::{RwLock, broadcast::error::RecvError};
use tracing::{debug, error, warn};
use url::Url;

use super::{
    room::{RequestConfigOverride, Room, room_info::RoomInfo},
    session_verification::SessionVerificationController,
};
#[cfg(not(target_family = "wasm"))]
use crate::http_client::HttpClient;
use crate::{
    ClientError,
    authentication::{
        HomeserverLoginDetails, OAuthConfiguration, OAuthError, SsoError, SsoHandler,
    },
    client,
    content_scanner::ContentScanner,
    encryption::{Encryption, EventEncryptionInfo},
    live_locations_observer::BeaconInfoUpdate,
    notification::{
        NotificationClient, NotificationClientTimeouts, NotificationEvent, NotificationItem,
        NotificationRoomInfo, NotificationSenderInfo,
    },
    notification_settings::NotificationSettings,
    qr_code::{GrantLoginWithQrCodeHandler, LoginWithQrCodeHandler},
    room::{RoomHistoryVisibility, RoomInfoListener, RoomRetentionPolicy, RoomSendQueueUpdate},
    room_directory_search::RoomDirectorySearch,
    room_preview::RoomPreview,
    ruma::{
        AccountDataEvent, AccountDataEventType, InviteAvatars, InvitePermissionAction,
        InvitePermissionState, MediaPreviewConfig, MediaPreviews, MediaSource, PresenceState,
        RoomAccountDataEvent, UserCall, UserStatus,
    },
    runtime::get_runtime_handle,
    spaces::SpaceService,
    sync_service::{SyncService, SyncServiceBuilder},
    sync_v2::{SyncListenerV2, SyncResponseV2, SyncSettingsV2},
    task_handle::TaskHandle,
    utd::{UnableToDecryptDelegate, UtdHook},
    utils::{AsyncRuntimeDropped, u64_to_uint},
};

#[derive(Clone, uniffi::Record)]
pub struct PusherIdentifiers {
    pub pushkey: String,
    pub app_id: String,
}

impl From<PusherIdentifiers> for PusherIds {
    fn from(value: PusherIdentifiers) -> Self {
        Self::new(value.pushkey, value.app_id)
    }
}

#[derive(Clone, uniffi::Record)]
pub struct HttpPusherData {
    pub url: String,
    pub format: Option<PushFormat>,
    pub default_payload: Option<String>,
}

#[derive(Clone, uniffi::Enum)]
pub enum PusherKind {
    Http { data: HttpPusherData },
    Email,
}

impl TryFrom<PusherKind> for RumaPusherKind {
    type Error = anyhow::Error;

    fn try_from(value: PusherKind) -> anyhow::Result<Self> {
        match value {
            PusherKind::Http { data } => {
                let mut ruma_data = RumaHttpPusherData::new(data.url);
                if let Some(payload) = data.default_payload {
                    let json: Value = serde_json::from_str(&payload)?;
                    ruma_data.data.insert("default_payload".to_owned(), json);
                }
                ruma_data.format = data.format.map(Into::into);
                Ok(Self::Http(ruma_data))
            }
            PusherKind::Email => {
                let ruma_data = EmailPusherData::new();
                Ok(Self::Email(ruma_data))
            }
        }
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum PushFormat {
    EventIdOnly,
}

impl From<PushFormat> for RumaPushFormat {
    fn from(value: PushFormat) -> Self {
        match value {
            client::PushFormat::EventIdOnly => Self::EventIdOnly,
        }
    }
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait ClientDelegate: SyncOutsideWasm + SendOutsideWasm {
    /// A callback invoked whenever the SDK runs into an unknown token error.
    fn did_receive_auth_error(&self, is_soft_logout: bool);

    /// A callback invoked when a background task registered with the client's
    /// task monitor encounters an error.
    ///
    /// Can default to an empty implementation, if the embedder doesn't care
    /// about handling background jobs errors.
    fn on_background_task_error_report(
        &self,
        task_name: String,
        error: BackgroundTaskFailureReason,
    );
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait ClientSessionDelegate: SyncOutsideWasm + SendOutsideWasm {
    fn retrieve_session_from_keychain(&self, user_id: String) -> Result<Session, ClientError>;
    fn save_session_in_keychain(&self, session: Session);
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait ProgressWatcher: SyncOutsideWasm + SendOutsideWasm {
    fn transmission_progress(&self, progress: TransmissionProgress);
}

impl dyn ProgressWatcher {
    /// Spawn an async task to forward updates from a `SharedObservable` to this
    /// watcher.
    fn spawn_progress_forwarding_task(
        self: Box<dyn ProgressWatcher>,
        mut subscriber: Subscriber<matrix_sdk::TransmissionProgress>,
    ) {
        get_runtime_handle().spawn(async move {
            while let Some(progress) = subscriber.next().await {
                self.transmission_progress(progress.into());
            }
        });
    }
}

/// A listener to the global (client-wide) update reporter of the send queue.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait SendQueueRoomUpdateListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called every time the send queue emits an update for a given room.
    fn on_update(&self, room_id: String, update: RoomSendQueueUpdate);
}

/// A listener to the global (client-wide) error reporter of the send queue.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait SendQueueRoomErrorListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called every time the send queue has ran into an error for a given room,
    /// which will disable the send queue for that particular room.
    fn on_error(&self, room_id: String, error: ClientError);
}

/// A listener for changes of global account data events.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait AccountDataListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called when a global account data event has changed.
    fn on_change(&self, event: AccountDataEvent);
}

/// A listener for duplicate key upload errors triggered by requests to
/// /keys/upload.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait DuplicateKeyUploadErrorListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called once when uploading keys fails.
    fn on_duplicate_key_upload_error(&self, message: Option<DuplicateOneTimeKeyErrorMessage>);
}

/// A listener for the current user's client-wide beacon_info updates.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait BeaconInfoListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called whenever the current user's beacon_info changes in any room.
    fn on_update(&self, update: BeaconInfoUpdate);
}

/// A listener for the current user's global profile.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait ProfileListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called whenever the current user's global profile changes.
    fn on_update(&self, profile: UserProfile);
}

/// Information about the old and new key that caused a duplicate key upload
/// error in /keys/upload.
#[derive(uniffi::Record)]
pub struct DuplicateOneTimeKeyErrorMessage {
    /// The previously uploaded one-time key, encoded as unpadded base64.
    pub old_key: String,
    /// The one-time key we attempted to upload, encoded as unpadded base64
    pub new_key: String,
}

impl From<matrix_sdk::encryption::DuplicateOneTimeKeyErrorMessage>
    for DuplicateOneTimeKeyErrorMessage
{
    fn from(value: matrix_sdk::encryption::DuplicateOneTimeKeyErrorMessage) -> Self {
        Self { old_key: value.old_key.to_base64(), new_key: value.new_key.to_base64() }
    }
}

/// A listener for changes of room account data events.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait RoomAccountDataListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called when a room account data event was changed.
    fn on_change(&self, event: RoomAccountDataEvent, room_id: String);
}

/// A listener for notifications generated from sync responses.
///
/// This is called during sync for each event that triggers a notification based
/// on the user's push rules.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait SyncNotificationListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called when a notifying event is received during sync.
    fn on_notification(&self, notification: NotificationItem, room_id: String);
}

/// A listener for the notifications of each sync response.
///
/// See [`Client::set_notification_event_listener`].
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait NotificationEventListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called with the notifications of a sync response, grouped by the ID of
    /// their room, in the order they were received in each room.
    ///
    /// The event of each notification is either a timeline event whose push
    /// actions include `notify`, or an invite of the current user to the room.
    ///
    /// It isn't called for sync responses without any such notification.
    fn on_notifications(&self, notifications: HashMap<String, Vec<NotificationItem>>);
}

/// A foreign trait for low-level types which can sign messages using an
/// X.509-certified key pair.
#[cfg(feature = "experimental-x509-identity-verification")]
#[matrix_sdk_ffi_macros::export(with_foreign)]
pub trait RawX509Signer: SyncOutsideWasm + SendOutsideWasm + Debug {
    /// Create a signature for the given message using our private key
    ///
    /// Note: the matrix-rust-sdk implementation supports asynchronous signing,
    /// but (for now) in this FFI we only support synchronous.
    fn sign(&self, message: Vec<u8>) -> Result<RawX509Signature, ClientError>;

    /// Return the "not after" time for the certificate's validity period as a
    /// number of milliseconds since the UNIX epoch.
    fn validity_not_after(&self) -> Result<u64, ClientError>;
}

/// A foreign trait for low-level types which can verify messages which were
/// signed using an X.509-certified key pair.
#[cfg(feature = "experimental-x509-identity-verification")]
#[matrix_sdk_ffi_macros::export(with_foreign)]
pub trait RawX509Verifier: SyncOutsideWasm + SendOutsideWasm + Debug {
    /// Check if the given signature is a valid X.509 signature for the given
    /// message.
    ///
    /// Also validates that the certificate used for the signature is issued via
    /// one of our trusted CAs.
    fn verify(&self, message: Vec<u8>, sig: RawX509Signature) -> bool;
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct TransmissionProgress {
    pub current: u64,
    pub total: u64,
}

impl From<matrix_sdk::TransmissionProgress> for TransmissionProgress {
    fn from(value: matrix_sdk::TransmissionProgress) -> Self {
        Self {
            current: value.current.try_into().unwrap_or(u64::MAX),
            total: value.total.try_into().unwrap_or(u64::MAX),
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct OpenIdToken {
    pub access_token: String,
    pub token_type: String,
    pub matrix_server_name: String,
    pub expires_in_seconds: u64,
}

impl From<request_openid_token::v3::Response> for OpenIdToken {
    fn from(value: request_openid_token::v3::Response) -> Self {
        Self {
            access_token: value.access_token,
            token_type: serde_json::to_value(&value.token_type)
                .ok()
                .and_then(|value| value.as_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| format!("{:?}", value.token_type)),
            matrix_server_name: value.matrix_server_name.to_string(),
            expires_in_seconds: value.expires_in.as_secs(),
        }
    }
}

/// The server's message retention policy configuration.
///
/// See
/// [MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)
/// for more info.
#[derive(Clone, Debug, uniffi::Record)]
pub struct RetentionConfiguration {
    /// The server's default retention policy (`"*"`), if any.
    pub default_policy: Option<RoomRetentionPolicy>,
    /// Map between a room ID and the per-room override the server defines for
    /// that room.
    pub room_policies: HashMap<String, RoomRetentionPolicy>,
    /// Limits to apply to policies defined by `m.room.retention` state events.
    pub limits: RetentionLimits,
}

impl From<get_retention_configuration::msc1763::Response> for RetentionConfiguration {
    fn from(value: get_retention_configuration::msc1763::Response) -> Self {
        let mut default_policy = None;
        let mut room_policies = HashMap::new();

        for (room, policy) in value.policies {
            match room {
                RoomIdOrAllRooms::AllRooms => default_policy = Some(policy.into()),
                RoomIdOrAllRooms::RoomId(room_id) => {
                    room_policies.insert(room_id.to_string(), policy.into());
                }
            }
        }

        Self { default_policy, room_policies, limits: value.limits.into() }
    }
}

/// Limits to apply to policies defined by `m.room.retention` state events.
#[derive(Clone, Debug, uniffi::Record)]
pub struct RetentionLimits {
    /// Limits to apply to the minimum lifetime of `m.room.retention` policies.
    pub min_lifetime: Option<RetentionLifetimeLimits>,
    /// Limits to apply to the maximum lifetime of `m.room.retention` policies.
    pub max_lifetime: Option<RetentionLifetimeLimits>,
}

impl From<get_retention_configuration::msc1763::RetentionLimits> for RetentionLimits {
    fn from(value: get_retention_configuration::msc1763::RetentionLimits) -> Self {
        Self {
            min_lifetime: value.min_lifetime.map(Into::into),
            max_lifetime: value.max_lifetime.map(Into::into),
        }
    }
}

/// Global limits for the per-room retention policy lifetimes.
#[derive(Clone, Debug, uniffi::Record)]
pub struct RetentionLifetimeLimits {
    /// The minimum accepted value for this limit.
    pub min: Option<Duration>,
    /// The maximum accepted value for this limit.
    pub max: Option<Duration>,
}

impl From<get_retention_configuration::msc1763::LifetimeLimits> for RetentionLifetimeLimits {
    fn from(value: get_retention_configuration::msc1763::LifetimeLimits) -> Self {
        Self { min: value.min(), max: value.max() }
    }
}

struct ClientDelegateData {
    /// The delegate itself, that will receive the callbacks.
    delegate: Arc<dyn ClientDelegate>,

    // The background task error listener task, that will forward errors
    // occurring in background jobs to the delegate.
    _background_error_listener_task: Arc<AbortOnDrop<()>>,
}

#[derive(uniffi::Object)]
pub struct Client {
    pub(crate) inner: AsyncRuntimeDropped<MatrixClient>,

    delegate_data: OnceLock<ClientDelegateData>,

    pub(crate) utd_hook_manager: OnceLock<Arc<UtdHookManager>>,

    session_verification_controller:
        Arc<tokio::sync::RwLock<Option<SessionVerificationController>>>,

    /// The path to the directory where the state store and the crypto store are
    /// located, if the `Client` instance has been built with a store (either
    /// SQLite or IndexedDB).
    #[cfg_attr(not(feature = "sqlite"), allow(unused))]
    store_path: Option<PathBuf>,

    /// The path to the directory where the event cache store and the media
    /// store are located, if the `Client` instance has been built with an
    /// SQLite store.
    #[cfg_attr(not(feature = "sqlite"), allow(unused))]
    cache_path: Option<PathBuf>,

    content_scanner: RwLock<Option<Arc<ContentScanner>>>,

    /// The listener set with [`Client::set_notification_event_listener`], if
    /// any.
    notification_event_listener: NotificationEventListenerSlot,
}

/// Where the current [`NotificationEventListener`] is stored.
type NotificationEventListenerSlot =
    Arc<std::sync::RwLock<Option<Arc<dyn NotificationEventListener>>>>;

impl Client {
    pub async fn new(
        sdk_client: MatrixClient,
        session_delegate: Option<Arc<dyn ClientSessionDelegate>>,
        store_path: Option<PathBuf>,
        cache_path: Option<PathBuf>,
    ) -> Result<Self, ClientError> {
        let session_verification_controller: Arc<
            tokio::sync::RwLock<Option<SessionVerificationController>>,
        > = Default::default();
        // The event handlers are owned by the SDK client, and the controller
        // holds on to the SDK client too: they must only hold a weak
        // reference to the controller, or the SDK client would never be
        // dropped.
        let controller = Arc::downgrade(&session_verification_controller);
        sdk_client.add_event_handler(
            move |event: ToDeviceKeyVerificationRequestEvent| async move {
                let Some(controller) = controller.upgrade() else { return };

                if let Some(session_verification_controller) = &*controller.read().await {
                    session_verification_controller
                        .process_incoming_verification_request(
                            &event.sender,
                            event.content.transaction_id,
                        )
                        .await;
                }
            },
        );

        let controller = Arc::downgrade(&session_verification_controller);
        sdk_client.add_event_handler(move |event: OriginalSyncRoomMessageEvent| async move {
            let Some(controller) = controller.upgrade() else { return };

            if let MessageType::VerificationRequest(_) = &event.content.msgtype
                && let Some(session_verification_controller) = &*controller.read().await
            {
                session_verification_controller
                    .process_incoming_verification_request(&event.sender, event.event_id)
                    .await;
            }
        });

        // A single handler of the notifications of each sync response is
        // registered for the lifetime of the client, since the SDK can't
        // unregister one: setting or unsetting the listener only changes what
        // this handler forwards notifications to. Like above, it only holds a
        // weak reference to the listener, which the app may make hold on to
        // this client.
        let notification_event_listener = NotificationEventListenerSlot::default();
        let listener_slot = Arc::downgrade(&notification_event_listener);
        sdk_client
            .register_sync_notifications_handler(move |notifications, client| {
                let listener_slot = listener_slot.clone();
                async move {
                    let Some(listener_slot) = listener_slot.upgrade() else { return };
                    // Clone the listener out so the lock isn't held while
                    // calling it.
                    let Some(listener) = listener_slot.read().unwrap().clone() else { return };

                    let notifications =
                        notification_items_for_listener(notifications, &client).await;

                    if !notifications.is_empty() {
                        listener.on_notifications(notifications);
                    }
                }
            })
            .await;

        let store_mode = sdk_client.cross_process_lock_config();

        let client = Client {
            inner: AsyncRuntimeDropped::new(sdk_client.clone()),
            delegate_data: OnceLock::new(),
            utd_hook_manager: OnceLock::new(),
            session_verification_controller,
            store_path,
            cache_path,
            content_scanner: Default::default(),
            notification_event_listener,
        };

        match store_mode {
            CrossProcessLockConfig::MultiProcess { holder_name } => {
                if session_delegate.is_none() {
                    Err(anyhow::anyhow!(
                        "missing session delegates with multi-process lock configuration"
                    ))?;
                }
                client.inner.oauth().enable_cross_process_refresh_lock(holder_name.clone()).await?;
            }
            CrossProcessLockConfig::SingleProcess => {}
        }

        if let Some(session_delegate) = session_delegate {
            client.inner.set_session_callbacks(
                {
                    let session_delegate = session_delegate.clone();
                    Box::new(move |client| {
                        let session_delegate = session_delegate.clone();
                        let user_id = client.user_id().context("user isn't logged in")?;
                        Ok(Self::retrieve_session(session_delegate, user_id)?)
                    })
                },
                {
                    let session_delegate = session_delegate.clone();
                    Box::new(move |client| {
                        let session_delegate = session_delegate.clone();
                        Ok(Self::save_session(session_delegate, client)?)
                    })
                },
            )?;
        }

        Ok(client)
    }

    #[cfg(feature = "experimental-prelude")]
    /// get hold of the inner actual matrix client for reusing in other crates
    pub fn cloned_inner(&self) -> MatrixClient {
        self.inner.clone().deref().clone()
    }
}

#[cfg(not(target_family = "wasm"))]
#[matrix_sdk_ffi_macros::export]
impl Client {
    /// The [`HttpClient`] used by this client, sharing its HTTP settings,
    /// request config and concurrency limits.
    pub fn http_client(&self) -> Arc<HttpClient> {
        Arc::new(HttpClient { inner: self.inner.http_client().clone() })
    }
}

#[matrix_sdk_ffi_macros::export]
impl Client {
    /// Perform database optimizations if any are available, i.e. vacuuming in
    /// SQLite.
    pub async fn optimize_stores(&self) -> Result<(), ClientError> {
        Ok(self.inner.optimize_stores().await?)
    }

    /// Pause the client for background suspension.
    ///
    /// This method:
    ///
    /// 1. Disables all send queues (prevents new message sends).
    /// 2. Pauses all database stores, waiting for in-flight operations and
    ///    releasing all connections and file locks.
    ///
    /// Call [`Client::resume()`] when the app returns to the foreground.
    ///
    /// # iOS
    ///
    /// Call this before the app is suspended to avoid `0xdead10cc` kills.
    /// Typically called from
    /// [`applicationDidEnterBackground`](https://developer.apple.com/documentation/uikit/uiapplicationdelegate/applicationdidenterbackground(_:))
    /// or an equivalent SwiftUI lifecycle event, _after_ stopping the
    /// `matrix_sdk_ui::sync_service::SyncService`.
    pub async fn pause(&self) -> Result<(), ClientError> {
        Ok(self.inner.pause().await?)
    }

    /// Resume the client after a [`Client::pause()`].
    ///
    /// Re-acquires store resources and re-enables send queues.
    ///
    /// If your app stopped the `matrix_sdk_ui::sync_service::SyncService`
    /// before pausing, restart it separately as appropriate for your app
    /// lifecycle.
    pub async fn resume(&self) -> Result<(), ClientError> {
        Ok(self.inner.resume().await?)
    }

    /// Returns the sizes of the existing stores, if known.
    pub async fn get_store_sizes(&self) -> Result<StoreSizes, ClientError> {
        Ok(self.inner.get_store_sizes().await?.into())
    }

    /// Information about login options for the client's homeserver.
    pub async fn homeserver_login_details(&self) -> Arc<HomeserverLoginDetails> {
        let oauth = self.inner.oauth();
        let (supports_oauth_login, supported_oauth_prompts) = match oauth.server_metadata().await {
            Ok(metadata) => {
                let prompts =
                    metadata.prompt_values_supported.into_iter().map(Into::into).collect();

                (true, prompts)
            }
            Err(error) => {
                error!("Failed to fetch OAuth provider metadata: {error}");
                (false, Default::default())
            }
        };

        let login_types = self.inner.matrix_auth().get_login_types().await.ok();
        let supports_password_login = login_types
            .as_ref()
            .map(|login_types| {
                login_types.flows.iter().any(|login_type| {
                    matches!(login_type, get_login_types::v3::LoginType::Password(_))
                })
            })
            .unwrap_or(false);
        let supports_sso_login = login_types
            .as_ref()
            .map(|login_types| {
                login_types
                    .flows
                    .iter()
                    .any(|login_type| matches!(login_type, get_login_types::v3::LoginType::Sso(_)))
            })
            .unwrap_or(false);
        let sliding_sync_version = self.sliding_sync_version();

        Arc::new(HomeserverLoginDetails {
            url: self.homeserver(),
            sliding_sync_version,
            supports_oauth_login,
            supported_oauth_prompts,
            supports_sso_login,
            supports_password_login,
        })
    }

    /// Login using a username and password.
    pub async fn login(
        &self,
        username: String,
        password: String,
        initial_device_name: Option<String>,
        device_id: Option<String>,
    ) -> Result<(), ClientError> {
        let mut builder = self.inner.matrix_auth().login_username(&username, &password);

        if let Some(initial_device_name) = initial_device_name.as_ref() {
            builder = builder.initial_device_display_name(initial_device_name);
        }

        if let Some(device_id) = device_id.as_ref() {
            builder = builder.device_id(device_id);
        }

        builder.send().await?;

        Ok(())
    }

    /// Login using JWT This is an implementation of the custom_login
    /// <https://docs.rs/matrix-sdk/latest/matrix_sdk/matrix_auth/struct.MatrixAuth.html#method.login_custom>
    /// For more information on logging in with JWT:
    /// <https://element-hq.github.io/synapse/latest/jwt.html>
    pub async fn custom_login_with_jwt(
        &self,
        jwt: String,
        initial_device_name: Option<String>,
        device_id: Option<String>,
    ) -> Result<(), ClientError> {
        let data = json!({ "token": jwt }).as_object().unwrap().clone();

        let mut builder = self.inner.matrix_auth().login_custom("org.matrix.login.jwt", data)?;

        if let Some(initial_device_name) = initial_device_name.as_ref() {
            builder = builder.initial_device_display_name(initial_device_name);
        }

        if let Some(device_id) = device_id.as_ref() {
            builder = builder.device_id(device_id);
        }

        builder.send().await?;

        Ok(())
    }

    /// Login using an email and password.
    pub async fn login_with_email(
        &self,
        email: String,
        password: String,
        initial_device_name: Option<String>,
        device_id: Option<String>,
    ) -> Result<(), ClientError> {
        let mut builder = self
            .inner
            .matrix_auth()
            .login_identifier(UserIdentifier::Email(EmailUserIdentifier::new(email)), &password);

        if let Some(initial_device_name) = initial_device_name.as_ref() {
            builder = builder.initial_device_display_name(initial_device_name);
        }

        if let Some(device_id) = device_id.as_ref() {
            builder = builder.device_id(device_id);
        }

        builder.send().await?;

        Ok(())
    }

    /// Returns a handler to start the SSO login process.
    pub(crate) async fn start_sso_login(
        self: &Arc<Self>,
        redirect_url: String,
        idp_id: Option<String>,
    ) -> Result<Arc<SsoHandler>, SsoError> {
        let auth = self.inner.matrix_auth();
        let url = auth
            .get_sso_login_url(redirect_url.as_str(), idp_id.as_deref())
            .await
            .map_err(|e| SsoError::Generic { message: e.to_string() })?;
        Ok(Arc::new(SsoHandler { client: Arc::clone(self), url }))
    }

    /// Requests the URL needed for opening a web view using OAuth. Once the web
    /// view has succeeded, call `login_with_oauth_callback` with the callback
    /// it returns. If a failure occurs and a callback isn't available, make
    /// sure to call `abort_oauth_auth` to inform the client of this.
    ///
    /// # Arguments
    ///
    /// - `oauth_configuration` - The configuration used to load the credentials
    ///   of the client if it is already registered with the authorization
    ///   server, or register the client and store its credentials if it isn't.
    ///
    /// - `prompt` - The desired user experience in the web UI. No value means
    ///   that the user wishes to login into an existing account, and a value of
    ///   `Create` means that the user wishes to register a new account.
    ///
    /// - `login_hint` - A generic login hint that an identity provider can use
    ///   to pre-fill the login form. The format of this hint is not restricted
    ///   by the spec as external providers all have their own way to handle the
    ///   hint. However, it should be noted that when providing a user ID as a
    ///   hint for MAS (with no upstream provider), then the format to use is
    ///   defined by [MSC4198].
    ///
    /// - `device_id` - The unique ID that will be associated with the session.
    ///   If not set, a random one will be generated. It can be an existing
    ///   device ID from a previous login call. Note that this should be done
    ///   only if the client also holds the corresponding encryption keys.
    ///
    /// - `additional_scopes` - Additional scopes to request from the
    ///   authorization server, e.g.
    ///   "urn:matrix:client:com.example.msc9999.foo". The scopes for API access
    ///   and the device ID according to the
    ///   [specification](https://spec.matrix.org/v1.15/client-server-api/#allocated-scope-tokens)
    ///   are always requested.
    ///
    ///   [MSC4198]: https://github.com/matrix-org/matrix-spec-proposals/pull/4198
    pub async fn url_for_oauth(
        &self,
        oauth_configuration: &OAuthConfiguration,
        prompt: Option<OAuthPrompt>,
        login_hint: Option<String>,
        device_id: Option<String>,
        additional_scopes: Option<Vec<String>>,
    ) -> Result<Arc<OAuthAuthorizationData>, OAuthError> {
        let registration_data = oauth_configuration.registration_data()?;
        let redirect_uri = oauth_configuration.redirect_uri()?;

        let device_id = device_id.map(OwnedDeviceId::from);

        let additional_scopes =
            additional_scopes.map(|scopes| scopes.into_iter().map(Scope::new).collect::<Vec<_>>());

        let mut url_builder = self.inner.oauth().login(
            redirect_uri,
            device_id,
            Some(registration_data),
            additional_scopes,
        );

        if let Some(prompt) = prompt {
            url_builder = url_builder.prompt(vec![prompt.into()]);
        }
        if let Some(login_hint) = login_hint {
            url_builder = url_builder.login_hint(login_hint);
        }

        let data = url_builder.build().await?;

        Ok(Arc::new(data))
    }

    /// Aborts an existing OAuth login operation that might have been cancelled,
    /// failed etc.
    pub async fn abort_oauth_auth(&self, authorization_data: Arc<OAuthAuthorizationData>) {
        self.inner.oauth().abort_login(&authorization_data.state).await;
    }

    /// Completes the OAuth login process.
    pub async fn login_with_oauth_callback(&self, callback_url: String) -> Result<(), OAuthError> {
        let url = Url::parse(&callback_url).or(Err(OAuthError::CallbackUrlInvalid))?;

        self.inner.oauth().finish_login(url.into()).await?;

        Ok(())
    }

    /// Create a handler for requesting an existing device to grant login to
    /// this device by way of a QR code.
    ///
    /// # Arguments
    ///
    /// - `oauth_configuration` - The data to restore or register the client
    ///   with the server.
    pub fn new_login_with_qr_code_handler(
        self: Arc<Self>,
        oauth_configuration: OAuthConfiguration,
    ) -> LoginWithQrCodeHandler {
        LoginWithQrCodeHandler::new(self.inner.oauth(), oauth_configuration)
    }

    /// Create a handler for granting login from this device to a new device by
    /// way of a QR code.
    pub fn new_grant_login_with_qr_code_handler(self: Arc<Self>) -> GrantLoginWithQrCodeHandler {
        GrantLoginWithQrCodeHandler::new(self.inner.oauth())
    }

    /// Restores the client from a `Session`.
    ///
    /// It reloads the entire set of rooms from the previous session.
    ///
    /// If you want to control the amount of rooms to reloads, check
    /// [`Client::restore_session_with`].
    pub async fn restore_session(&self, session: Session) -> Result<(), ClientError> {
        self.restore_session_with(session, RoomLoadSettings::All).await
    }

    /// Restores the client from a `Session`.
    ///
    /// It reloads a set of rooms controlled by [`RoomLoadSettings`].
    pub async fn restore_session_with(
        &self,
        session: Session,
        room_load_settings: RoomLoadSettings,
    ) -> Result<(), ClientError> {
        let sliding_sync_version = session.sliding_sync_version.clone();
        let auth_session: AuthSession = session.try_into()?;

        self.inner
            .restore_session_with(
                auth_session,
                room_load_settings
                    .try_into()
                    .map_err(|error| ClientError::from_str(error, None))?,
            )
            .await?;
        self.inner.set_sliding_sync_version(sliding_sync_version.try_into()?);

        Ok(())
    }

    /// Enables or disables all the room send queues at once.
    ///
    /// When connectivity is lost on a device, it is recommended to disable the
    /// room sending queues.
    ///
    /// This can be controlled for individual rooms, using
    /// [`Room::enable_send_queue`].
    pub async fn enable_all_send_queues(&self, enable: bool) {
        self.inner.send_queue().set_enabled(enable).await;
    }

    /// Enables or disables progress reporting for media uploads in the send
    /// queue.
    pub fn enable_send_queue_upload_progress(&self, enable: bool) {
        self.inner.send_queue().enable_upload_progress(enable);
    }

    /// Subscribe to the global send queue update reporter, at the client-wide
    /// level.
    ///
    /// The given listener will be immediately called with
    /// `RoomSendQueueUpdate::NewLocalEvent` for each local echo existing in the
    /// queue.
    pub async fn subscribe_to_send_queue_updates(
        &self,
        listener: Box<dyn SendQueueRoomUpdateListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let q = self.inner.send_queue();
        let local_echoes = q.local_echoes().await?;
        let mut subscriber = q.subscribe();

        for (room_id, local_echoes) in local_echoes {
            for local_echo in local_echoes {
                listener.on_update(
                    room_id.clone().into(),
                    RoomSendQueueUpdate::NewLocalEvent {
                        transaction_id: local_echo.transaction_id.into(),
                    },
                );
            }
        }

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            loop {
                match subscriber.recv().await {
                    Ok(update) => {
                        let room_id = update.room_id.to_string();
                        match update.update.try_into() {
                            Ok(update) => listener.on_update(room_id, update),
                            Err(err) => error!("error when converting send queue update: {err}"),
                        }
                    }
                    Err(err) => {
                        error!("error when listening to the send queue update reporter: {err}");
                    }
                }
            }
        }))))
    }

    /// Subscribe to the global enablement status of the send queue, at the
    /// client-wide level.
    ///
    /// The given listener will be immediately called with the initial value of
    /// the enablement status.
    pub fn subscribe_to_send_queue_status(
        &self,
        listener: Box<dyn SendQueueRoomErrorListener>,
    ) -> Arc<TaskHandle> {
        let q = self.inner.send_queue();
        let mut subscriber = q.subscribe_errors();

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            // Respawn tasks for rooms that had unsent events. At this point
            // we've just created the subscriber, so it'll be notified about
            // errors.
            q.respawn_tasks_for_rooms_with_unsent_requests().await;

            loop {
                match subscriber.recv().await {
                    Ok(report) => listener
                        .on_error(report.room_id.to_string(), ClientError::from_err(report.error)),
                    Err(err) => {
                        error!("error when listening to the send queue error reporter: {err}");
                    }
                }
            }
        })))
    }

    /// Subscribe to duplicate key upload errors triggered by requests to
    /// /keys/upload.
    pub fn subscribe_to_duplicate_key_upload_errors(
        &self,
        listener: Box<dyn DuplicateKeyUploadErrorListener>,
    ) -> Arc<TaskHandle> {
        let mut subscriber = self.inner.subscribe_to_duplicate_key_upload_errors();

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            loop {
                match subscriber.recv().await {
                    Ok(message) => {
                        listener.on_duplicate_key_upload_error(message.map(|m| m.into()))
                    }
                    Err(err) => {
                        error!("error when listening to key upload errors: {err}");
                    }
                }
            }
        })))
    }

    /// Subscribe to beacon_info updates for the current user across all rooms.
    ///
    /// The listener is only called for new matching updates; there is no
    /// initial replay.
    pub fn subscribe_to_own_beacon_info_updates(
        &self,
        listener: Box<dyn BeaconInfoListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let stream = self.inner.observe_own_beacon_info_updates()?;

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let mut stream = pin!(stream);

            while let Some(update) = stream.next().await {
                listener.on_update(update.into());
            }
        }))))
    }

    /// Subscribe to updates of global account data events.
    ///
    /// Be careful that only the most recent value can be observed. Subscribers
    /// are notified when a new value is sent, but there is no guarantee that
    /// they will see all values.
    pub fn observe_account_data_event(
        &self,
        event_type: AccountDataEventType,
        listener: Box<dyn AccountDataListener>,
    ) -> Arc<TaskHandle> {
        macro_rules! observe {
            ($t:ty, $cb: expr) => {{
                // Using an Arc here is mandatory or else the subscriber will never
                // trigger
                let observer =
                    Arc::new(self.inner.observe_events::<RumaGlobalAccountDataEvent<$t>, ()>());

                Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
                    let mut subscriber = observer.subscribe();
                    loop {
                        if let Some(next) = subscriber.next().await {
                            $cb(next.0);
                        }
                    }
                })))
            }};

            ($t:ty) => {{
                observe!($t, |event: RumaGlobalAccountDataEvent<$t>| {
                    listener.on_change(event.into());
                })
            }};
        }

        match event_type {
            AccountDataEventType::Direct => {
                observe!(DirectEventContent)
            }
            AccountDataEventType::IdentityServer => {
                observe!(IdentityServerEventContent)
            }
            AccountDataEventType::IgnoredUserList => {
                observe!(IgnoredUserListEventContent)
            }
            AccountDataEventType::PushRules => {
                observe!(PushRulesEventContent, |event: RumaGlobalAccountDataEvent<
                    PushRulesEventContent,
                >| {
                    if let Ok(event) = event.try_into() {
                        listener.on_change(event);
                    }
                })
            }
            AccountDataEventType::SecretStorageDefaultKey => {
                observe!(SecretStorageDefaultKeyEventContent)
            }
            AccountDataEventType::SecretStorageKey { key_id } => {
                observe!(SecretStorageKeyEventContent, |event: RumaGlobalAccountDataEvent<
                    SecretStorageKeyEventContent,
                >| {
                    if event.content.key_id != key_id {
                        return;
                    }
                    if let Ok(event) = event.try_into() {
                        listener.on_change(event);
                    }
                })
            }
        }
    }

    /// Subscribe to updates of room account data events.
    ///
    /// Be careful that only the most recent value can be observed. Subscribers
    /// are notified when a new value is sent, but there is no guarantee that
    /// they will see all values.
    pub fn observe_room_account_data_event(
        &self,
        room_id: String,
        event_type: RoomAccountDataEventType,
        listener: Box<dyn RoomAccountDataListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        macro_rules! observe {
            ($t:ty, $cb: expr) => {{
                // Using an Arc here is mandatory or else the subscriber will never
                // trigger
                let observer =
                    Arc::new(self.inner.observe_room_events::<RumaRoomAccountDataEvent<$t>, ()>(
                        &RoomId::parse(&room_id)?,
                    ));

                Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
                    let mut subscriber = observer.subscribe();
                    loop {
                        if let Some(next) = subscriber.next().await {
                            $cb(next.0);
                        }
                    }
                }))))
            }};

            ($t:ty) => {{
                observe!($t, |event: RumaRoomAccountDataEvent<$t>| {
                    listener.on_change(event.into(), room_id.clone());
                })
            }};
        }

        match event_type {
            RoomAccountDataEventType::FullyRead => {
                observe!(FullyReadEventContent)
            }
            RoomAccountDataEventType::MarkedUnread => {
                observe!(MarkedUnreadEventContent)
            }
            RoomAccountDataEventType::Tag => {
                observe!(TagEventContent, |event: RumaRoomAccountDataEvent<TagEventContent>| {
                    if let Ok(event) = event.try_into() {
                        listener.on_change(event, room_id.clone());
                    }
                })
            }
            RoomAccountDataEventType::UnstableMarkedUnread => {
                observe!(UnstableMarkedUnreadEventContent)
            }
            _ => {
                // TODO: Support the remaining types
                Err(ClientError::Generic {
                    msg: "Unsupported room account data type".to_owned(),
                    details: None,
                })
            }
        }
    }

    /// Register a handler for notifications generated from sync responses.
    ///
    /// The handler will be called during sync for each event that triggers a
    /// notification based on the user's push rules.
    ///
    /// The handler receives:
    ///
    /// - The notification with push actions and event data
    /// - The room ID where the notification occurred
    ///
    /// This is useful for implementing custom notification logic, such as
    /// displaying local notifications or updating notification badges.
    pub async fn register_notification_handler(&self, listener: Box<dyn SyncNotificationListener>) {
        let listener = Arc::new(listener);
        self.inner
            .register_notification_handler(move |notification, room, _client| {
                notification_handler(notification, room, listener.clone())
            })
            .await;
    }

    /// Set, or unset with `None`, the listener called with the notifications
    /// of each sync response, as they are received.
    ///
    /// The listener is called once per sync response, with a
    /// [`NotificationItem`] for each:
    ///
    /// - timeline event whose push actions, according to the user's push rules,
    ///   include `notify`,
    /// - invite of the current user to a room, unless the user's push rules say
    ///   not to notify about it,
    /// - edit sent by another user in a joined room, even if the user's push
    ///   rules say not to notify about it, which they usually do. These have
    ///   `NotificationEvent::Timeline::replaces_event` set, and the client
    ///   decides how to handle them.
    ///
    /// The notifications of a room are in the order their events were sent
    /// in. The listener isn't called for sync responses without any such
    /// notification.
    ///
    /// Events that were already received before aren't reported again, even if
    /// the homeserver sends them again, e.g. when sliding sync starts a new
    /// session.
    ///
    /// Setting a listener replaces the previous one, if any.
    pub fn set_notification_event_listener(
        &self,
        listener: Option<Box<dyn NotificationEventListener>>,
    ) {
        *self.notification_event_listener.write().unwrap() = listener.map(Into::into);
    }

    /// Empty the server version and unstable features cache.
    ///
    /// Since the SDK caches the supported versions, it's possible to have a
    /// stale entry in the cache. This functions makes it possible to force
    /// reset it.
    pub async fn reset_supported_versions(&self) -> Result<(), ClientError> {
        Ok(self.inner.reset_supported_versions().await?)
    }

    /// Change whether this client is allowed to look up the homeserver's
    /// `/.well-known/matrix/client` file.
    ///
    /// Some deployments must not emit any request to the well-known URI of
    /// their domain. When disabled, [`Client::tile_server`] returns `None`,
    /// [`matrix_sdk::Client::well_known_rtc_transports`] returns an empty list,
    /// and [`matrix_sdk::Client::discover_rtc_transports`] doesn't fall
    /// back to the well-known `m.rtc_foci`, relying only on the MSC4143
    /// discovery endpoint.
    pub fn disable_well_known_lookup(&self, disable: bool) {
        self.inner.disable_well_known_lookup(disable);
    }

    /// Empty the well-known cache.
    ///
    /// Since the SDK caches the well-known, it's possible to have a stale entry
    /// in the cache. This functions makes it possible to force reset it.
    pub async fn reset_well_known(&self) -> Result<(), ClientError> {
        Ok(self.inner.reset_well_known().await?)
    }

    /// Retrieves a media file from the media source
    ///
    /// Not available on Wasm platforms, due to lack of accessible file system.
    pub async fn get_media_file(
        &self,
        media_source: Arc<MediaSource>,
        filename: Option<String>,
        mime_type: String,
        use_cache: bool,
        temp_dir: Option<String>,
        progress_watcher: Option<Box<dyn ProgressWatcher>>,
    ) -> Result<Arc<MediaFileHandle>, ClientError> {
        #[cfg(not(target_family = "wasm"))]
        {
            let source = (*media_source).clone();
            let mime_type: mime::Mime = mime_type.parse()?;

            let media = self.inner.media();
            let params =
                MediaRequestParameters { source: source.media_source, format: MediaFormat::File };
            let mut request =
                media.get_media_file(&params, filename, &mime_type, use_cache, temp_dir);

            if let Some(progress_watcher) = progress_watcher {
                let subscriber = request.subscribe_to_recv_progress();
                progress_watcher.spawn_progress_forwarding_task(subscriber);
            }

            let handle = request.await?;

            Ok(Arc::new(MediaFileHandle::new(handle)))
        }

        /// MediaFileHandle uses SdkMediaFileHandle which requires an
        /// intermediate TempFile which is not available on wasm platforms due
        /// to lack of an accessible file system.
        #[cfg(target_family = "wasm")]
        Err(ClientError::Generic {
            msg: "get_media_file is not supported on wasm platforms".to_owned(),
            details: None,
        })
    }

    pub async fn set_display_name(&self, name: String) -> Result<(), ClientError> {
        #[cfg(not(target_family = "wasm"))]
        {
            self.inner
                .account()
                .set_display_name(Some(name.as_str()))
                .await
                .context("Unable to set display name")?;
        }

        #[cfg(target_family = "wasm")]
        {
            self.inner.account().set_display_name(Some(name.as_str())).await.map_err(|e| {
                ClientError::Generic {
                    msg: "Unable to set display name".to_owned(),
                    details: Some(e.to_string()),
                }
            })?;
        }

        Ok(())
    }

    /// The sliding sync version.
    pub fn sliding_sync_version(&self) -> SlidingSyncVersion {
        self.inner.sliding_sync_version().into()
    }

    /// Find all sliding sync versions that are available.
    ///
    /// Be careful: This method may hit the store and will send new requests for
    /// each call. It can be costly to call it repeatedly.
    ///
    /// If `.well-known` or `/versions` is unreachable, it will simply move
    /// potential sliding sync versions aside. No error will be reported.
    pub async fn available_sliding_sync_versions(&self) -> Vec<SlidingSyncVersion> {
        self.inner.available_sliding_sync_versions().await.into_iter().map(Into::into).collect()
    }

    /// Set the presence state for the current user.
    ///
    /// This updates the presence state used by future generated sync requests,
    /// regardless of `immediate`. The initial default is `Unavailable`. If
    /// `immediate` is `true`, it also sends an immediate presence update to the
    /// homeserver.
    pub async fn set_presence(
        &self,
        presence: PresenceState,
        immediate: bool,
    ) -> Result<(), ClientError> {
        Ok(self.inner.set_presence(presence.into(), None, immediate).await?)
    }

    /// Fetch the presence of a user from the homeserver.
    pub async fn fetch_presence(&self, user_id: String) -> Result<PresenceInfo, ClientError> {
        let user_id = <&UserId>::try_from(user_id.as_str())?;
        Ok(self.inner.fetch_presence(user_id).await?.into())
    }

    /// Sets the [ClientDelegate] which will inform about authentication errors.
    /// Returns an error if the delegate was already set.
    pub fn set_delegate(
        self: Arc<Self>,
        delegate: Option<Box<dyn ClientDelegate>>,
    ) -> Result<Option<Arc<TaskHandle>>, ClientError> {
        if self.delegate_data.get().is_some() {
            return Err(ClientError::Generic {
                msg: "Delegate already initialized".to_owned(),
                details: None,
            });
        }

        let handle = delegate.map(|delegate| {
            let mut session_change_receiver = self.inner.subscribe_to_session_changes();
            let client_clone = self.clone();
            let session_change_task = get_runtime_handle().spawn(async move {
                loop {
                    match session_change_receiver.recv().await {
                        Ok(session_change) => client_clone.process_session_change(session_change),
                        Err(receive_error) => {
                            if let RecvError::Closed = receive_error {
                                break;
                            }
                        }
                    }
                }
            });

            let delegate: Arc<dyn ClientDelegate> = delegate.into();

            let client = self.inner.clone();
            let delegate_clone = delegate.clone();
            let task = Arc::new(AbortOnDrop::new(get_runtime_handle().spawn(async move {
                let mut receiver = client.task_monitor().subscribe();
                while let Ok(error) = receiver.recv().await {
                    delegate_clone.on_background_task_error_report(error.task.name, error.reason);
                }
            })));

            let delegate_data =
                ClientDelegateData { delegate, _background_error_listener_task: task };

            self.delegate_data.get_or_init(|| delegate_data);

            Arc::new(TaskHandle::new(session_change_task))
        });

        Ok(handle)
    }

    /// Sets the [`UnableToDecryptDelegate`] which will inform about UTDs.
    /// Returns an error if the delegate was already set.
    pub async fn set_utd_delegate(
        self: Arc<Self>,
        utd_delegate: Box<dyn UnableToDecryptDelegate>,
    ) -> Result<(), ClientError> {
        if self.utd_hook_manager.get().is_some() {
            return Err(ClientError::Generic {
                msg: "UTD delegate already initialized".to_owned(),
                details: None,
            });
        }

        // UTDs detected before this duration may be reclassified as "late
        // decryption" events (or discarded, if they get decrypted fast enough).
        const UTD_HOOK_GRACE_PERIOD: Duration = Duration::from_secs(60);

        let mut utd_hook_manager = UtdHookManager::new(
            Arc::new(UtdHook { delegate: utd_delegate.into() }),
            (*self.inner).clone(),
        )
        .with_max_delay(UTD_HOOK_GRACE_PERIOD);

        if let Err(e) = utd_hook_manager.reload_from_store().await {
            error!("Unable to reload UTD hook data from data store: {e}");
            // Carry on with the setup anyway; we shouldn't fail setup just
            // because the UTD hook failed to load its data.
        }

        self.utd_hook_manager.get_or_init(|| Arc::new(utd_hook_manager));

        Ok(())
    }

    pub fn session(&self) -> Result<Session, ClientError> {
        Self::session_inner((*self.inner).clone())
    }

    pub async fn account_url(
        &self,
        action: Option<AccountManagementAction>,
    ) -> Result<Option<String>, ClientError> {
        if !matches!(self.inner.auth_api(), Some(AuthApi::OAuth(..))) {
            return Ok(None);
        }

        let server_metadata = match self.inner.oauth().cached_server_metadata().await {
            Ok(server_metadata) => server_metadata,
            Err(e) => {
                error!("Failed retrieving cached server metadata: {e}");
                return Err(SdkOAuthError::from(e).into());
            }
        };

        Ok(if let Some(action) = &action {
            server_metadata.account_management_url_with_action(action.into())
        } else {
            server_metadata.account_management_uri
        }
        .map(Into::into))
    }

    pub fn user_id(&self) -> Result<String, ClientError> {
        let user_id = self.inner.user_id().context("No User ID found")?;
        Ok(user_id.to_string())
    }

    /// The server name part of the current user ID
    pub fn user_id_server_name(&self) -> Result<String, ClientError> {
        let user_id = self.inner.user_id().context("No User ID found")?;
        Ok(user_id.server_name().to_string())
    }

    pub async fn display_name(&self) -> Result<String, ClientError> {
        let display_name =
            self.inner.account().get_display_name().await?.context("No User ID found")?;
        Ok(display_name)
    }

    pub async fn request_openid_token(&self) -> Result<OpenIdToken, ClientError> {
        Ok(self.inner.account().request_openid_token().await?.into())
    }

    pub async fn upload_avatar(&self, mime_type: String, data: Vec<u8>) -> Result<(), ClientError> {
        let mime: Mime = mime_type.parse()?;
        self.inner.account().upload_avatar(&mime, data).await?;
        Ok(())
    }

    /// Updates the user's avatar using the provided MXC url.
    pub async fn set_avatar_url(&self, url: String) -> Result<(), ClientError> {
        // MxcUri can't just be instantiated, serde deserialization seems to be
        // the only way
        let mxc = serde_json::from_str::<OwnedMxcUri>(&url)?;
        // Validate the newly generated MxcUri
        mxc.validate().map_err(ClientError::from_err)?;

        self.inner.account().set_avatar_url(Some(&mxc)).await?;
        Ok(())
    }

    pub async fn remove_avatar(&self) -> Result<(), ClientError> {
        self.inner.account().set_avatar_url(None).await?;
        Ok(())
    }

    /// Sends a request to retrieve the avatar URL. Will fill the cache used by
    /// [`Self::cached_avatar_url`] on success.
    pub async fn avatar_url(&self) -> Result<Option<String>, ClientError> {
        let avatar_url = self.inner.account().get_avatar_url().await?;

        Ok(avatar_url.map(|u| u.to_string()))
    }

    /// Retrieves an avatar cached from a previous call to [`Self::avatar_url`].
    pub async fn cached_avatar_url(&self) -> Result<Option<String>, ClientError> {
        Ok(self.inner.account().get_cached_avatar_url().await?.map(Into::into))
    }

    /// Subscribe to the current user's profile.
    ///
    /// Emits the current value immediately, if present, then again whenever the
    /// user's profile changes during sync.
    ///
    /// **Note:** Without the Profiles sliding sync extension enabled only an
    /// empty profile will be emitted and no updates will be published.
    pub fn subscribe_to_own_profile(
        &self,
        listener: Box<dyn ProfileListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let user_id = self.inner.user_id().context("No user ID found")?.to_owned();
        let stream = self.inner.subscribe_to_own_profile()?;

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let mut stream = pin!(stream);

            while let Some(profile) = stream.next().await {
                match UserProfile::from_profile(&user_id, &profile) {
                    Ok(profile) => listener.on_update(profile),
                    Err(error) => error!("Failed to convert global profile update: {error}"),
                }
            }
        }))))
    }

    pub fn device_id(&self) -> Result<String, ClientError> {
        let device_id = self.inner.device_id().context("No Device ID found")?;
        Ok(device_id.to_string())
    }

    pub async fn create_room(&self, request: CreateRoomParameters) -> Result<String, ClientError> {
        let response = self.inner.create_room(request.try_into()?).await?;
        Ok(String::from(response.room_id()))
    }

    /// Get the content of the event of the given type out of the account data
    /// store.
    ///
    /// It will be returned as a JSON string.
    pub async fn account_data(&self, event_type: String) -> Result<Option<String>, ClientError> {
        let event = self.inner.account().account_data_raw(event_type.into()).await?;
        Ok(event.map(|e| e.json().get().to_owned()))
    }

    /// Set the given account data content for the given event type.
    ///
    /// It should be supplied as a JSON string.
    pub async fn set_account_data(
        &self,
        event_type: String,
        content: String,
    ) -> Result<(), ClientError> {
        let raw_content = Raw::from_json_string(content)?;
        self.inner.account().set_account_data_raw(event_type.into(), raw_content).await?;
        Ok(())
    }

    pub async fn upload_media(
        &self,
        mime_type: String,
        data: Vec<u8>,
        progress_watcher: Option<Box<dyn ProgressWatcher>>,
    ) -> Result<String, ClientError> {
        let mime_type: mime::Mime = mime_type.parse().context("Parsing mime type")?;
        let mut request = self.inner.media().upload(&mime_type, data, None);

        if let Some(progress_watcher) = progress_watcher {
            let subscriber = request.subscribe_to_send_progress();
            progress_watcher.spawn_progress_forwarding_task(subscriber);
        }

        let response = request.await?;

        Ok(String::from(response.content_uri))
    }

    pub async fn get_media_content(
        &self,
        media_source: Arc<MediaSource>,
        progress_watcher: Option<Box<dyn ProgressWatcher>>,
    ) -> Result<Vec<u8>, ClientError> {
        let source = (*media_source).clone().media_source;

        debug!(?source, "requesting media file");
        let params = MediaRequestParameters { source, format: MediaFormat::File };
        let media = self.inner.media();
        let mut request = media.get_media_content(&params, true);

        if let Some(progress_watcher) = progress_watcher {
            let subscriber = request.subscribe_to_recv_progress();
            progress_watcher.spawn_progress_forwarding_task(subscriber);
        }

        Ok(request.await?)
    }

    #[uniffi::method(default(animated = false))]
    pub async fn get_media_thumbnail(
        &self,
        media_source: Arc<MediaSource>,
        width: u64,
        height: u64,
        animated: bool,
    ) -> Result<Vec<u8>, ClientError> {
        let source = (*media_source).clone().media_source;

        debug!(?source, width, height, animated, "requesting media thumbnail");

        let mut settings = MediaThumbnailSettings::new(u64_to_uint(width), u64_to_uint(height));
        settings.animated = animated;

        Ok(self
            .inner
            .media()
            .get_media_content(
                &MediaRequestParameters { source, format: MediaFormat::Thumbnail(settings) },
                true,
            )
            .await?)
    }

    /// Get a media file's content from the cache only, without fetching it from
    /// the network.
    ///
    /// Returns `None` if it isn't cached.
    pub async fn get_cached_media_content(
        &self,
        media_source: Arc<MediaSource>,
    ) -> Result<Option<Vec<u8>>, ClientError> {
        let source = (*media_source).clone().media_source;

        Ok(self
            .inner
            .media()
            .get_cached_media_content(&MediaRequestParameters { source, format: MediaFormat::File })
            .await?)
    }

    /// Get a media thumbnail from the cache only, without fetching it from the
    /// network.
    ///
    /// Returns `None` if it isn't cached.
    #[uniffi::method(default(animated = false))]
    pub async fn get_cached_media_thumbnail(
        &self,
        media_source: Arc<MediaSource>,
        width: u64,
        height: u64,
        animated: bool,
    ) -> Result<Option<Vec<u8>>, ClientError> {
        let source = (*media_source).clone().media_source;

        let mut settings = MediaThumbnailSettings::new(u64_to_uint(width), u64_to_uint(height));
        settings.animated = animated;

        Ok(self
            .inner
            .media()
            .get_cached_media_content(&MediaRequestParameters {
                source,
                format: MediaFormat::Thumbnail(settings),
            })
            .await?)
    }

    /// Get the homeserver-generated preview for a URL, as OpenGraph JSON.
    ///
    /// # Arguments
    ///
    /// - `url` - The URL to generate a preview for.
    /// - `ts` - The preferred point in time to return a preview for, as a Unix
    ///   timestamp in milliseconds. Deprecated since Matrix 1.11; pass `None`.
    pub async fn get_url_preview(
        &self,
        url: String,
        ts: Option<u64>,
    ) -> Result<Option<String>, ClientError> {
        // Saturating rather than unwrapping: this comes from a foreign-language
        // caller and must not panic across the FFI boundary.
        let ts = ts.map(|ts| MilliSecondsSinceUnixEpoch(UInt::new_saturating(ts)));

        debug!("requesting URL preview");
        Ok(self
            .inner
            .media()
            .get_media_preview(&url, ts)
            .await?
            .map(|preview| preview.get().to_owned()))
    }

    pub async fn get_session_verification_controller(
        &self,
    ) -> Result<Arc<SessionVerificationController>, ClientError> {
        if let Some(session_verification_controller) =
            &*self.session_verification_controller.read().await
        {
            return Ok(Arc::new(session_verification_controller.clone()));
        }
        let user_id = self.inner.user_id().context("Failed retrieving current user_id")?;
        let user_identity = self
            .inner
            .encryption()
            .get_user_identity(user_id)
            .await?
            .context("Failed retrieving user identity")?;

        let session_verification_controller = SessionVerificationController::new(
            self.inner.encryption(),
            user_identity,
            self.inner.account(),
        );

        *self.session_verification_controller.write().await =
            Some(session_verification_controller.clone());

        Ok(Arc::new(session_verification_controller))
    }

    /// Log the current user out.
    pub async fn logout(&self) -> Result<(), ClientError> {
        Ok(self.inner.logout().await?)
    }

    /// Registers a pusher with given parameters
    #[allow(clippy::too_many_arguments)]
    pub async fn set_pusher(
        &self,
        identifiers: PusherIdentifiers,
        kind: PusherKind,
        app_display_name: String,
        device_display_name: String,
        profile_tag: Option<String>,
        lang: String,
        append: bool,
    ) -> Result<(), ClientError> {
        let ids = identifiers.into();

        let pusher_init = PusherInit {
            ids,
            kind: kind.try_into()?,
            app_display_name,
            device_display_name,
            profile_tag,
            lang,
        };
        self.inner.pusher().set(pusher_init.into(), append).await?;
        Ok(())
    }

    /// Deletes a pusher of given pusher ids
    pub async fn delete_pusher(&self, identifiers: PusherIdentifiers) -> Result<(), ClientError> {
        self.inner.pusher().delete(identifiers.into()).await?;
        Ok(())
    }

    /// The homeserver this client is configured to use.
    pub fn homeserver(&self) -> String {
        self.inner.homeserver().to_string()
    }

    /// The URL of the server.
    ///
    /// Not to be confused with the `Self::homeserver`. `server` is usually the
    /// server part in a user ID, e.g. with `@mnt_io:matrix.org`, here
    /// `matrix.org` is the server, whilst `matrix-client.matrix.org` is the
    /// homeserver (at the time of writing — 2024-08-28).
    ///
    /// This value is optional depending on how the `Client` has been built. If
    /// it's been built from a homeserver URL directly, we don't know the
    /// server. However, if the `Client` has been built from a server URL or
    /// name, then the homeserver has been discovered, and we know both.
    pub fn server(&self) -> Option<String> {
        self.inner.server().map(|s| s.to_string())
    }

    pub fn rooms(&self) -> Vec<Arc<Room>> {
        self.inner
            .rooms()
            .into_iter()
            .map(|room| Arc::new(Room::new(room, self.utd_hook_manager.get().cloned())))
            .collect()
    }

    /// The total number of client-side computed unread notifications across all
    /// joined rooms.
    pub fn total_unread_notifications(&self) -> u64 {
        self.inner.total_unread_notifications()
    }

    /// Mark all joined rooms as read by sending public, private and fully-read
    /// receipts on each room's latest event.
    ///
    /// This is a best-effort operation — per-room errors are logged and
    /// skipped. Receipts are sent unthreaded, which per the Matrix spec covers
    /// all events in a room including those inside threads.
    ///
    /// This is useful to mitigate backend led wrong iOS app badges and work
    /// around <https://github.com/element-hq/element-x-ios/issues/3151>
    pub async fn mark_all_rooms_as_read(&self) -> Result<(), ClientError> {
        use matrix_sdk::room::Receipts;
        use matrix_sdk_base::RoomStateFilter;
        use matrix_sdk_ui::timeline::{TimelineBuilder, TimelineFocus};

        for sdk_room in self.inner.rooms_filtered(RoomStateFilter::JOINED) {
            let timeline = match TimelineBuilder::new(&sdk_room)
                .with_focus(TimelineFocus::Live { hide_threaded_events: false })
                .build()
                .await
            {
                Ok(tl) => tl,
                Err(err) => {
                    warn!(
                        "mark_all_rooms_as_read: failed to build timeline for {}: {err}",
                        sdk_room.room_id()
                    );
                    continue;
                }
            };

            if let Some(event_id) = timeline.latest_event_id().await {
                let receipts = Receipts::new()
                    .fully_read_marker(event_id.clone())
                    .private_read_receipt(event_id);
                if let Err(err) = sdk_room.send_multiple_receipts(receipts).await {
                    warn!(
                        "mark_all_rooms_as_read: failed to send receipts for {}: {err}",
                        sdk_room.room_id()
                    );
                }
            } else {
                // Room has no events; just clear any stale explicit unread
                // flag.
                if let Err(err) = sdk_room.set_unread_flag(false).await {
                    warn!(
                        "mark_all_rooms_as_read: failed to clear unread flag for {}: {err}",
                        sdk_room.room_id()
                    );
                }
            }
        }

        Ok(())
    }

    /// Get a room by its ID.
    ///
    /// # Arguments
    ///
    /// - `room_id` - The ID of the room to get.
    ///
    /// # Returns
    ///
    /// A `Result` containing an optional room, or a `ClientError`. This method
    /// will not initialize the room's timeline or populate it with events.
    pub fn get_room(&self, room_id: String) -> Result<Option<Arc<Room>>, ClientError> {
        let room_id = RoomId::parse(room_id)?;
        let sdk_room = self.inner.get_room(&room_id);

        let room =
            sdk_room.map(|room| Arc::new(Room::new(room, self.utd_hook_manager.get().cloned())));
        Ok(room)
    }

    /// Get the first existing DM room with the given user, if any.
    pub fn get_dm_room(&self, user_id: String) -> Result<Option<Arc<Room>>, ClientError> {
        let user_id = UserId::parse(user_id)?;
        let sdk_room = self.inner.get_dm_room(&user_id);
        let dm =
            sdk_room.map(|room| Arc::new(Room::new(room, self.utd_hook_manager.get().cloned())));
        Ok(dm)
    }

    /// Get an iterator with the existing DM rooms for the given user.
    pub fn get_dm_rooms(&self, user_id: String) -> Result<Vec<Arc<Room>>, ClientError> {
        let user_id = UserId::parse(user_id)?;
        let sdk_rooms = self.inner.get_dm_rooms(&user_id);
        let dms = sdk_rooms
            .map(|room| Arc::new(Room::new(room, self.utd_hook_manager.get().cloned())))
            .collect();
        Ok(dms)
    }

    pub async fn search_users(
        &self,
        search_term: String,
        limit: u64,
    ) -> Result<SearchUsersResults, ClientError> {
        let response = self.inner.search_users(&search_term, limit).await?;
        Ok(SearchUsersResults::from(response))
    }

    pub async fn get_profile(&self, user_id: String) -> Result<UserProfile, ClientError> {
        let user_id = <&UserId>::try_from(user_id.as_str())?;
        UserProfile::fetch(&self.inner.account(), user_id).await
    }

    /// Creates a client specialised in fetching the content of push
    /// notifications, using the default `NotificationClientTimeouts`.
    ///
    /// See `Client::notification_client_with_timeouts` to override them.
    pub async fn notification_client(
        self: Arc<Self>,
        process_setup: NotificationProcessSetup,
    ) -> Result<Arc<NotificationClient>, ClientError> {
        Ok(Arc::new(NotificationClient {
            inner: MatrixNotificationClient::new((*self.inner).clone(), process_setup.into())
                .await?,
            client: self.clone(),
        }))
    }

    /// Creates a client specialised in fetching the content of push
    /// notifications, with custom `NotificationClientTimeouts`.
    ///
    /// The timeouts are fixed for the lifetime of the returned client.
    pub async fn notification_client_with_timeouts(
        self: Arc<Self>,
        process_setup: NotificationProcessSetup,
        timeouts: NotificationClientTimeouts,
    ) -> Result<Arc<NotificationClient>, ClientError> {
        let inner = MatrixNotificationClient::new((*self.inner).clone(), process_setup.into())
            .await?
            .with_timeouts(timeouts.into());

        Ok(Arc::new(NotificationClient { inner, client: self.clone() }))
    }

    pub fn sync_service(&self) -> Arc<SyncServiceBuilder> {
        SyncServiceBuilder::new((*self.inner).clone(), self.utd_hook_manager.get().cloned())
    }

    /// Start a sync v2 loop.
    ///
    /// This is an alternative to [`Client::sync_service`] (which uses Sliding
    /// Sync / MSC4186). It works with any homeserver, including older Synapse
    /// versions that do not support Sliding Sync.
    ///
    /// Returns a `TaskHandle` that can be used to cancel the sync loop. The
    /// listener is called after each successful sync response.
    pub fn sync_v2(
        &self,
        settings: SyncSettingsV2,
        listener: Box<dyn SyncListenerV2>,
    ) -> Arc<TaskHandle> {
        let client = (*self.inner).clone();
        let sdk_settings: matrix_sdk::config::SyncSettings = settings.into();
        let listener: Arc<dyn SyncListenerV2> = Arc::from(listener);

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let result = client
                .sync_with_result_callback(sdk_settings, |result| {
                    let listener = listener.clone();
                    async move {
                        let response = result?;
                        let ffi_response: SyncResponseV2 = response.into();
                        listener.on_update(ffi_response);
                        Ok(matrix_sdk::LoopCtrl::Continue)
                    }
                })
                .await;

            if let Err(e) = result {
                tracing::error!("Sync loop ended with error: {e}");
            }
        })))
    }

    /// Perform a single sync v2 call.
    ///
    /// This is useful for performing an initial sync or a one-shot sync without
    /// entering a continuous loop.
    pub async fn sync_once_v2(
        &self,
        settings: SyncSettingsV2,
    ) -> Result<SyncResponseV2, ClientError> {
        let sdk_settings: matrix_sdk::config::SyncSettings = settings.into();
        let response = self.inner.sync_once(sdk_settings).await?;
        Ok(response.into())
    }

    pub async fn space_service(&self) -> Arc<SpaceService> {
        let inner = UISpaceService::new((*self.inner).clone()).await;
        Arc::new(SpaceService::new(inner))
    }

    pub async fn get_notification_settings(&self) -> Arc<NotificationSettings> {
        let inner = self.inner.notification_settings().await;

        Arc::new(NotificationSettings::new((*self.inner).clone(), inner))
    }

    pub fn encryption(self: Arc<Self>) -> Arc<Encryption> {
        Arc::new(Encryption { inner: self.inner.encryption(), _client: self.clone() })
    }

    /// Whether the user has joined at least one encrypted room, spaces
    /// excluded.
    ///
    /// The local cache is consulted first, falling back to asking the
    /// homeserver directly if no encrypted room is known. If the server
    /// does not answer in `timeout_ms` milliseconds, this returns an error.
    ///
    /// Clients should treat errors as "maybe encrypted", not as "not
    /// encrypted".
    pub async fn has_encrypted_rooms(&self, timeout: Duration) -> Result<bool, ClientError> {
        Ok(self.inner.has_encrypted_rooms(timeout).await?)
    }

    // Ignored users

    pub async fn ignored_users(&self) -> Result<Vec<String>, ClientError> {
        if let Some(raw_content) =
            self.inner.account().fetch_account_data_static::<IgnoredUserListEventContent>().await?
        {
            let content = raw_content.deserialize()?;
            let user_ids: Vec<String> =
                content.ignored_users.keys().map(|id| id.to_string()).collect();

            return Ok(user_ids);
        }

        Ok(vec![])
    }

    pub async fn ignore_user(&self, user_id: String) -> Result<(), ClientError> {
        let user_id = UserId::parse(user_id)?;
        self.inner.account().ignore_user(&user_id).await?;
        Ok(())
    }

    pub async fn unignore_user(&self, user_id: String) -> Result<(), ClientError> {
        let user_id = UserId::parse(user_id)?;
        self.inner.account().unignore_user(&user_id).await?;
        Ok(())
    }

    pub async fn report_user(&self, user_id: String, reason: String) -> Result<(), ClientError> {
        let user_id = UserId::parse(user_id)?;
        self.inner.report_user(&user_id, reason).await?;
        Ok(())
    }

    /// Gets the rooms the current user shares with `user_id`.
    ///
    /// Pass the `next_batch` of a previous result as `from` to get the next
    /// batch, or `None` for the first one.
    pub async fn get_mutual_rooms(
        &self,
        user_id: String,
        from: Option<String>,
    ) -> Result<MutualRooms, ClientError> {
        let user_id = UserId::parse(user_id)?;
        let response = self.inner.get_mutual_rooms(&user_id, from.as_deref()).await?;
        Ok(response.into())
    }

    pub fn subscribe_to_ignored_users(
        &self,
        listener: Box<dyn IgnoredUsersListener>,
    ) -> Arc<TaskHandle> {
        let mut subscriber = self.inner.subscribe_to_ignore_user_list_changes();

        let user_ids = subscriber.next_now().into_iter().map(Into::into).collect();
        listener.call(user_ids);

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            while let Some(user_ids) = subscriber.next().await {
                let user_ids = user_ids.into_iter().map(Into::into).collect();
                listener.call(user_ids);
            }
        })))
    }

    pub fn room_directory_search(&self) -> Arc<RoomDirectorySearch> {
        Arc::new(RoomDirectorySearch::new(
            matrix_sdk::room_directory_search::RoomDirectorySearch::new((*self.inner).clone()),
        ))
    }

    /// Join a room by its ID.
    ///
    /// Use this method when the homeserver already knows of the given room ID.
    /// Otherwise use `join_room_by_id_or_alias` so you can pass a list of
    /// server names for the homeserver to find the room.
    pub async fn join_room_by_id(&self, room_id: String) -> Result<Arc<Room>, ClientError> {
        let room_id = RoomId::parse(room_id)?;
        let room = self.inner.join_room_by_id(room_id.as_ref()).await?;
        Ok(Arc::new(Room::new(room, self.utd_hook_manager.get().cloned())))
    }

    /// Join a room by its ID or alias.
    ///
    /// When supplying the room's ID, you can also supply a list of server names
    /// for the homeserver to find the room. Typically these server names come
    /// from a permalink's `via` parameters, or from resolving a room's alias
    /// into an ID.
    pub async fn join_room_by_id_or_alias(
        &self,
        room_id_or_alias: String,
        server_names: Vec<String>,
    ) -> Result<Arc<Room>, ClientError> {
        let room_id = RoomOrAliasId::parse(&room_id_or_alias)?;
        let server_names = server_names
            .iter()
            .map(|name| OwnedServerName::try_from(name.as_str()))
            .collect::<Result<Vec<_>, _>>()?;
        let room =
            self.inner.join_room_by_id_or_alias(room_id.as_ref(), server_names.as_ref()).await?;
        Ok(Arc::new(Room::new(room, self.utd_hook_manager.get().cloned())))
    }

    /// Knock on a room to join it using its ID or alias.
    pub async fn knock(
        &self,
        room_id_or_alias: String,
        reason: Option<String>,
        server_names: Vec<String>,
    ) -> Result<Arc<Room>, ClientError> {
        let room_id = RoomOrAliasId::parse(&room_id_or_alias)?;
        let server_names =
            server_names.iter().map(ServerName::parse).collect::<Result<Vec<_>, _>>()?;
        let room = self.inner.knock(room_id, reason, server_names).await?;
        Ok(Arc::new(Room::new(room, self.utd_hook_manager.get().cloned())))
    }

    pub async fn get_recently_visited_rooms(&self) -> Result<Vec<String>, ClientError> {
        Ok(self
            .inner
            .account()
            .get_recently_visited_rooms()
            .await?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub async fn track_recently_visited_room(&self, room: String) -> Result<(), ClientError> {
        let room_id = RoomId::parse(room)?;
        self.inner.account().track_recently_visited_room(room_id).await?;
        Ok(())
    }

    /// Resolves the given room alias to a room ID (and a list of servers), if
    /// possible.
    pub async fn resolve_room_alias(
        &self,
        room_alias: String,
    ) -> Result<Option<ResolvedRoomAlias>, ClientError> {
        let room_alias = RoomAliasId::parse(&room_alias)?;
        match self.inner.resolve_room_alias(&room_alias).await {
            Ok(response) => Ok(Some(response.into())),
            Err(error) => match error.client_api_error_kind() {
                // The room alias wasn't found, so we return None.
                Some(ErrorKind::NotFound) => Ok(None),
                // In any other case we just return the error, mapped.
                _ => Err(error.into()),
            },
        }
    }

    /// Checks if a room alias exists in the current homeserver.
    pub async fn room_alias_exists(&self, room_alias: String) -> Result<bool, ClientError> {
        self.resolve_room_alias(room_alias).await.map(|ret| ret.is_some())
    }

    /// Given a room id, get the preview of a room, to interact with it.
    ///
    /// The list of `via_servers` must be a list of servers that know about the
    /// room and can resolve it, and that may appear as a `via` parameter in
    /// e.g. a permalink URL. This list can be empty.
    pub async fn get_room_preview_from_room_id(
        &self,
        room_id: String,
        via_servers: Vec<String>,
    ) -> Result<Arc<RoomPreview>, ClientError> {
        let room_id = RoomId::parse(&room_id).context("room_id is not a valid room id")?;

        let via_servers = via_servers
            .into_iter()
            .map(ServerName::parse)
            .collect::<Result<Vec<_>, _>>()
            .context("at least one `via` server name is invalid")?;

        // The `into()` call below doesn't work if I do `(&room_id).into()`, so
        // I let rustc win that one fight.
        let room_id: &RoomId = &room_id;

        let room_preview = self.inner.get_room_preview(room_id.into(), via_servers).await?;

        Ok(Arc::new(RoomPreview::new(self.inner.clone(), room_preview)))
    }

    /// Given a room alias, get the preview of a room, to interact with it.
    pub async fn get_room_preview_from_room_alias(
        &self,
        room_alias: String,
    ) -> Result<Arc<RoomPreview>, ClientError> {
        let room_alias =
            RoomAliasId::parse(&room_alias).context("room_alias is not a valid room alias")?;

        // The `into()` call below doesn't work if I do `(&room_id).into()`, so
        // I let rustc win that one fight.
        let room_alias: &RoomAliasId = &room_alias;

        let room_preview = self.inner.get_room_preview(room_alias.into(), Vec::new()).await?;

        Ok(Arc::new(RoomPreview::new(self.inner.clone(), room_preview)))
    }

    /// Waits until an at least partially synced room is received, and returns
    /// it.
    ///
    /// **Note: this function will loop endlessly until either it finds the room
    /// or an externally set timeout happens.**
    pub async fn await_room_remote_echo(&self, room_id: String) -> Result<Arc<Room>, ClientError> {
        let room_id = RoomId::parse(room_id)?;
        Ok(Arc::new(Room::new(
            self.inner.await_room_remote_echo(&room_id).await,
            self.utd_hook_manager.get().cloned(),
        )))
    }

    /// Lets the user know whether this is an `m.login.password` based auth and
    /// if the account can actually be deactivated
    pub fn can_deactivate_account(&self) -> bool {
        matches!(self.inner.auth_api(), Some(AuthApi::Matrix(_)))
    }

    /// Deactivate this account definitively. Similarly to
    /// `encryption::reset_identity` this will only work with password-based
    /// authentication (`m.login.password`)
    ///
    /// This sends the initial unauthenticated request to retrieve a User-
    /// Interactive Authentication session, then completes it with the given
    /// password.
    pub async fn deactivate_account(
        &self,
        password: String,
        erase_data: bool,
    ) -> Result<(), ClientError> {
        let account = self.inner.account();

        let Err(error) = account.deactivate(None, None, erase_data).await else {
            return Ok(());
        };

        let Some(session) = error.as_uiaa_response().and_then(|info| info.session.clone()) else {
            return Err(error.into());
        };

        let user_id = self.inner.user_id().context("No user ID found")?;
        let mut password = Password::new(user_id.to_owned().into(), password);
        password.session = Some(session);

        account.deactivate(None, Some(uiaa::AuthData::Password(password)), erase_data).await?;

        Ok(())
    }

    /// Checks if a room alias is not in use yet.
    ///
    /// Returns:
    ///
    /// - `Ok(true)` if the room alias is available.
    /// - `Ok(false)` if it's not (the resolve alias request returned a `404`
    ///   status code).
    /// - An `Err` otherwise.
    pub async fn is_room_alias_available(&self, alias: String) -> Result<bool, ClientError> {
        let alias = RoomAliasId::parse(alias)?;
        self.inner.is_room_alias_available(&alias).await.map_err(Into::into)
    }

    /// Set the media retention policy.
    pub async fn set_media_retention_policy(
        &self,
        policy: MediaRetentionPolicy,
    ) -> Result<(), ClientError> {
        let closure = async || -> Result<_, Error> {
            let store = self.inner.media_store().lock().await?;
            Ok(store.set_media_retention_policy(policy).await?)
        };

        Ok(closure().await?)
    }

    /// Clear all the non-critical caches for this Client instance.
    ///
    /// WARNING: This will clear all the caches, including the base store (state
    /// store), so callers must make sure that the Client is at rest before
    /// calling it.
    ///
    /// In particular, if a [`SyncService`] is running, it must be passed here
    /// as a parameter, or stopped before calling this method. Ideally, the send
    /// queues should have been disabled and must all be inactive (i.e. not
    /// sending events); this method will disable them, but it might not be
    /// enough if the queues are still processing events.
    ///
    /// After the method returns, the Client will be in an unstable state, and
    /// it is required that the caller reinstantiates a new Client instance, be
    /// it via dropping the previous and re-creating it, restarting their
    /// application, or any other similar means.
    ///
    /// - This will empty all the room's persisted event caches, so all rooms
    ///   will start as if they were empty.
    /// - This will delete the search index.
    /// - This will close all the stores, then get rid of the backing state
    ///   store, event cache store and media store files, if provided. The
    ///   crypto store is kept.
    pub async fn clear_caches(
        &self,
        sync_service: Option<Arc<SyncService>>,
    ) -> Result<(), ClientError> {
        let closure = async || -> Result<_, ClientError> {
            // First, make sure to expire sessions in the sync service.
            if let Some(sync_service) = sync_service {
                sync_service.inner.expire_sessions().await;
            }

            // Disable the send queues, and close all the stores: in-flight
            // operations complete, then the database connections are released,
            // so the files below aren't deleted while still in use. This must
            // come after expiring the sessions, which saves the reset sync
            // position in the crypto store.
            self.inner.pause().await?;

            // Delete the search index, now that no new event can be saved, and
            // indexed, anymore. It may share its directory with the stores, so
            // only its own files are deleted.
            #[cfg(feature = "experimental-search")]
            self.inner.search_index().clear().await.map_err(ClientError::from_err)?;

            // Delete the store files, if they exist.
            #[cfg(feature = "sqlite")]
            if let (Some(store_path), Some(cache_path)) = (&self.store_path, &self.cache_path) {
                // The state store and the crypto store both live in the same
                // store path, so we can't blindly delete the directory.
                //
                // Delete the SQLite files, as well as the write-ahead log (WAL)
                // and shared-memory (SHM) files, if they exist.
                for (dir, database_name) in [
                    (store_path, STATE_STORE_DATABASE_NAME),
                    (cache_path, EVENT_CACHE_STORE_DATABASE_NAME),
                    (cache_path, MEDIA_STORE_DATABASE_NAME),
                ] {
                    for suffix in ["", "-wal", "-shm"] {
                        let file_path = dir.join(format!("{database_name}{suffix}"));
                        if file_path.exists() {
                            debug!("Removing file: {}", file_path.display());
                            std::fs::remove_file(&file_path).map_err(|err| {
                                ClientError::Generic {
                                    msg: format!(
                                        "couldn't delete the store file {}: {err}",
                                        file_path.display()
                                    ),
                                    details: None,
                                }
                            })?;
                        }
                    }
                }
            }

            Ok(())
        };

        closure().await
    }

    /// Checks if the server supports the report room API.
    pub async fn is_report_room_api_supported(&self) -> Result<bool, ClientError> {
        use ruma::api::{Metadata, client::room::report_room};

        let supported_versions = self.inner.supported_versions().await?;
        Ok(report_room::v3::Request::PATH_BUILDER.is_supported(&supported_versions))
    }

    /// Checks if the server supports the report user API.
    pub async fn is_report_user_api_supported(&self) -> Result<bool, ClientError> {
        use ruma::api::{Metadata, client::reporting::report_user};

        let supported_versions = self.inner.supported_versions().await?;
        Ok(report_user::v3::Request::PATH_BUILDER.is_supported(&supported_versions))
    }

    /// Checks if the server supports the mutual rooms API.
    pub async fn is_mutual_rooms_api_supported(&self) -> Result<bool, ClientError> {
        use ruma::api::Metadata;

        let supported_versions = self.inner.supported_versions().await?;
        Ok(get_mutual_rooms::v1::Request::PATH_BUILDER.is_supported(&supported_versions))
    }

    /// Checks if the server supports the LiveKit RTC focus for placing calls.
    ///
    /// Transports are discovered through the authenticated
    /// `GET /_matrix/client/v1/rtc/transports` endpoint (MSC4143). If the
    /// homeserver doesn't implement it, the well-known `m.rtc_foci` are used as
    /// a fallback, unless well-known discovery was disabled with
    /// [`crate::ClientBuilder::disable_well_known_lookup`] or
    /// [`Client::disable_well_known_lookup`].
    ///
    /// Both the `m.livekit` and the legacy `livekit` transport types count as
    /// LiveKit support.
    #[allow(deprecated)]
    pub async fn is_livekit_rtc_supported(&self) -> Result<bool, ClientError> {
        let transports = self.inner.discover_rtc_transports().await?.unwrap_or_default();
        Ok(transports.iter().any(|transport| {
            matches!(transport, RumaRtcTransport::LiveKit(_) | RumaRtcTransport::LegacyLiveKit(_))
        }))
    }

    /// Discover the RTC transports advertised by the homeserver.
    ///
    /// The transports are first looked up through the authenticated
    /// `GET /_matrix/client/v1/rtc/transports` endpoint (MSC4143). If the
    /// homeserver doesn't implement that endpoint, this falls back to the
    /// `m.rtc_foci` field of the well-known, unless well-known discovery was
    /// disabled with [`crate::ClientBuilder::disable_well_known_lookup`] or
    /// [`crate::Client::disable_well_known_lookup`].
    ///
    /// Returns `None` if neither source could provide transports, which is kept
    /// distinct from an empty list, i.e. a homeserver that advertises no
    /// transports at all.
    pub async fn discover_rtc_transports(&self) -> Result<Option<Vec<RtcTransport>>, ClientError> {
        Ok(self
            .inner
            .discover_rtc_transports()
            .await?
            .map(|transports| transports.iter().map(Into::into).collect()))
    }

    /// Obtain a JWT to authenticate with a LiveKit SFU, through the
    /// homeserver's `/rtc/livekit/get_token` endpoint (MSC4195).
    ///
    /// # Arguments
    ///
    /// * `url` - The WebSocket URL of the LiveKit SFU to obtain a token for.
    /// * `room_id` - The room where the `m.rtc.member` event is present.
    /// * `slot_id` - The slot ID from the `m.rtc.member` event.
    /// * `member_id` - The `member.id` property of the user's own
    ///   `m.rtc.member` event.
    /// * `server_name` - The server name of the sender of the `m.rtc.member`
    ///   event that advertised the SFU. If `None`, the homeserver uses its own
    ///   server name.
    ///
    /// Homeservers that don't implement the endpoint respond with an
    /// `M_UNRECOGNIZED` error.
    pub async fn rtc_livekit_get_token(
        &self,
        url: String,
        room_id: String,
        slot_id: String,
        member_id: String,
        server_name: Option<String>,
    ) -> Result<String, ClientError> {
        let room_id = RoomId::parse(room_id)?;
        let server_name = server_name.map(ServerName::parse).transpose()?;
        let response =
            self.inner.rtc_livekit_get_token(url, room_id, slot_id, member_id, server_name).await?;
        Ok(response.jwt)
    }

    /// Hand the delayed leave event of a MatrixRTC session over to the
    /// homeserver, through its `/rtc/livekit/delegate_delayed_leave` endpoint
    /// (MSC4195).
    ///
    /// # Arguments
    ///
    /// * `url` - The WebSocket URL of the LiveKit SFU that the user has
    ///   connected to.
    /// * `room_id` - The room where the `m.rtc.member` event is present.
    /// * `slot_id` - The slot ID from the `m.rtc.member` event.
    /// * `member_id` - The `member.id` property of the `m.rtc.member` event.
    /// * `delay_id` - The ID of the delayed `m.rtc.member` leave event to
    ///   delegate.
    ///
    /// Homeservers that don't implement the endpoint respond with an
    /// `M_UNRECOGNIZED` error.
    pub async fn rtc_livekit_delegate_delayed_leave(
        &self,
        url: String,
        room_id: String,
        slot_id: String,
        member_id: String,
        delay_id: String,
    ) -> Result<(), ClientError> {
        let room_id = RoomId::parse(room_id)?;
        self.inner
            .rtc_livekit_delegate_delayed_leave(url, room_id, slot_id, member_id, delay_id)
            .await?;
        Ok(())
    }

    /// Checks if the server supports the Profiles sliding sync extension.
    pub async fn is_profiles_sliding_sync_extension_supported(&self) -> Result<bool, ClientError> {
        Ok(self.inner.is_global_profile_sync_enabled().await?)
    }

    /// Checks if the server supports user status.
    pub async fn is_user_status_supported(&self) -> Result<bool, ClientError> {
        let supports_profiles_sync_extension =
            self.is_profiles_sliding_sync_extension_supported().await?;

        let can_set_status_field = self
            .inner
            .homeserver_capabilities()
            .extended_profile_fields()
            .await?
            .can_set_field(&ProfileFieldName::Status);

        Ok(supports_profiles_sync_extension && can_set_status_field)
    }

    /// Get information about the homeserver's advertised map tile server, if
    /// any.
    ///
    /// Reads the `tile_server` field of the matrix client well-known (MSC3488).
    /// Uses the cached well-known when available, otherwise fetches it from the
    /// homeserver.
    pub async fn tile_server(&self) -> Option<matrix_sdk::TileServerInfo> {
        self.inner.tile_server().await
    }

    /// Checks which modes of QR code login this client supports to log in.
    ///
    /// This is meant for a new client that isn't logged in yet. For an
    /// existing client that wants to grant a login to a new client, use
    /// [`Client::check_qr_grant_login_support()`] instead.
    ///
    /// Call this before offering to log in with a QR code, to only offer the
    /// supported modes to the user.
    ///
    /// Scanning a QR code is always supported, so this never returns
    /// [`QrCodeLoginSupport::Unsupported`]. Generating a QR code is supported
    /// if the homeserver supports creating rendezvous sessions.
    ///
    /// Returns an error if the support can't be fetched from the homeserver,
    /// so that it can be retried later.
    pub async fn check_qr_login_support(&self) -> Result<QrCodeLoginSupport, ClientError> {
        Ok(self.inner.oauth().check_qr_login_support().await?)
    }

    /// Checks which modes of QR code login this client supports to grant a
    /// login to a new client.
    ///
    /// This is meant for an existing client that is logged in. For a new
    /// client that wants to log in, use
    /// [`Client::check_qr_login_support()`] instead.
    ///
    /// Call this before offering to grant a login with a QR code, to only offer
    /// the supported modes to the user. For example, this avoids the
    /// [`HumanQrGrantLoginError::UnsupportedProtocol`] error when the
    /// authorization server doesn't support the device authorization grant.
    ///
    /// This returns [`QrCodeLoginSupport::Unsupported`] unless OAuth 2.0 was
    /// used to log in this client and the authorization server supports the
    /// device authorization grant. Otherwise, scanning a QR code is supported,
    /// and generating a QR code is supported if the homeserver supports
    /// creating rendezvous sessions.
    ///
    /// Returns an error if the support can't be fetched from the servers, so
    /// that it can be retried later.
    ///
    /// Granting a login also requires this device to have the private
    /// cross-signing keys, which is usually the case once it is verified. This
    /// isn't checked here, because it can change when this device is verified.
    /// Otherwise, granting a login fails with
    /// [`HumanQrGrantLoginError::MissingSecretsBackup`].
    ///
    /// [`HumanQrGrantLoginError::MissingSecretsBackup`]: crate::qr_code::HumanQrGrantLoginError::MissingSecretsBackup
    /// [`HumanQrGrantLoginError::UnsupportedProtocol`]: crate::qr_code::HumanQrGrantLoginError::UnsupportedProtocol
    pub async fn check_qr_grant_login_support(&self) -> Result<QrCodeLoginSupport, ClientError> {
        Ok(self.inner.oauth().check_qr_grant_login_support().await?)
    }

    /// Get server vendor information from the federation API.
    ///
    /// This method retrieves information about the server's name and version by
    /// calling the `/_matrix/federation/v1/version` endpoint.
    pub async fn server_vendor_info(&self) -> Result<matrix_sdk::ServerVendorInfo, ClientError> {
        Ok(self.inner.server_vendor_info(None).await?)
    }

    /// Subscribe to changes in the room invite permission configuration.
    pub async fn subscribe_to_invite_permission(
        &self,
        listener: Box<dyn InvitePermissionListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let (initial_value, stream) =
            self.inner.account().observe_invite_permission_config().await?;

        // Missing configuration is treated as unrestricted.
        let state = initial_value
            .map_or(InvitePermissionState::Unrestricted, |config| config.default_action.into());

        // Send the initial value to the listener.
        listener.on_change(state);

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            // Listen for changes and notify the listener.
            let mut stream = pin!(stream);
            while let Some(config) = stream.next().await {
                listener.on_change(config.default_action.into());
            }
        }))))
    }

    /// Set the room invite permission for this account.
    pub async fn set_invite_permission(
        &self,
        action: InvitePermissionAction,
    ) -> Result<(), ClientError> {
        let account = self.inner.account();

        let mut config = account.fetch_invite_permission_config().await?.unwrap_or_default();

        config.default_action = action.into();

        account.set_invite_permission_config(config).await?;

        Ok(())
    }

    /// Get the room invite permission stored in the cache.
    ///
    /// A missing configuration is treated as unrestricted.
    pub async fn get_invite_permission(&self) -> Result<InvitePermissionState, ClientError> {
        let config = self.inner.account().get_invite_permission_config().await?;

        Ok(config
            .map_or(InvitePermissionState::Unrestricted, |config| config.default_action.into()))
    }

    /// Subscribe to changes in the media preview configuration.
    pub async fn subscribe_to_media_preview_config(
        &self,
        listener: Box<dyn MediaPreviewConfigListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let (initial_value, stream) = self.inner.account().observe_media_preview_config().await?;

        // Send the initial value to the listener.
        listener.on_change(initial_value.map(|config| config.into()));

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            // Listen for changes and notify the listener.
            let mut stream = pin!(stream);
            while let Some(media_preview_config) = stream.next().await {
                listener.on_change(Some(media_preview_config.into()));
            }
        }))))
    }

    /// Set the media previews timeline display policy
    pub async fn set_media_preview_display_policy(
        &self,
        policy: MediaPreviews,
    ) -> Result<(), ClientError> {
        self.inner.account().set_media_previews_display_policy(policy.into()).await?;
        Ok(())
    }

    /// Get the media previews timeline display policy currently stored in the
    /// cache.
    pub async fn get_media_preview_display_policy(
        &self,
    ) -> Result<Option<MediaPreviews>, ClientError> {
        let configuration = self.inner.account().get_media_preview_config_event_content().await?;
        match configuration {
            Some(configuration) => Ok(configuration.media_previews.map(Into::into)),
            None => Ok(None),
        }
    }

    /// Set the invite request avatars display policy
    pub async fn set_invite_avatars_display_policy(
        &self,
        policy: InviteAvatars,
    ) -> Result<(), ClientError> {
        self.inner.account().set_invite_avatars_display_policy(policy.into()).await?;
        Ok(())
    }

    /// Get the invite request avatars display policy currently stored in the
    /// cache.
    pub async fn get_invite_avatars_display_policy(
        &self,
    ) -> Result<Option<InviteAvatars>, ClientError> {
        let configuration = self.inner.account().get_media_preview_config_event_content().await?;
        match configuration {
            Some(configuration) => Ok(configuration.invite_avatars.map(Into::into)),
            None => Ok(None),
        }
    }

    /// Fetch the media preview configuration from the server.
    pub async fn fetch_media_preview_config(
        &self,
    ) -> Result<Option<MediaPreviewConfig>, ClientError> {
        Ok(self.inner.account().fetch_media_preview_config_event_content().await?.map(Into::into))
    }

    /// Fetch the server's message retention policy configuration.
    ///
    /// Returns the server-level retention policy limits and any per-room
    /// overrides defined by the server, or `None` if the homeserver doesn't
    /// implement the endpoint.
    ///
    /// This always makes a request to the homeserver. On success, the
    /// response is stored in the client's cache and persisted in the state
    /// store, so it can be read with [`Client::retention_configuration`],
    /// even after a restart without connectivity.
    ///
    /// See
    /// [MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)
    /// for more info.
    pub async fn fetch_retention_configuration(
        &self,
    ) -> Result<Option<RetentionConfiguration>, ClientError> {
        Ok(self.inner.fetch_retention_configuration().await?.map(Into::into))
    }

    /// Get the server's message retention policy configuration, from the cache
    /// if possible.
    ///
    /// If the cached value is missing or older than 6 hours, it is re-fetched
    /// from the homeserver with [`Client::fetch_retention_configuration`]. If
    /// that request fails (e.g. because there is no connectivity) and a stale
    /// value is cached, the stale value is returned instead. The only
    /// exception is when the homeserver doesn't implement the endpoint, in
    /// which case `None` is always returned.
    ///
    /// See
    /// [MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)
    /// for more info.
    pub async fn retention_configuration(
        &self,
    ) -> Result<Option<RetentionConfiguration>, ClientError> {
        Ok(self.inner.retention_configuration().await?.map(Into::into))
    }

    /// Gets the `max_upload_size` value from the homeserver, which controls the
    /// max size a media upload request can have.
    pub async fn get_max_media_upload_size(&self) -> Result<u64, ClientError> {
        let max_upload_size = self.inner.load_or_fetch_max_upload_size().await?;
        Ok(max_upload_size.into())
    }

    /// Subscribe to [`RoomInfo`] updates given a provided [`RoomId`].
    ///
    /// This works even for rooms we haven't received yet, so we can subscribe
    /// to this and wait until we receive updates from them when sync responses
    /// are processed.
    ///
    /// Note this method should be used sparingly since using callback
    /// interfaces is expensive, as well as keeping them alive for a long time.
    /// Usages of this method should be short-lived and dropped as soon as
    /// possible.
    pub async fn subscribe_to_room_info(
        &self,
        room_id: String,
        listener: Box<dyn RoomInfoListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let room_id = RoomId::parse(room_id)?;

        // Emit the initial event, if present
        if let Some(room) = self.inner.get_room(&room_id)
            && let Ok(room_info) = RoomInfo::new(&room).await
        {
            listener.call(room_info);
        }

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn({
            let client = self.inner.clone();
            let mut receiver = client.room_info_notable_update_receiver();
            async move {
                while let Ok(room_update) = receiver.recv().await {
                    if room_update.room_id != room_id {
                        continue;
                    }

                    if let Some(room) = client.get_room(&room_id)
                        && let Ok(room_info) = RoomInfo::new(&room).await
                    {
                        listener.call(room_info);
                    }
                }
            }
        }))))
    }

    /// Start a search backfill sweep in the background.
    ///
    /// Back-paginates message history for every room, down to a ~3-month floor,
    /// front-loaded by recency (the last week for all rooms first, then the
    /// previous week, and so on), to populate the search index.
    ///
    /// Requires `ClientBuilder::enable_automatic_back_pagination` and
    /// `ClientBuilder::enable_event_cache` to have been enabled, otherwise
    /// this no-ops.
    pub fn run_search_backfill(&self, strategy: SearchBackfillStrategy) -> Arc<TaskHandle> {
        let client = self.inner.clone();

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            if let Some(event_cache) = client.event_cache() {
                event_cache.run_search_backfill(strategy).await;
            }
        })))
    }

    pub fn homeserver_capabilities(&self) -> HomeserverCapabilities {
        HomeserverCapabilities::new(self.inner.homeserver_capabilities())
    }

    /// Enables or disables the content scanner feature using the provided
    /// [`ContentScanner`] instance.
    pub async fn set_content_scanner(&self, content_scanner: Option<Arc<ContentScanner>>) {
        let media_fetcher = if let Some(content_scanner) = &content_scanner {
            content_scanner.media_fetcher()
        } else {
            Arc::new(DefaultMediaFetcher)
        };
        self.inner.set_media_fetcher(media_fetcher).await;

        *self.content_scanner.write().await = content_scanner;
    }

    /// Returns the currently used [`ContentScanner`] instance, if any.
    pub async fn content_scanner(&self) -> Option<Arc<ContentScanner>> {
        self.content_scanner.read().await.clone()
    }

    /// Olm-encrypt a to-device message and send it to a set of recipient
    /// devices.
    ///
    /// # Arguments
    ///
    /// - `event_type` - The type of the to-device event to send.
    /// - `recipients` - The devices to send the message to, as a `user id ->
    ///   device ids` map. The special device id `"*"` targets every device of
    ///   that user we know about.
    ///
    /// - `content` - The content of the to-device event, as a JSON string,
    ///   encrypted for and sent to every recipient.
    ///
    /// The returned value contains details of any recipients that did not
    /// receive the message
    pub async fn send_encrypted_to_device_message(
        &self,
        event_type: String,
        recipients: HashMap<String, Vec<String>>,
        content: String,
    ) -> Result<SendToDeviceOutcome, ClientError> {
        let mut ruma_recipients = BTreeMap::new();

        for (user_id, device_ids) in recipients {
            let user_id = UserId::parse(&user_id)?;
            let device_ids = device_ids
                .iter()
                .map(|device_id| {
                    DeviceIdOrAllDevices::try_from(device_id.as_str()).map_err(|e| {
                        ClientError::Generic {
                            msg: format!("Invalid device id `{device_id}`: {e}"),
                            details: None,
                        }
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;

            ruma_recipients.insert(user_id, device_ids);
        }

        let content = Raw::<AnyToDeviceEventContent>::from_json_string(content)?;

        let failures = self
            .inner
            .send_encrypted_to_device(
                &ToDeviceEventType::from(event_type),
                ruma_recipients,
                content,
            )
            .await?;

        Ok(SendToDeviceOutcome {
            failures: failures
                .into_iter()
                .map(|(user_id, device_ids)| {
                    (user_id.to_string(), device_ids.iter().map(ToString::to_string).collect())
                })
                .collect(),
        })
    }

    /// Subscribe to the custom to-device messages received by this client.
    ///
    /// The listener is called with every to-device message whose type is one of
    /// `event_types`, or with every custom to-device message if `event_types`
    /// is empty. A message that was sent encrypted is delivered decrypted,
    /// along with its encryption info.
    ///
    /// The to-device traffic the SDK uses for its own crypto machinery and the
    /// messages it could not decrypt are never delivered.
    ///
    /// Use the returned [`TaskHandle`] to cancel the subscription.
    pub fn subscribe_to_custom_to_device_messages(
        &self,
        event_types: Vec<String>,
        listener: Box<dyn ToDeviceMessageListener>,
    ) -> Arc<TaskHandle> {
        let event_types = event_types.into_iter().map(ToDeviceEventType::from).collect();
        let messages = self.inner.subscribe_to_custom_to_device_messages(event_types);

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let mut messages = pin!(messages);

            while let Some(message) = messages.next().await {
                match ToDeviceMessage::try_from(message) {
                    Ok(message) => listener.on_message(message),
                    Err(error) => warn!("Skipping malformed to-device message: {error}"),
                }
            }
        })))
    }

    /// Subscribe to the total unread notification count of this [`Client`].
    ///
    /// The listener is called at most once every `min_interval` when new
    /// [`RoomInfoNotableUpdate`] are received. This interval mode is to avoid
    /// calculating hundreds of new values in a very small amount of time.
    ///
    /// An initial value will be reported as soon as the subscription starts.
    ///
    /// Use the returned [`TaskHandle`] to cancel the subscription.
    pub fn observe_total_unread_notifications(
        &self,
        listener: Box<dyn TotalUnreadNotificationsListener>,
        min_interval: Duration,
    ) -> Arc<TaskHandle> {
        let stream = self.inner.observe_total_unread_notifications(min_interval);

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let mut stream = pin!(stream);

            while let Some(total_count) = stream.next().await {
                listener.on_update(total_count);
            }
        })))
    }
}

/// A callback interface for receiving updates of the total unread notification
/// count.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait TotalUnreadNotificationsListener: SyncOutsideWasm + SendOutsideWasm {
    fn on_update(&self, count: u64);
}

/// What to do with a delayed event that hasn't been distributed to the room
/// yet ([MSC4140]).
///
/// [MSC4140]: https://github.com/matrix-org/matrix-spec-proposals/pull/4140
#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum DelayedEventUpdateAction {
    /// Cancel the delayed event: it will never be sent to the room.
    Cancel,
    /// Restart the delay timeout, keeping the event scheduled.
    Restart,
    /// Send the event to the room right away.
    Send,
}

impl From<DelayedEventUpdateAction> for UpdateAction {
    fn from(value: DelayedEventUpdateAction) -> Self {
        match value {
            DelayedEventUpdateAction::Cancel => Self::Cancel,
            DelayedEventUpdateAction::Restart => Self::Restart,
            DelayedEventUpdateAction::Send => Self::Send,
        }
    }
}

#[matrix_sdk_ffi_macros::export]
impl Client {
    /// Cancel, restart or immediately send a previously scheduled delayed
    /// event ([MSC4140]).
    ///
    /// # Arguments
    ///
    /// * `delay_id` - The identifier returned by [`Room::send_delayed_event`]
    ///   or [`Room::send_delayed_state_event`].
    ///
    /// * `action` - What should happen to the delayed event.
    ///
    /// * `request_config_override` - Overrides the client's request config for
    ///   this request. Fields that are not set keep the client's values.
    ///
    /// [MSC4140]: https://github.com/matrix-org/matrix-spec-proposals/pull/4140
    /// [`Room::send_delayed_event`]: crate::room::Room::send_delayed_event
    /// [`Room::send_delayed_state_event`]: crate::room::Room::send_delayed_state_event
    #[uniffi::method(default(request_config_override = None))]
    pub async fn update_delayed_event(
        &self,
        delay_id: String,
        action: DelayedEventUpdateAction,
        request_config_override: Option<RequestConfigOverride>,
    ) -> Result<(), ClientError> {
        let request_config = request_config_override.map(|request_config_override| {
            request_config_override.apply_to(self.inner.request_config())
        });

        self.inner.update_delayed_event(delay_id, action.into(), request_config).await?;

        Ok(())
    }
}

#[cfg(feature = "unstable-msc4354")]
#[matrix_sdk_ffi_macros::export]
impl Client {
    /// Checks if the server supports sticky events.
    ///
    /// This is async and fallible as it may use the network to retrieve the
    /// server supported features, if they aren't cached already.
    pub async fn is_sticky_events_supported(&self) -> Result<bool, ClientError> {
        Ok(self.inner.supports_sticky_events().await?)
    }
}

/// The outcome of a [`Client::send_encrypted_to_device_message`] call.
#[derive(Clone, Debug, uniffi::Record)]
pub struct SendToDeviceOutcome {
    /// The devices that did not receive the message, as a
    /// `user id -> device ids` map.
    ///
    /// A device can end up in here because it is unknown to us, or because
    /// encrypting the message for it failed. An empty map means every recipient
    /// was served.
    pub failures: HashMap<String, Vec<String>>,
}

/// A listener for incoming to-device messages, registered with
/// [`Client::subscribe_to_custom_to_device_messages`].
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait ToDeviceMessageListener: SyncOutsideWasm + SendOutsideWasm {
    fn on_message(&self, message: ToDeviceMessage);
}

/// A custom to-device message received by the client.
#[derive(Clone, uniffi::Record)]
pub struct ToDeviceMessage {
    /// The type of the message.
    pub event_type: String,
    /// The user id that _claims_ to have sent this message.
    ///
    /// This is unauthenticated. For an encrypted message, trust
    /// `encryption_info.sender_id` instead, which is cryptographically
    /// attested.
    pub sender_id: String,
    /// The message content, as a JSON string.
    pub content: String,
    /// The encryption data of this message, or `None` if it arrived in the
    /// clear.
    pub encryption_info: Option<EventEncryptionInfo>,
}

impl TryFrom<SdkToDeviceMessage> for ToDeviceMessage {
    type Error = serde_json::Error;

    fn try_from(message: SdkToDeviceMessage) -> Result<Self, Self::Error> {
        /// The subset of a to-device event that is exposed over FFI.
        #[derive(Deserialize)]
        struct ToDeviceMessageHelper<'a> {
            #[serde(rename = "type")]
            event_type: String,
            sender: String,
            #[serde(borrow)]
            content: &'a RawJsonValue,
        }

        let helper: ToDeviceMessageHelper<'_> = serde_json::from_str(message.raw.json().get())?;

        Ok(Self {
            event_type: helper.event_type,
            sender_id: helper.sender,
            content: helper.content.get().to_owned(),
            encryption_info: message.encryption_info.as_ref().map(Into::into),
        })
    }
}

/// Whether the event of a notification computed during sync must be reported to
/// a [`NotificationEventListener`].
///
/// The SDK computes a notification for every event whose push actions include
/// `notify`. For a room the current user is invited to, that may be any of the
/// room's stripped state events: only the current user's invite is reported.
fn is_reported_to_notification_event_listener(
    event: &RawAnySyncOrStrippedTimelineEvent,
    own_user_id: &UserId,
) -> bool {
    match event {
        RawAnySyncOrStrippedTimelineEvent::Sync(_) => true,
        RawAnySyncOrStrippedTimelineEvent::Stripped(raw) => match raw.deserialize() {
            Ok(AnyStrippedStateEvent::RoomMember(member)) => {
                member.state_key == own_user_id
                    && member.content.membership == MembershipState::Invite
            }
            Ok(_) => false,
            Err(err) => {
                tracing::warn!("Failed to deserialize notifying stripped state event: {err}");
                false
            }
        },
    }
}

async fn notification_handler(
    notification: Notification,
    room: matrix_sdk::Room,
    listener: Arc<Box<dyn SyncNotificationListener>>,
) {
    let Some(room_info) = notification_room_info(&room).await else { return };

    if let Some(item) = notification_item_from_sync(notification, &room, room_info).await {
        listener.on_notification(item, room.room_id().to_string());
    }
}

/// Build the [`NotificationItem`]s to report to a [`NotificationEventListener`]
/// for the notifications of a sync response, grouped by the ID of their room.
///
/// Rooms without any notification to report are left out.
async fn notification_items_for_listener(
    notifications: SyncNotifications,
    client: &MatrixClient,
) -> HashMap<String, Vec<NotificationItem>> {
    let mut items = HashMap::new();
    let Some(own_user_id) = client.user_id() else { return items };

    let SyncNotifications { mut notifications, edits } = notifications;

    // The edits are reported like the notifications, in the order they were
    // received in.
    for (room_id, room_edits) in edits {
        let room_notifications = notifications.entry(room_id).or_default();
        room_notifications.extend(room_edits);
        room_notifications.sort_by_key(|notification| match &notification.event {
            RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
                raw.get_field::<MilliSecondsSinceUnixEpoch>("origin_server_ts").ok().flatten()
            }
            RawAnySyncOrStrippedTimelineEvent::Stripped(_) => None,
        });
    }

    for (room_id, room_notifications) in notifications {
        let room_notifications: Vec<_> = room_notifications
            .into_iter()
            .filter(|notification| {
                is_reported_to_notification_event_listener(&notification.event, own_user_id)
            })
            .collect();

        if room_notifications.is_empty() {
            continue;
        }

        let Some(room) = client.get_room(&room_id) else {
            warn!(?room_id, "Can't report notifications, room not found");
            continue;
        };

        // The room's information is the same for all its notifications.
        let Some(room_info) = notification_room_info(&room).await else { continue };

        let mut room_items = Vec::with_capacity(room_notifications.len());
        for notification in room_notifications {
            if let Some(item) =
                notification_item_from_sync(notification, &room, room_info.clone()).await
            {
                room_items.push(item);
            }
        }

        if !room_items.is_empty() {
            items.insert(room_id.to_string(), room_items);
        }
    }

    items
}

/// Build the [`NotificationItem`] of a notification computed during sync, in
/// the given room, whose information is `room_info`.
///
/// Returns `None` if the event can't be deserialized.
async fn notification_item_from_sync(
    notification: Notification,
    room: &matrix_sdk::Room,
    room_info: NotificationRoomInfo,
) -> Option<NotificationItem> {
    // Extract information about the actions
    let is_noisy = notification.actions.iter().any(|a| a.sound().is_some());
    let has_mention = notification.actions.iter().any(|a| a.is_highlight());

    // Convert SDK actions to FFI type
    let actions: Vec<crate::notification_settings::Action> =
        notification.actions.into_iter().filter_map(|action| action.try_into().ok()).collect();

    // Convert SDK event to FFI type
    let (sender, event, thread_id, raw_event) = match notification.event {
        RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
            let raw_event = raw.json().get().to_owned();
            match raw.deserialize() {
                Ok(deserialized) => {
                    let sender = deserialized.sender().to_owned();
                    let thread_id = if let AnySyncTimelineEvent::MessageLike(event) = &deserialized
                        && let Some(AnyMessageLikeEventContent::RoomMessage(content)) =
                            event.original_content()
                        && let Some(Relation::Thread(thread)) = content.relates_to
                    {
                        Some(thread.event_id.to_string())
                    } else {
                        None
                    };
                    let event = NotificationEvent::Timeline {
                        event: Arc::new(crate::event::TimelineEvent(Box::new(deserialized))),
                        replaces_event: crate::notification::replaced_event_id(&raw),
                    };
                    (sender, event, thread_id, raw_event)
                }
                Err(err) => {
                    tracing::warn!("Failed to deserialize timeline event: {err}");
                    return None;
                }
            }
        }
        RawAnySyncOrStrippedTimelineEvent::Stripped(raw) => {
            let raw_event = raw.json().get().to_owned();
            match raw.deserialize() {
                Ok(deserialized) => {
                    let sender = deserialized.sender().to_owned();
                    let event = NotificationEvent::Invite { sender: sender.to_string() };
                    let thread_id = None;
                    (sender, event, thread_id, raw_event)
                }
                Err(err) => {
                    tracing::warn!("Failed to deserialize stripped state event: {err}");
                    return None;
                }
            }
        }
    };

    // Compile sender info
    let sender = room.get_member_no_sync(&sender).await.ok().flatten();
    let sender_info = if let Some(sender) = sender.as_ref() {
        NotificationSenderInfo {
            display_name: sender.display_name().map(|name| name.to_owned()),
            avatar_url: sender.avatar_url().map(|uri| uri.to_string()),
            is_name_ambiguous: sender.name_ambiguous(),
        }
    } else {
        NotificationSenderInfo { display_name: None, avatar_url: None, is_name_ambiguous: false }
    };

    Some(NotificationItem {
        event,
        raw_event,
        sender_info,
        room_info,
        is_noisy: Some(is_noisy),
        has_mention: Some(has_mention),
        thread_id,
        actions: Some(actions),
    })
}

/// The information about a room to put in the [`NotificationItem`]s of its
/// notifications.
///
/// Returns `None` if some information about the room is missing.
async fn notification_room_info(room: &matrix_sdk::Room) -> Option<NotificationRoomInfo> {
    let display_name = match room.display_name().await {
        Ok(name) => name.to_string(),
        Err(err) => {
            tracing::warn!("Failed to calculate the room's display name: {err}");
            return None;
        }
    };
    let is_direct = match room.is_direct().await {
        Ok(is_direct) => is_direct,
        Err(err) => {
            tracing::warn!("Failed to determine if room is direct or not: {err}");
            return None;
        }
    };
    let room_info = NotificationRoomInfo {
        display_name,
        avatar_url: room.avatar_url().map(Into::into),
        canonical_alias: room.canonical_alias().map(Into::into),
        topic: room.topic(),
        join_rule: room.join_rule().map(TryInto::try_into).transpose().ok().flatten(),
        joined_members_count: room.joined_members_count(),
        service_members: room
            .service_members()
            .unwrap_or_default()
            .iter()
            .map(ToString::to_string)
            .collect(),
        active_service_members_count: room
            .update_active_service_members()
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
            .len() as u64,
        is_encrypted: Some(room.encryption_state().is_encrypted()),
        is_direct,
        is_space: room.is_space(),
        is_dm: room.compute_is_dm().await.ok().unwrap_or_default(),
        can_send_message: room.power_levels_or_default().await.user_can_send_message(
            room.own_user_id(),
            ruma::events::MessageLikeEventType::RoomMessage,
        ),
    };

    Some(room_info)
}

#[cfg(feature = "experimental-element-recent-emojis")]
mod recent_emoji {
    use crate::{client::Client, error::ClientError};

    /// Represents an emoji recently used for reactions.
    #[derive(Debug, uniffi::Record)]
    pub struct RecentEmoji {
        /// The actual emoji text representation.
        pub emoji: String,
        /// The number of times this emoji has been used for reactions.
        pub count: u64,
    }

    #[matrix_sdk_ffi_macros::export]
    impl Client {
        /// Adds a recently used emoji to the list and uploads the updated
        /// `io.element.recent_emoji` content to the global account data.
        pub async fn add_recent_emoji(&self, emoji: String) -> Result<(), ClientError> {
            Ok(self.inner.account().add_recent_emoji(&emoji).await?)
        }

        /// Gets the list of recently used emojis from the
        /// `io.element.recent_emoji` global account data.
        pub async fn get_recent_emojis(&self) -> Result<Vec<RecentEmoji>, ClientError> {
            Ok(self
                .inner
                .account()
                .get_recent_emojis(false)
                .await?
                .into_iter()
                .map(|(emoji, count)| RecentEmoji { emoji, count: count.into() })
                .collect::<Vec<RecentEmoji>>())
        }
    }
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait InvitePermissionListener: SyncOutsideWasm + SendOutsideWasm {
    fn on_change(&self, invite_permission: InvitePermissionState);
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait MediaPreviewConfigListener: SyncOutsideWasm + SendOutsideWasm {
    fn on_change(&self, media_preview_config: Option<MediaPreviewConfig>);
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait IgnoredUsersListener: SyncOutsideWasm + SendOutsideWasm {
    fn call(&self, ignored_user_ids: Vec<String>);
}

#[derive(uniffi::Enum)]
pub enum NotificationProcessSetup {
    MultipleProcesses,
    SingleProcess { sync_service: Arc<SyncService> },
}

impl From<NotificationProcessSetup> for MatrixNotificationProcessSetup {
    fn from(value: NotificationProcessSetup) -> Self {
        match value {
            NotificationProcessSetup::MultipleProcesses => {
                MatrixNotificationProcessSetup::MultipleProcesses
            }
            NotificationProcessSetup::SingleProcess { sync_service } => {
                MatrixNotificationProcessSetup::SingleProcess {
                    sync_service: sync_service.inner.clone(),
                }
            }
        }
    }
}

/// Information about a room, that was resolved from a room alias.
#[derive(uniffi::Record)]
pub struct ResolvedRoomAlias {
    /// The room ID that the alias resolved to.
    pub room_id: String,
    /// A list of servers that can be used to find the room by its room ID.
    pub servers: Vec<String>,
}

impl From<get_alias::v3::Response> for ResolvedRoomAlias {
    fn from(value: get_alias::v3::Response) -> Self {
        Self {
            room_id: value.room_id.to_string(),
            servers: value.servers.iter().map(ToString::to_string).collect(),
        }
    }
}

#[derive(uniffi::Record)]
pub struct SearchUsersResults {
    pub results: Vec<UserProfile>,
    pub limited: bool,
}

impl From<search_users::v3::Response> for SearchUsersResults {
    fn from(value: search_users::v3::Response) -> Self {
        let results: Vec<UserProfile> = value.results.iter().map(UserProfile::from).collect();
        SearchUsersResults { results, limited: value.limited }
    }
}

/// A batch of the rooms the current user shares with another user.
#[derive(uniffi::Record)]
pub struct MutualRooms {
    /// The total number of shared rooms, across all batches.
    pub count: u64,
    /// The IDs of the shared rooms in this batch.
    pub joined: Vec<String>,
    /// The token to pass as `from` to get the next batch, if there is one.
    pub next_batch: Option<String>,
}

impl From<get_mutual_rooms::v1::Response> for MutualRooms {
    fn from(value: get_mutual_rooms::v1::Response) -> Self {
        let joined = value.joined.iter().map(ToString::to_string).collect();
        MutualRooms { count: value.count.into(), joined, next_batch: value.next_batch }
    }
}

/// A user's presence, as reported by the homeserver.
#[derive(uniffi::Record)]
pub struct PresenceInfo {
    pub presence: PresenceState,
    /// The user's status message, if they set one.
    pub status_msg: Option<String>,
    /// Whether the user is currently active.
    pub currently_active: Option<bool>,
    /// How long ago, in milliseconds, the user last performed an action.
    pub last_active_ago_ms: Option<u64>,
}

impl From<get_presence::v3::Response> for PresenceInfo {
    fn from(response: get_presence::v3::Response) -> Self {
        Self {
            presence: response.presence.into(),
            status_msg: response.status_msg,
            currently_active: response.currently_active,
            last_active_ago_ms: response
                .last_active_ago
                .map(|ago| ago.as_millis().try_into().unwrap_or(u64::MAX)),
        }
    }
}

#[derive(uniffi::Record)]
pub struct UserProfile {
    pub user_id: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,

    /// The user's status (MSC4426 `m.status` profile field), if set.
    pub status: Option<UserStatus>,

    /// Set when the user is in a call (MSC4426 `m.call` profile field).
    ///
    /// `None` means the user is not in a call.
    /// `Some(UserCall { call_joined_ts: None })` means the user is in a call
    /// but the join time wasn't recorded.
    pub call: Option<UserCall>,
}

impl UserProfile {
    /// Fetch the profile for the given user ID, using the given [`Account`]
    /// API.
    pub(crate) async fn fetch(account: &Account, user_id: &UserId) -> Result<Self, ClientError> {
        let response = account.fetch_user_profile_of(user_id).await?;
        Self::from_profile(user_id, &response.data)
    }

    /// Build a [`UserProfile`] from a [`ruma::profile::UserProfile`].
    fn from_profile(
        user_id: &UserId,
        profile: &ruma::profile::UserProfile,
    ) -> Result<Self, ClientError> {
        let display_name = Self::get_field::<DisplayName>(profile)?;
        let avatar_url = Self::get_field::<AvatarUrl>(profile)?.map(|url| url.to_string());
        let status = Self::get_field::<Status>(profile)?.map(UserStatus::from);
        let call = Self::get_field::<Call>(profile)?.map(UserCall::from);

        Ok(UserProfile { user_id: user_id.to_string(), display_name, avatar_url, status, call })
    }

    /// Reads a static profile field, tolerating an explicit `null` value by
    /// treating it as absent while still surfacing genuine decode errors.
    fn get_field<F: StaticProfileField>(
        profile: &ruma::profile::UserProfile,
    ) -> Result<Option<F::Value>, ClientError> {
        match profile.get(F::NAME) {
            Some(value) if !value.is_null() => Ok(Some(serde_json::from_value(value.clone())?)),
            _ => Ok(None),
        }
    }
}

impl From<&search_users::v3::User> for UserProfile {
    fn from(value: &search_users::v3::User) -> Self {
        UserProfile {
            user_id: value.user_id.to_string(),
            display_name: value.display_name.clone(),
            avatar_url: value.avatar_url.as_ref().map(|url| url.to_string()),
            status: None,
            call: None,
        }
    }
}

#[matrix_sdk_ffi_macros::export]
impl Client {
    /// Set the current user's status (MSC4426 `m.status` profile field).
    ///
    /// Replaces any existing status. Use [`Self::clear_user_status`] to remove
    /// it.
    pub async fn set_user_status(&self, status: UserStatus) -> Result<(), ClientError> {
        self.inner.account().set_status(status.emoji, status.text).await?;
        Ok(())
    }

    /// Clear the current user's status (MSC4426).
    ///
    /// Deletes both `m.status` and `m.call` concurrently. Clearing `m.status`
    /// alone would let `m.call` immediately reappear if the user were in a
    /// call.
    pub async fn clear_user_status(&self) -> Result<(), ClientError> {
        let account = self.inner.account();
        let (status_res, call_res) = tokio::join!(account.clear_status(), account.clear_call());
        status_res?;
        call_res?;
        Ok(())
    }

    /// Enable or disable automatic mirroring of this device's MatrixRTC
    /// participation into the MSC4426 `m.call` profile field.
    pub fn enable_automatic_call_status(&self, enabled: bool) {
        self.inner.enable_automatic_call_status(enabled);
    }
}

impl Client {
    fn process_session_change(&self, session_change: SessionChange) {
        if let Some(delegate_data) = self.delegate_data.get() {
            debug!("Applying session change: {session_change:?}");
            let delegate = delegate_data.delegate.clone();
            get_runtime_handle().spawn_blocking(move || match session_change {
                SessionChange::UnknownToken(unknown_token) => {
                    delegate.did_receive_auth_error(unknown_token.soft_logout);
                }
                SessionChange::TokensRefreshed => {}
            });
        } else {
            debug!(
                "No client delegate found, session change couldn't be applied: {session_change:?}"
            );
        }
    }

    fn retrieve_session(
        session_delegate: Arc<dyn ClientSessionDelegate>,
        user_id: &UserId,
    ) -> anyhow::Result<SessionTokens> {
        Ok(session_delegate.retrieve_session_from_keychain(user_id.to_string())?.into_tokens())
    }

    fn session_inner(client: matrix_sdk::Client) -> Result<Session, ClientError> {
        let auth_api = client.auth_api().context("Missing authentication API")?;

        let homeserver_url = client.homeserver().into();
        let sliding_sync_version = client.sliding_sync_version();

        Session::new(auth_api, homeserver_url, sliding_sync_version.into())
    }

    fn save_session(
        session_delegate: Arc<dyn ClientSessionDelegate>,
        client: matrix_sdk::Client,
    ) -> anyhow::Result<()> {
        let session = Self::session_inner(client)?;
        session_delegate.save_session_in_keychain(session);
        Ok(())
    }
}

/// Configure how many rooms will be restored when restoring the session with
/// [`Client::restore_session_with`].
///
/// Please, see the documentation of [`matrix_sdk::store::RoomLoadSettings`] to
/// learn more.
#[derive(uniffi::Enum)]
pub enum RoomLoadSettings {
    /// Load all rooms from the `StateStore` into the in-memory state store
    /// `BaseStateStore`.
    All,

    /// Load a single room from the `StateStore` into the in-memory state store
    /// `BaseStateStore`.
    ///
    /// Please, be careful with this option. Read the documentation of
    /// [`RoomLoadSettings`].
    One { room_id: String },
}

impl TryInto<SdkRoomLoadSettings> for RoomLoadSettings {
    type Error = String;

    fn try_into(self) -> Result<SdkRoomLoadSettings, Self::Error> {
        Ok(match self {
            Self::All => SdkRoomLoadSettings::All,
            Self::One { room_id } => {
                SdkRoomLoadSettings::One(RoomId::parse(room_id).map_err(|error| error.to_string())?)
            }
        })
    }
}

#[derive(uniffi::Record)]
pub struct NotificationPowerLevels {
    pub room: i32,
}

impl From<NotificationPowerLevels> for ruma::power_levels::NotificationPowerLevels {
    fn from(value: NotificationPowerLevels) -> Self {
        let mut notification_power_levels = Self::new();
        notification_power_levels.room = value.room.into();
        notification_power_levels
    }
}

#[derive(uniffi::Record)]
pub struct PowerLevels {
    pub users_default: Option<i32>,
    pub events_default: Option<i32>,
    pub state_default: Option<i32>,
    pub ban: Option<i32>,
    pub kick: Option<i32>,
    pub redact: Option<i32>,
    pub invite: Option<i32>,
    pub notifications: Option<NotificationPowerLevels>,
    pub users: HashMap<String, i32>,
    pub events: HashMap<String, i32>,
}

impl From<PowerLevels> for RoomPowerLevelsContentOverride {
    fn from(value: PowerLevels) -> Self {
        let mut power_levels = RoomPowerLevelsContentOverride::default();
        power_levels.users_default = value.users_default.map(Into::into);
        power_levels.state_default = value.state_default.map(Into::into);
        power_levels.events_default = value.events_default.map(Into::into);
        power_levels.ban = value.ban.map(Into::into);
        power_levels.kick = value.kick.map(Into::into);
        power_levels.redact = value.redact.map(Into::into);
        power_levels.invite = value.invite.map(Into::into);
        power_levels.notifications = value.notifications.map(Into::into).unwrap_or_default();
        power_levels.users = value
            .users
            .iter()
            .filter_map(|(user_id, power_level)| match UserId::parse(user_id) {
                Ok(id) => Some((id, (*power_level).into())),
                Err(e) => {
                    error!(user_id, "Skipping invalid user ID, error: {e}");
                    None
                }
            })
            .collect();
        power_levels.events = value
            .events
            .iter()
            .map(|(event_type, power_level)| {
                let event_type: ruma::events::TimelineEventType = event_type.as_str().into();
                (event_type, (*power_level).into())
            })
            .collect();
        power_levels
    }
}

#[derive(uniffi::Record)]
pub struct CreateRoomParameters {
    pub name: Option<String>,
    #[uniffi(default = None)]
    pub topic: Option<String>,
    pub is_encrypted: bool,
    #[uniffi(default = false)]
    pub is_direct: bool,
    pub visibility: RoomVisibility,
    pub preset: RoomPreset,
    #[uniffi(default = None)]
    pub invite: Option<Vec<String>>,
    #[uniffi(default = None)]
    pub avatar: Option<String>,
    #[uniffi(default = None)]
    pub power_level_content_override: Option<PowerLevels>,
    #[uniffi(default = None)]
    pub join_rule_override: Option<JoinRule>,
    #[uniffi(default = None)]
    pub history_visibility_override: Option<RoomHistoryVisibility>,
    #[uniffi(default = None)]
    pub canonical_alias: Option<String>,
    #[uniffi(default = false)]
    pub is_space: bool,
}

impl TryFrom<CreateRoomParameters> for create_room::v3::Request {
    type Error = ClientError;

    fn try_from(value: CreateRoomParameters) -> Result<create_room::v3::Request, Self::Error> {
        let mut request = create_room::v3::Request::new();
        request.name = value.name;
        request.topic = value.topic;
        request.is_direct = value.is_direct;
        request.visibility = value.visibility.into();
        request.preset = Some(value.preset.into());
        request.room_alias_name = value.canonical_alias;
        request.invite = match value.invite {
            Some(invite) => invite
                .iter()
                .filter_map(|user_id| match UserId::parse(user_id) {
                    Ok(id) => Some(id),
                    Err(e) => {
                        error!(user_id, "Skipping invalid user ID, error: {e}");
                        None
                    }
                })
                .collect(),
            None => vec![],
        };

        let mut initial_state: Vec<Raw<AnyInitialStateEvent>> = vec![];

        if value.is_encrypted {
            let content =
                RoomEncryptionEventContent::new(EventEncryptionAlgorithm::MegolmV1AesSha2);
            initial_state.push(InitialStateEvent::with_empty_state_key(content).to_raw_any());
        }

        if let Some(url) = value.avatar {
            let mut content = RoomAvatarEventContent::new();
            content.url = Some(url.into());
            initial_state.push(InitialStateEvent::with_empty_state_key(content).to_raw_any());
        }

        if let Some(join_rule_override) = value.join_rule_override {
            let content = RoomJoinRulesEventContent::new(join_rule_override.try_into()?);
            initial_state.push(InitialStateEvent::with_empty_state_key(content).to_raw_any());
        }

        if let Some(history_visibility_override) = value.history_visibility_override {
            let content =
                RoomHistoryVisibilityEventContent::new(history_visibility_override.try_into()?);
            initial_state.push(InitialStateEvent::with_empty_state_key(content).to_raw_any());
        }

        request.initial_state = initial_state;

        if value.is_space {
            let mut creation_content = CreationContent::new();
            creation_content.room_type = Some(RoomType::Space);
            request.creation_content = Some(Raw::new(&creation_content)?);
        }

        if let Some(power_levels) = value.power_level_content_override {
            match Raw::<RoomPowerLevelsContentOverride>::new(&power_levels.into()) {
                Ok(power_levels) => {
                    request.power_level_content_override = Some(power_levels);
                }
                Err(e) => {
                    return Err(ClientError::Generic {
                        msg: format!("Failed to serialize power levels, error: {e}"),
                        details: Some(format!("{e:?}")),
                    });
                }
            }
        }

        Ok(request)
    }
}

#[derive(uniffi::Enum)]
pub enum RoomVisibility {
    /// Indicates that the room will be shown in the published room list.
    Public,

    /// Indicates that the room will not be shown in the published room list.
    Private,

    /// A custom value that's not present in the spec.
    Custom { value: String },
}

impl From<RoomVisibility> for Visibility {
    fn from(value: RoomVisibility) -> Self {
        match value {
            RoomVisibility::Public => Self::Public,
            RoomVisibility::Private => Self::Private,
            RoomVisibility::Custom { value } => value.as_str().into(),
        }
    }
}

impl From<Visibility> for RoomVisibility {
    fn from(value: Visibility) -> Self {
        match value {
            Visibility::Public => Self::Public,
            Visibility::Private => Self::Private,
            _ => Self::Custom { value: value.as_str().to_owned() },
        }
    }
}

#[derive(uniffi::Enum)]
#[allow(clippy::enum_variant_names)]
pub enum RoomPreset {
    /// `join_rules` is set to `invite` and `history_visibility` is set to
    /// `shared`.
    PrivateChat,

    /// `join_rules` is set to `public` and `history_visibility` is set to
    /// `shared`.
    PublicChat,

    /// Same as `PrivateChat`, but all initial invitees get the same power level
    /// as the creator.
    TrustedPrivateChat,
}

impl From<RoomPreset> for create_room::v3::RoomPreset {
    fn from(value: RoomPreset) -> Self {
        match value {
            RoomPreset::PrivateChat => Self::PrivateChat,
            RoomPreset::PublicChat => Self::PublicChat,
            RoomPreset::TrustedPrivateChat => Self::TrustedPrivateChat,
        }
    }
}

#[derive(uniffi::Record)]
pub struct Session {
    // Same fields as the Session type in matrix-sdk, just simpler types
    /// The access token used for this session.
    pub access_token: String,
    /// The token used for [refreshing the access token], if any.
    ///
    /// [refreshing the access token]: https://spec.matrix.org/v1.3/client-server-api/#refreshing-access-tokens
    pub refresh_token: Option<String>,
    /// The user the access token was issued for.
    pub user_id: String,
    /// The ID of the client device.
    pub device_id: String,

    // FFI-only fields (for now)
    /// The URL for the homeserver used for this session.
    pub homeserver_url: String,
    /// Additional data for this session if OpenID Connect was used for
    /// authentication.
    pub oauth_data: Option<String>,
    /// The sliding sync version used for this session.
    pub sliding_sync_version: SlidingSyncVersion,
}

impl Session {
    fn new(
        auth_api: AuthApi,
        homeserver_url: String,
        sliding_sync_version: SlidingSyncVersion,
    ) -> Result<Session, ClientError> {
        match auth_api {
            // Build the session from the regular Matrix Auth Session.
            AuthApi::Matrix(a) => {
                let matrix_sdk::authentication::matrix::MatrixSession {
                    meta: matrix_sdk::SessionMeta { user_id, device_id },
                    tokens: matrix_sdk::SessionTokens { access_token, refresh_token },
                } = a.session().context("Missing session")?;

                Ok(Session {
                    access_token,
                    refresh_token,
                    user_id: user_id.to_string(),
                    device_id: device_id.to_string(),
                    homeserver_url,
                    oauth_data: None,
                    sliding_sync_version,
                })
            }
            // Build the session from the OAuth UserSession.
            AuthApi::OAuth(api) => {
                let matrix_sdk::authentication::oauth::UserSession {
                    meta: matrix_sdk::SessionMeta { user_id, device_id },
                    tokens: matrix_sdk::SessionTokens { access_token, refresh_token },
                } = api.user_session().context("Missing session")?;
                let client_id = api.client_id().context("OAuth client ID is missing.")?.clone();
                let oauth_data = OAuthSessionData { client_id };

                let oauth_data_string = serde_json::to_string(&oauth_data).ok();
                Ok(Session {
                    access_token,
                    refresh_token,
                    user_id: user_id.to_string(),
                    device_id: device_id.to_string(),
                    homeserver_url,
                    oauth_data: oauth_data_string,
                    sliding_sync_version,
                })
            }
            _ => Err(anyhow!("Unknown authentication API").into()),
        }
    }

    fn into_tokens(self) -> matrix_sdk::SessionTokens {
        SessionTokens { access_token: self.access_token, refresh_token: self.refresh_token }
    }
}

impl TryFrom<Session> for AuthSession {
    type Error = ClientError;
    fn try_from(value: Session) -> Result<Self, Self::Error> {
        let Session {
            access_token,
            refresh_token,
            user_id,
            device_id,
            homeserver_url: _,
            oauth_data: oauth_data_string,
            sliding_sync_version: _,
        } = value;

        if let Some(oauth_data_string) = oauth_data_string {
            // Create an OAuth Session.
            let oauth_data = serde_json::from_str::<OAuthSessionData>(&oauth_data_string)?;

            let user_session = matrix_sdk::authentication::oauth::UserSession {
                meta: matrix_sdk::SessionMeta {
                    user_id: user_id.try_into()?,
                    device_id: device_id.into(),
                },
                tokens: matrix_sdk::SessionTokens { access_token, refresh_token },
            };

            let session = OAuthSession { client_id: oauth_data.client_id, user: user_session };

            Ok(AuthSession::OAuth(session.into()))
        } else {
            // Create a regular Matrix Session.
            let session = matrix_sdk::authentication::matrix::MatrixSession {
                meta: matrix_sdk::SessionMeta {
                    user_id: user_id.try_into()?,
                    device_id: device_id.into(),
                },
                tokens: matrix_sdk::SessionTokens { access_token, refresh_token },
            };

            Ok(AuthSession::Matrix(session))
        }
    }
}

/// Represents a client registration against an OAuth authentication issuer.
#[derive(Serialize, Deserialize)]
pub(crate) struct OAuthSessionData {
    client_id: ClientId,
}

#[derive(uniffi::Enum)]
pub enum AccountManagementAction {
    Profile,
    DevicesList,
    DeviceView { device_id: String },
    DeviceDelete { device_id: String },
    AccountDeactivate,
    CrossSigningReset,
}

impl<'a> From<&'a AccountManagementAction> for AccountManagementActionData<'a> {
    fn from(value: &'a AccountManagementAction) -> Self {
        match value {
            AccountManagementAction::Profile => Self::Profile,
            AccountManagementAction::DevicesList => Self::DevicesList,
            AccountManagementAction::DeviceView { device_id } => {
                Self::DeviceView(DeviceViewData::new(device_id.as_str().into()))
            }
            AccountManagementAction::DeviceDelete { device_id } => {
                Self::DeviceDelete(DeviceDeleteData::new(device_id.as_str().into()))
            }
            AccountManagementAction::AccountDeactivate => Self::AccountDeactivate,
            AccountManagementAction::CrossSigningReset => Self::CrossSigningReset,
        }
    }
}

#[matrix_sdk_ffi_macros::export]
fn gen_transaction_id() -> String {
    TransactionId::new().to_string()
}

/// A file handle that takes ownership of a media file on disk. When the handle
/// is dropped, the file will be removed from the disk.
#[derive(uniffi::Object)]
pub struct MediaFileHandle {
    #[cfg(not(target_family = "wasm"))]
    inner: std::sync::RwLock<Option<SdkMediaFileHandle>>,
}

impl MediaFileHandle {
    #[cfg(not(target_family = "wasm"))]
    fn new(handle: SdkMediaFileHandle) -> Self {
        Self { inner: std::sync::RwLock::new(Some(handle)) }
    }
}

#[matrix_sdk_ffi_macros::export]
impl MediaFileHandle {
    /// Get the media file's path.
    pub fn path(&self) -> Result<String, ClientError> {
        #[cfg(not(target_family = "wasm"))]
        return Ok(self
            .inner
            .read()
            .unwrap()
            .as_ref()
            .context("MediaFileHandle must not be used after calling persist")?
            .path()
            .to_str()
            .unwrap()
            .to_owned());
        #[cfg(target_family = "wasm")]
        Err(ClientError::Generic {
            msg: "MediaFileHandle.path() is not supported on WASM targets".to_string(),
            details: None,
        })
    }

    pub fn persist(&self, path: String) -> Result<bool, ClientError> {
        #[cfg(not(target_family = "wasm"))]
        {
            let mut guard = self.inner.write().unwrap();
            Ok(
                match guard
                    .take()
                    .context("MediaFileHandle was already persisted")?
                    .persist(path.as_ref())
                {
                    Ok(_) => true,
                    Err(e) => {
                        *guard = Some(e.file);
                        false
                    }
                },
            )
        }
        #[cfg(target_family = "wasm")]
        Err(ClientError::Generic {
            msg: "MediaFileHandle.persist() is not supported on WASM targets".to_string(),
            details: None,
        })
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum SlidingSyncVersion {
    None,
    Unstable,
    Stable,
}

impl From<SdkSlidingSyncVersion> for SlidingSyncVersion {
    fn from(value: SdkSlidingSyncVersion) -> Self {
        match value {
            SdkSlidingSyncVersion::None => Self::None,
            SdkSlidingSyncVersion::Unstable => Self::Unstable,
            SdkSlidingSyncVersion::Stable => Self::Stable,
        }
    }
}

impl TryFrom<SlidingSyncVersion> for SdkSlidingSyncVersion {
    type Error = ClientError;

    fn try_from(value: SlidingSyncVersion) -> Result<Self, Self::Error> {
        Ok(match value {
            SlidingSyncVersion::None => Self::None,
            SlidingSyncVersion::Unstable => Self::Unstable,
            SlidingSyncVersion::Stable => Self::Stable,
        })
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum OAuthPrompt {
    /// The Authorization Server should prompt the End-User to create a user
    /// account.
    ///
    /// Defined in
    /// [Initiating User Registration via OpenID Connect](https://openid.net/specs/openid-connect-prompt-create-1_0.html).
    Create,

    /// The Authorization Server should prompt the End-User for
    /// reauthentication.
    Login,

    /// The Authorization Server should prompt the End-User for consent before
    /// returning information to the Client.
    Consent,

    /// An unknown value.
    Unknown { value: String },
}

impl From<RumaOAuthPrompt> for OAuthPrompt {
    fn from(value: RumaOAuthPrompt) -> Self {
        match value {
            RumaOAuthPrompt::Create => Self::Create,
            value => match value.as_str() {
                "consent" => Self::Consent,
                "login" => Self::Login,
                _ => Self::Unknown { value: value.to_string() },
            },
        }
    }
}

impl From<OAuthPrompt> for RumaOAuthPrompt {
    fn from(value: OAuthPrompt) -> Self {
        match value {
            OAuthPrompt::Create => Self::Create,
            OAuthPrompt::Consent => Self::from("consent"),
            OAuthPrompt::Login => Self::from("login"),
            OAuthPrompt::Unknown { value } => value.into(),
        }
    }
}

/// The rule used for users wishing to join this room.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum JoinRule {
    /// Anyone can join the room without any prior action.
    Public,

    /// A user who wishes to join the room must first receive an invite to the
    /// room from someone already inside of the room.
    Invite,

    /// Users can join the room if they are invited, or they can request an
    /// invite to the room.
    ///
    /// They can be allowed (invited) or denied (kicked/banned) access.
    Knock,

    /// Reserved but not yet implemented by the Matrix specification.
    Private,

    /// Users can join the room if they are invited, or if they meet any of the
    /// conditions described in a set of [`AllowRule`]s.
    Restricted { rules: Vec<AllowRule> },

    /// Users can join the room if they are invited, or if they meet any of the
    /// conditions described in a set of [`AllowRule`]s, or they can request an
    /// invite to the room.
    KnockRestricted { rules: Vec<AllowRule> },

    /// A custom join rule, up for interpretation by the consumer.
    Custom {
        /// The string representation for this custom rule.
        repr: String,
    },
}

/// An allow rule which defines a condition that allows joining a room.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum AllowRule {
    /// Only a member of the `room_id` Room can join the one this rule is used
    /// in.
    RoomMembership { room_id: String },

    /// A custom allow rule implementation, containing its JSON representation
    /// as a `String`.
    Custom { json: String },
}

impl TryFrom<JoinRule> for RumaJoinRule {
    type Error = ClientError;

    fn try_from(value: JoinRule) -> Result<Self, Self::Error> {
        match value {
            JoinRule::Public => Ok(Self::Public),
            JoinRule::Invite => Ok(Self::Invite),
            JoinRule::Knock => Ok(Self::Knock),
            JoinRule::Private => Ok(Self::Private),
            JoinRule::Restricted { rules } => {
                let rules = ruma_allow_rules_from_ffi(rules)?;
                Ok(Self::Restricted(ruma::events::room::join_rules::Restricted::new(rules)))
            }
            JoinRule::KnockRestricted { rules } => {
                let rules = ruma_allow_rules_from_ffi(rules)?;
                Ok(Self::KnockRestricted(ruma::events::room::join_rules::Restricted::new(rules)))
            }
            JoinRule::Custom { repr } => Ok(serde_json::from_str(&repr)?),
        }
    }
}

fn ruma_allow_rules_from_ffi(value: Vec<AllowRule>) -> Result<Vec<RumaAllowRule>, ClientError> {
    value.into_iter().map(TryInto::try_into).collect()
}

impl TryFrom<AllowRule> for RumaAllowRule {
    type Error = ClientError;

    fn try_from(value: AllowRule) -> Result<Self, Self::Error> {
        match value {
            AllowRule::RoomMembership { room_id } => {
                let room_id = RoomId::parse(room_id)?;
                Ok(Self::RoomMembership(ruma::room::RoomMembership::new(room_id)))
            }
            AllowRule::Custom { json } => Ok(serde_json::from_str(&json)?),
        }
    }
}

impl TryFrom<RumaJoinRule> for JoinRule {
    type Error = String;
    fn try_from(value: RumaJoinRule) -> Result<Self, Self::Error> {
        match value {
            RumaJoinRule::Knock => Ok(JoinRule::Knock),
            RumaJoinRule::Public => Ok(JoinRule::Public),
            RumaJoinRule::Private => Ok(JoinRule::Private),
            RumaJoinRule::KnockRestricted(restricted) => {
                let rules = restricted.allow.into_iter().map(TryInto::try_into).collect::<Result<
                    Vec<_>,
                    Self::Error,
                >>(
                )?;
                Ok(JoinRule::KnockRestricted { rules })
            }
            RumaJoinRule::Restricted(restricted) => {
                let rules = restricted.allow.into_iter().map(TryInto::try_into).collect::<Result<
                    Vec<_>,
                    Self::Error,
                >>(
                )?;
                Ok(JoinRule::Restricted { rules })
            }
            RumaJoinRule::Invite => Ok(JoinRule::Invite),
            RumaJoinRule::_Custom(_) => Ok(JoinRule::Custom { repr: value.as_str().to_owned() }),
            _ => Err(format!("Unknown JoinRule: {value:?}")),
        }
    }
}

impl TryFrom<RumaAllowRule> for AllowRule {
    type Error = String;
    fn try_from(value: RumaAllowRule) -> Result<Self, Self::Error> {
        match value {
            RumaAllowRule::RoomMembership(membership) => {
                Ok(AllowRule::RoomMembership { room_id: membership.room_id.to_string() })
            }
            RumaAllowRule::_Custom(repr) => {
                let json = serde_json::to_string(&repr)
                    .map_err(|e| format!("Couldn't serialize custom AllowRule: {e:?}"))?;
                Ok(Self::Custom { json })
            }
            _ => Err(format!("Invalid AllowRule: {value:?}")),
        }
    }
}

/// Information about a MatrixRTC transport advertised by the homeserver.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum RtcTransport {
    /// A LiveKit RTC transport with the `m.livekit` type, as defined in the
    /// merged state of MSC4195.
    LiveKit {
        /// The WebSocket URL of the LiveKit SFU.
        url: String,

        /// The URL of the LiveKit JWT service.
        ///
        /// Deprecated in favor of `url`. Should only be used when backwards
        /// compatibility with older versions of MSC4195 is required.
        service_url: Option<String>,
    },

    /// A LiveKit RTC transport with the legacy `livekit` type, used by
    /// implementations of earlier versions of MSC4195.
    LegacyLiveKit {
        /// The WebSocket URL of the LiveKit SFU.
        url: Option<String>,

        /// The URL of the LiveKit JWT service.
        service_url: Option<String>,
    },

    /// A transport type the SDK doesn't know about, up for interpretation by
    /// the consumer.
    Custom {
        /// The value of the `type` field of the transport.
        transport_type: String,

        /// The remaining transport data, as a serialized JSON object. It
        /// doesn't contain the `type` field.
        data: String,
    },
}

impl From<&RumaRtcTransport> for RtcTransport {
    // `LegacyLiveKit` and `service_url` are deprecated, but still exposed for
    // backwards compatibility.
    #[allow(deprecated)]
    fn from(value: &RumaRtcTransport) -> Self {
        match value {
            RumaRtcTransport::LiveKit(info) => {
                Self::LiveKit { url: info.url.clone(), service_url: info.service_url.clone() }
            }
            RumaRtcTransport::LegacyLiveKit(info) => {
                Self::LegacyLiveKit { url: info.url.clone(), service_url: info.service_url.clone() }
            }
            _ => Self::Custom {
                transport_type: value.transport_type().to_owned(),
                // A `JsonObject` always serializes successfully.
                data: serde_json::to_string(&value.data()).unwrap_or_else(|_| "{}".to_owned()),
            },
        }
    }
}

/// Contains the disk size of the different stores, if known. It won't be
/// available for in-memory stores.
#[derive(Debug, Clone, uniffi::Record)]
pub struct StoreSizes {
    /// The size of the CryptoStore.
    crypto_store: Option<u64>,
    /// The size of the StateStore.
    state_store: Option<u64>,
    /// The size of the EventCacheStore.
    event_cache_store: Option<u64>,
    /// The size of the MediaStore.
    media_store: Option<u64>,
    /// The size of the search index.
    search_index: Option<u64>,
}

impl From<matrix_sdk::StoreSizes> for StoreSizes {
    fn from(value: matrix_sdk::StoreSizes) -> Self {
        Self {
            crypto_store: value.crypto_store.map(|v| v as u64),
            state_store: value.state_store.map(|v| v as u64),
            event_cache_store: value.event_cache_store.map(|v| v as u64),
            media_store: value.media_store.map(|v| v as u64),
            search_index: value.search_index.map(|v| v as u64),
        }
    }
}

#[derive(uniffi::Object)]
pub struct HomeserverCapabilities {
    inner: matrix_sdk::HomeserverCapabilities,
}

impl HomeserverCapabilities {
    pub(crate) fn new(capabilities: matrix_sdk::HomeserverCapabilities) -> Self {
        Self { inner: capabilities }
    }
}

#[matrix_sdk_ffi_macros::export]
impl HomeserverCapabilities {
    pub async fn refresh(&self) -> Result<(), ClientError> {
        Ok(self.inner.refresh().await?)
    }

    pub async fn can_change_password(&self) -> Result<bool, ClientError> {
        Ok(self.inner.can_change_password().await?)
    }

    pub async fn can_change_displayname(&self) -> Result<bool, ClientError> {
        Ok(self.inner.can_change_displayname().await?)
    }

    pub async fn can_change_avatar(&self) -> Result<bool, ClientError> {
        Ok(self.inner.can_change_avatar().await?)
    }

    pub async fn can_change_thirdparty_ids(&self) -> Result<bool, ClientError> {
        Ok(self.inner.can_change_thirdparty_ids().await?)
    }

    pub async fn can_get_login_token(&self) -> Result<bool, ClientError> {
        Ok(self.inner.can_get_login_token().await?)
    }

    pub async fn extended_profile_fields(&self) -> Result<ExtendedProfileFields, ClientError> {
        let profile_fields = self.inner.extended_profile_fields().await?;
        Ok(ExtendedProfileFields {
            enabled: profile_fields.enabled,
            allowed: profile_fields
                .allowed
                .unwrap_or_default()
                .iter()
                .map(ToString::to_string)
                .collect(),
            disallowed: profile_fields
                .disallowed
                .unwrap_or_default()
                .iter()
                .map(ToString::to_string)
                .collect(),
        })
    }

    pub async fn forgets_room_when_leaving(&self) -> Result<bool, ClientError> {
        Ok(self.inner.forgets_room_when_leaving().await?)
    }
}

#[derive(uniffi::Record)]
pub struct ExtendedProfileFields {
    pub enabled: bool,
    pub allowed: Vec<String>,
    pub disallowed: Vec<String>,
}

/// Deprecated methods of [`Client`], in their own module so that UniFFI can use
/// them without allowing deprecated items in the whole `client` module.
mod deprecated {
    // Allow UniFFI to use methods marked as `#[deprecated]`.
    #![allow(deprecated)]

    use super::{Client, ClientError};

    #[matrix_sdk_ffi_macros::export]
    impl Client {
        /// Checks if this client can grant a login to a new client by
        /// generating a QR code.
        ///
        /// This is only meant for an existing client that is logged in,
        /// despite its name. It is equivalent to checking whether
        /// [`Client::check_qr_grant_login_support()`] returns
        /// `QrCodeLoginSupport::ScanAndGenerate`.
        #[deprecated = "Use `Client::check_qr_grant_login_support()` or \
                        `Client::check_qr_login_support()` instead"]
        pub async fn is_login_with_qr_code_supported(&self) -> Result<bool, ClientError> {
            Ok(self.check_qr_grant_login_support().await?.can_generate())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ruma::{
        ServerName,
        api::client::{
            room::{Visibility, create_room},
            rtc::LiveKitRtcTransport,
        },
        authentication::TokenType,
        events::StateEventType,
        room::RoomType,
    };

    use crate::{
        client::{CreateRoomParameters, JoinRule, OpenIdToken, RoomPreset, RoomVisibility},
        room::RoomHistoryVisibility,
    };

    #[test]
    fn test_create_room_parameters_mapping() {
        let params = CreateRoomParameters {
            name: Some("A room".to_owned()),
            topic: Some("A topic".to_owned()),
            is_encrypted: true,
            is_direct: true,
            visibility: RoomVisibility::Public,
            preset: RoomPreset::PublicChat,
            invite: Some(vec!["@user:example.com".to_owned()]),
            avatar: Some("http://example.com/avatar.jpg".to_owned()),
            power_level_content_override: None,
            join_rule_override: Some(JoinRule::Knock),
            history_visibility_override: Some(RoomHistoryVisibility::Shared),
            canonical_alias: Some("#a-room:example.com".to_owned()),
            is_space: true,
        };

        let request: create_room::v3::Request =
            params.try_into().expect("CreateRoomParameters couldn't be transformed into a Request");
        let initial_state = request
            .initial_state
            .iter()
            .map(|raw| raw.deserialize().expect("Initial state event failed to deserialize"))
            .collect::<Vec<_>>();

        assert_eq!(request.name, Some("A room".to_owned()));
        assert_eq!(request.topic, Some("A topic".to_owned()));
        assert!(initial_state.iter().any(|e| e.event_type() == StateEventType::RoomEncryption));
        assert!(request.is_direct);
        assert_eq!(request.visibility, Visibility::Public);
        assert_eq!(request.preset, Some(create_room::v3::RoomPreset::PublicChat));
        assert_eq!(request.invite.len(), 1);
        assert!(initial_state.iter().any(|e| e.event_type() == StateEventType::RoomAvatar));
        assert!(initial_state.iter().any(|e| e.event_type() == StateEventType::RoomJoinRules));
        assert!(
            initial_state.iter().any(|e| e.event_type() == StateEventType::RoomHistoryVisibility)
        );
        assert_eq!(request.room_alias_name, Some("#a-room:example.com".to_owned()));

        let room_type = request
            .creation_content
            .expect("Creation content is missing")
            .deserialize()
            .expect("Creation content can't be deserialized")
            .room_type;
        assert_eq!(room_type, Some(RoomType::Space));
    }

    #[test]
    fn test_openid_token_mapping() {
        let response = ruma::api::client::account::request_openid_token::v3::Response::new(
            "open-id-token".to_owned(),
            TokenType::Bearer,
            ServerName::parse("example.com").expect("valid server name"),
            Duration::from_secs(3_600),
        );

        let token: OpenIdToken = response.into();

        assert_eq!(token.access_token, "open-id-token");
        assert_eq!(token.token_type, "Bearer");
        assert_eq!(token.matrix_server_name, "example.com");
        assert_eq!(token.expires_in_seconds, 3_600);
    }

    /// Dropping an FFI [`Client`] on a non-tokio thread must not panic.
    ///
    /// Regression test: `Client.inner` is wrapped in [`AsyncRuntimeDropped`]
    /// precisely because dropping a sqlite-backed [`MatrixClient`] outside a
    /// tokio runtime context causes `SyncWrapper<rusqlite::Connection>::drop`
    /// to call `tokio::task::spawn_blocking`, which panics and triggers
    /// SIGABRT. This test guards against accidentally removing that wrapper.
    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn client_drop_on_non_tokio_thread_does_not_panic() {
        use std::time::Duration;

        use matrix_sdk::{Client, config::RequestConfig};
        use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;
        use tempfile::tempdir;

        let dir = tempdir().unwrap();

        // SingleProcess lock avoids the session-delegate requirement in
        // `Client::new`, keeping the test self-contained.
        let sdk_client = Client::builder()
            .homeserver_url("https://example.com")
            .request_config(RequestConfig::new().disable_retry())
            .sqlite_store(dir.path(), None)
            .cross_process_store_config(CrossProcessLockConfig::SingleProcess)
            .build()
            .await
            .unwrap();

        // Allow background init tasks to complete; after this the only strong
        // reference to `ClientInner` is the local `sdk_client` variable.
        tokio::time::sleep(Duration::from_secs(1)).await;

        let ffi_client = super::Client::new(sdk_client.clone(), None, None, None).await.unwrap();

        // Dropping `sdk_client` leaves `ffi_client` as the sole Arc holder of
        // `ClientInner` — mirroring what happens when the last JS reference to
        // a Client is garbage-collected on the Hermes JS thread.
        drop(sdk_client);

        // Simulate Hermes GC on the JS thread (a non-tokio thread). Without
        // `AsyncRuntimeDropped` wrapping `Client.inner` this SIGABRT.
        std::thread::spawn(move || drop(ffi_client))
            .join()
            .expect("Client::drop panicked on a non-tokio thread");
    }

    /// The event handlers registered by `Client::new` must not keep the
    /// session verification controller alive: the controller holds the SDK
    /// client, which owns the event handlers, so that would be a reference
    /// cycle, and the SDK client would never be dropped.
    #[tokio::test]
    async fn test_event_handlers_dont_keep_the_session_verification_controller_alive() {
        use std::sync::Arc;

        use matrix_sdk::{Client, config::RequestConfig};
        use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;

        let sdk_client = Client::builder()
            .homeserver_url("https://example.com")
            .request_config(RequestConfig::new().disable_retry())
            .cross_process_store_config(CrossProcessLockConfig::SingleProcess)
            .build()
            .await
            .unwrap();

        let ffi_client = super::Client::new(sdk_client.clone(), None, None, None).await.unwrap();
        let controller_cache = Arc::downgrade(&ffi_client.session_verification_controller);

        drop(ffi_client);

        // The SDK client is still alive, and so are its event handlers, but
        // they don't keep the controller cache alive anymore.
        assert!(
            controller_cache.upgrade().is_none(),
            "the event handlers should only hold a weak reference to the controller"
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_clear_caches_deletes_the_store_files() {
        use matrix_sdk::{Client, config::RequestConfig};
        use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;
        use tempfile::tempdir;

        let data_dir = tempdir().unwrap();
        let cache_dir = tempdir().unwrap();

        let sdk_client = Client::builder()
            .homeserver_url("https://example.com")
            .request_config(RequestConfig::new().disable_retry())
            .sqlite_store_with_cache_path(data_dir.path(), cache_dir.path(), None)
            .cross_process_store_config(CrossProcessLockConfig::SingleProcess)
            .build()
            .await
            .unwrap();
        let client = super::Client::new(
            sdk_client,
            None,
            Some(data_dir.path().to_owned()),
            Some(cache_dir.path().to_owned()),
        )
        .await
        .unwrap();

        let crypto_store = data_dir.path().join("matrix-sdk-crypto.sqlite3");
        let store_files = [
            data_dir.path().join("matrix-sdk-state.sqlite3"),
            cache_dir.path().join("matrix-sdk-event-cache.sqlite3"),
            cache_dir.path().join("matrix-sdk-media.sqlite3"),
        ];
        assert!(crypto_store.exists());
        for path in &store_files {
            assert!(path.exists(), "{} doesn't exist", path.display());
        }

        client.clear_caches(None).await.unwrap();

        assert!(crypto_store.exists());
        for path in &store_files {
            for suffix in ["", "-wal", "-shm"] {
                let path = format!("{}{suffix}", path.display());
                assert!(!std::path::Path::new(&path).exists(), "{path} wasn't removed");
            }
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_set_content_scanner_sets_media_fetcher() {
        let client = crate::client_builder::ClientBuilder::new()
            .homeserver_url("https://example.com".to_owned())
            .build()
            .await
            .expect("build client");

        // No content scanner set, the media fetcher is the default one
        assert!(client.content_scanner().await.is_none());
        assert_eq!(format!("{:?}", client.inner.get_media_fetcher().await), "DefaultMediaFetcher");

        // We set a content scanner instance
        client
            .set_content_scanner(Some(crate::content_scanner::ContentScanner::new(
                "https://scanner_url.com".to_owned(),
            )))
            .await;

        // Content scanner is present, media fetcher is now based on it
        assert!(client.content_scanner().await.is_some());
        assert_eq!(
            format!("{:?}", client.inner.get_media_fetcher().await),
            "ContentScannerMediaFetcher"
        );

        // We remove the content scanner
        client.set_content_scanner(None).await;

        // We're back to the initial state: no content scanner, default fetcher
        assert!(client.content_scanner().await.is_none());
        assert_eq!(format!("{:?}", client.inner.get_media_fetcher().await), "DefaultMediaFetcher");
    }

    #[test]
    fn test_from_profile_tolerates_null_fields() {
        use ruma::profile::{ProfileFieldName, UserProfile as RumaUserProfile};
        use serde_json::Value as JsonValue;

        use super::UserProfile;

        let user_id = ruma::user_id!("@user:example.com");

        // A display name with avatar/status/call explicitly set as `null` JSON
        // values.
        let mut profile = RumaUserProfile::new();
        profile
            .set(ProfileFieldName::DisplayName.as_str().to_owned(), serde_json::json!("Example"));
        profile.set(ProfileFieldName::AvatarUrl.as_str().to_owned(), JsonValue::Null);
        profile.set(ProfileFieldName::Status.as_str().to_owned(), JsonValue::Null);
        profile.set(ProfileFieldName::Call.as_str().to_owned(), JsonValue::Null);

        let converted = UserProfile::from_profile(user_id, &profile)
            .expect("null fields must not abort the profile conversion");

        assert_eq!(converted.display_name.as_deref(), Some("Example"));
        assert!(converted.avatar_url.is_none());
        assert!(converted.status.is_none());
        assert!(converted.call.is_none());
    }

    #[test]
    #[allow(deprecated)]
    fn test_rtc_transport_conversion() {
        use ruma::api::client::rtc::{LegacyLiveKitRtcTransport, RtcTransport as RumaRtcTransport};
        use strass::assert_let;

        use super::RtcTransport;

        let mut transport = LiveKitRtcTransport::new("wss://livekit.example.com".to_owned());
        transport.service_url = Some("https://livekit-jwt.example.com".to_owned());
        let livekit = RumaRtcTransport::LiveKit(transport);
        assert_let!(RtcTransport::LiveKit { url, service_url } = RtcTransport::from(&livekit));
        assert_eq!(url, "wss://livekit.example.com");
        assert_eq!(service_url.as_deref(), Some("https://livekit-jwt.example.com"));

        // The legacy `livekit` transport type keeps its own variant.
        let legacy_livekit =
            RumaRtcTransport::LegacyLiveKit(LegacyLiveKitRtcTransport::with_service_url(
                "https://livekit-jwt.example.com".to_owned(),
            ));
        assert_let!(
            RtcTransport::LegacyLiveKit { url, service_url } = RtcTransport::from(&legacy_livekit)
        );
        assert_eq!(url, None);
        assert_eq!(service_url.as_deref(), Some("https://livekit-jwt.example.com"));

        // A legacy `livekit` transport naming only its SFU url is still legacy.
        let legacy_livekit = RumaRtcTransport::LegacyLiveKit(LegacyLiveKitRtcTransport::new(
            "wss://livekit.example.com".to_owned(),
        ));
        assert_let!(
            RtcTransport::LegacyLiveKit { url, service_url } = RtcTransport::from(&legacy_livekit)
        );
        assert_eq!(url.as_deref(), Some("wss://livekit.example.com"));
        assert_eq!(service_url, None);

        let custom = RumaRtcTransport::new(
            "com.example.custom",
            serde_json::json!({ "endpoint": "https://example.com" }).as_object().unwrap().clone(),
        )
        .unwrap();
        assert_let!(RtcTransport::Custom { transport_type, data } = RtcTransport::from(&custom));
        assert_eq!(transport_type, "com.example.custom");
        assert_eq!(data, r#"{"endpoint":"https://example.com"}"#);
    }

    #[cfg(not(target_family = "wasm"))]
    async fn ffi_client_with_version(
        server: &matrix_sdk::test_utils::mocks::MatrixMockServer,
        version: ruma::api::MatrixVersion,
    ) -> super::Client {
        use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;

        let sdk_client = server
            .client_builder()
            .server_versions(vec![version])
            .on_builder(|builder| {
                builder.cross_process_store_config(CrossProcessLockConfig::SingleProcess)
            })
            .build()
            .await;

        super::Client::new(sdk_client, None, None, None).await.unwrap()
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_is_report_user_api_supported_before_matrix_1_14() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use ruma::api::MatrixVersion;
        use strass::assert_let;

        let server = MatrixMockServer::new().await;
        let client = ffi_client_with_version(&server, MatrixVersion::V1_13).await;

        assert_let!(Ok(supported) = client.is_report_user_api_supported().await);
        assert!(!supported);
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_is_report_user_api_supported_from_matrix_1_14() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use ruma::api::MatrixVersion;
        use strass::assert_let;

        let server = MatrixMockServer::new().await;
        let client = ffi_client_with_version(&server, MatrixVersion::V1_14).await;

        assert_let!(Ok(supported) = client.is_report_user_api_supported().await);
        assert!(supported);
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_report_user() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use ruma::api::MatrixVersion;

        let server = MatrixMockServer::new().await;
        let client = ffi_client_with_version(&server, MatrixVersion::V1_14).await;

        server.mock_report_user().with_reason("spam").ok().expect(1).mount().await;

        client.report_user("@spammer:example.org".to_owned(), "spam".to_owned()).await.unwrap();
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_report_user_with_invalid_user_id() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use ruma::api::MatrixVersion;

        let server = MatrixMockServer::new().await;
        let client = ffi_client_with_version(&server, MatrixVersion::V1_14).await;

        server.mock_report_user().ok().expect(0).mount().await;

        assert!(client.report_user("not a user id".to_owned(), String::new()).await.is_err());
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_get_mutual_rooms() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use ruma::{api::MatrixVersion, owned_room_id, user_id};

        let server = MatrixMockServer::new().await;
        let client = ffi_client_with_version(&server, MatrixVersion::V1_19).await;

        server
            .mock_get_mutual_rooms()
            .match_user_id(user_id!("@alice:example.org"))
            .match_from("from_token")
            .ok(2, vec![owned_room_id!("!a:example.org")], Some("next_batch_token"))
            .expect(1)
            .mount()
            .await;

        let mutual_rooms = client
            .get_mutual_rooms("@alice:example.org".to_owned(), Some("from_token".to_owned()))
            .await
            .unwrap();

        assert_eq!(mutual_rooms.count, 2);
        assert_eq!(mutual_rooms.joined, vec!["!a:example.org".to_owned()]);
        assert_eq!(mutual_rooms.next_batch.as_deref(), Some("next_batch_token"));
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_get_mutual_rooms_with_invalid_user_id() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use ruma::api::MatrixVersion;

        let server = MatrixMockServer::new().await;
        let client = ffi_client_with_version(&server, MatrixVersion::V1_19).await;

        server.mock_get_mutual_rooms().ok(0, vec![], None).expect(0).mount().await;

        assert!(client.get_mutual_rooms("not a user id".to_owned(), None).await.is_err());
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_is_mutual_rooms_api_supported_before_matrix_1_19() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use ruma::api::MatrixVersion;
        use strass::assert_let;

        let server = MatrixMockServer::new().await;
        let client = ffi_client_with_version(&server, MatrixVersion::V1_18).await;

        assert_let!(Ok(supported) = client.is_mutual_rooms_api_supported().await);
        assert!(!supported);
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_is_mutual_rooms_api_supported_from_matrix_1_19() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use ruma::api::MatrixVersion;
        use strass::assert_let;

        let server = MatrixMockServer::new().await;
        let client = ffi_client_with_version(&server, MatrixVersion::V1_19).await;

        assert_let!(Ok(supported) = client.is_mutual_rooms_api_supported().await);
        assert!(supported);
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_is_mutual_rooms_api_supported_with_stable_feature_flag() {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;
        use ruma::api::FeatureFlag;
        use strass::assert_let;

        let server = MatrixMockServer::new().await;
        server
            .mock_versions()
            .with_feature(FeatureFlag::Msc2666Stable.as_str(), true)
            .ok()
            .mount()
            .await;

        let sdk_client = server
            .client_builder()
            .no_server_versions()
            .on_builder(|builder| {
                builder.cross_process_store_config(CrossProcessLockConfig::SingleProcess)
            })
            .build()
            .await;
        let client = super::Client::new(sdk_client, None, None, None).await.unwrap();

        assert_let!(Ok(supported) = client.is_mutual_rooms_api_supported().await);
        assert!(supported);
    }

    /// The notifications of a sync response, by room ID, as reported to a
    /// `NotificationEventListener`.
    #[cfg(not(target_family = "wasm"))]
    type NotificationBatch =
        std::collections::HashMap<String, Vec<crate::notification::NotificationItem>>;

    /// Forwards every batch of notifications it is called with to a channel.
    #[cfg(not(target_family = "wasm"))]
    struct NotificationBatchCollector(tokio::sync::mpsc::UnboundedSender<NotificationBatch>);

    #[cfg(not(target_family = "wasm"))]
    impl NotificationBatchCollector {
        fn new() -> (Box<Self>, tokio::sync::mpsc::UnboundedReceiver<NotificationBatch>) {
            let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
            (Box::new(Self(sender)), receiver)
        }
    }

    #[cfg(not(target_family = "wasm"))]
    impl super::NotificationEventListener for NotificationBatchCollector {
        fn on_notifications(&self, notifications: NotificationBatch) {
            let _ = self.0.send(notifications);
        }
    }

    /// The IDs of the timeline events of `notifications`, in order.
    #[cfg(not(target_family = "wasm"))]
    fn timeline_event_ids(notifications: &[crate::notification::NotificationItem]) -> Vec<String> {
        use crate::notification::NotificationEvent;

        notifications
            .iter()
            .map(|notification| match &notification.event {
                NotificationEvent::Timeline { event, .. } => event.event_id(),
                NotificationEvent::Invite { .. } => panic!("expected a timeline event"),
            })
            .collect()
    }

    /// A client with an FFI client wrapping it, using a mock server.
    #[cfg(not(target_family = "wasm"))]
    async fn mocked_clients()
    -> (matrix_sdk::test_utils::mocks::MatrixMockServer, matrix_sdk::Client, super::Client) {
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;

        let server = MatrixMockServer::new().await;
        let sdk_client = server
            .client_builder()
            .on_builder(|builder| {
                builder.cross_process_store_config(CrossProcessLockConfig::SingleProcess)
            })
            .build()
            .await;
        let client = super::Client::new(sdk_client.clone(), None, None, None).await.unwrap();

        (server, sdk_client, client)
    }

    /// Runs one sliding sync iteration returning the given rooms.
    #[cfg(not(target_family = "wasm"))]
    async fn sliding_sync_rooms(
        server: &matrix_sdk::test_utils::mocks::MatrixMockServer,
        client: &matrix_sdk::Client,
        rooms: impl IntoIterator<
            Item = (
                ruma::OwnedRoomId,
                ruma::api::client::sync::sync_events::msc4186::response::Room,
            ),
        >,
    ) {
        use matrix_sdk::SlidingSyncList;
        use ruma::api::client::sync::sync_events::msc4186;

        let mut response = msc4186::Response::new("pos".to_owned());
        response.rooms.extend(rooms);

        server
            .mock_sliding_sync()
            .ok_and_run(
                client,
                |builder| builder.add_list(SlidingSyncList::builder("rooms")),
                response,
            )
            .await;
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_notification_event_listener_timeline_events() {
        use matrix_sdk_test::event_factory::EventFactory;
        use ruma::{api::client::sync::sync_events::msc4186, event_id, owned_room_id, user_id};

        let (server, sdk_client, client) = mocked_clients().await;

        let room_id = owned_room_id!("!room:localhost");
        let own_user_id = sdk_client.user_id().unwrap().to_owned();
        let bob = user_id!("@bob:localhost");
        let f = EventFactory::new().room(&room_id);

        let room_with_timeline = |timeline| {
            let mut room = msc4186::response::Room::new();
            room.required_state = vec![
                f.member(&own_user_id).into_raw_sync_state(),
                f.member(bob).into_raw_sync_state(),
            ];
            room.timeline = timeline;
            (room_id.clone(), room)
        };

        let (listener, mut batches) = NotificationBatchCollector::new();
        client.set_notification_event_listener(Some(listener));

        // Messages from someone else notify, all at once and in order; one from
        // the current user doesn't.
        sliding_sync_rooms(
            &server,
            &sdk_client,
            [room_with_timeline(vec![
                f.text_msg("hello").sender(bob).event_id(event_id!("$1")).into_raw_sync(),
                f.text_msg("hi").sender(&own_user_id).event_id(event_id!("$2")).into_raw_sync(),
                f.text_msg("how are you?").sender(bob).event_id(event_id!("$3")).into_raw_sync(),
            ])],
        )
        .await;

        // Notification handlers run during the sync, so the batch is already
        // there.
        let mut batch = batches.try_recv().expect("no notifications");
        assert_eq!(batch.len(), 1);
        let notifications = batch.remove(room_id.as_str()).expect("no notifications for the room");
        assert_eq!(timeline_event_ids(&notifications), ["$1", "$3"]);
        let notification = &notifications[0];
        assert!(notification.raw_event.contains("\"$1\""));
        assert_eq!(notification.has_mention, Some(false));
        assert!(notification.actions.as_ref().is_some_and(|actions| !actions.is_empty()));
        assert_eq!(notification.thread_id, None);
        assert!(batches.try_recv().is_err());

        // A sync response without notifications doesn't call the listener.
        sliding_sync_rooms(
            &server,
            &sdk_client,
            [room_with_timeline(vec![
                f.text_msg("me again")
                    .sender(&own_user_id)
                    .event_id(event_id!("$4"))
                    .into_raw_sync(),
            ])],
        )
        .await;
        assert!(batches.try_recv().is_err());

        // Once unset, the listener isn't called anymore.
        client.set_notification_event_listener(None);
        sliding_sync_rooms(
            &server,
            &sdk_client,
            [room_with_timeline(vec![
                f.text_msg("unheard").sender(bob).event_id(event_id!("$5")).into_raw_sync(),
            ])],
        )
        .await;
        assert!(batches.try_recv().is_err());

        // A new listener can be set again. Events received before aren't
        // reported again, even when the homeserver sends them again.
        let (listener, mut new_batches) = NotificationBatchCollector::new();
        client.set_notification_event_listener(Some(listener));
        sliding_sync_rooms(
            &server,
            &sdk_client,
            [room_with_timeline(vec![
                f.text_msg("hello").sender(bob).event_id(event_id!("$1")).into_raw_sync(),
                f.text_msg("again").sender(bob).event_id(event_id!("$6")).into_raw_sync(),
            ])],
        )
        .await;

        let mut batch = new_batches.try_recv().expect("no notifications");
        let notifications = batch.remove(room_id.as_str()).expect("no notifications for the room");
        assert_eq!(timeline_event_ids(&notifications), ["$6"]);
        assert!(batch.is_empty());
        assert!(new_batches.try_recv().is_err());
        assert!(batches.try_recv().is_err());
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_notification_event_listener_edits() {
        use matrix_sdk_test::event_factory::EventFactory;
        use ruma::{
            api::client::sync::sync_events::msc4186, event_id,
            events::room::message::RoomMessageEventContentWithoutRelation, owned_room_id, user_id,
        };

        use crate::notification::NotificationEvent;

        let (server, sdk_client, client) = mocked_clients().await;

        let room_id = owned_room_id!("!room:localhost");
        let own_user_id = sdk_client.user_id().unwrap().to_owned();
        let bob = user_id!("@bob:localhost");
        let f = EventFactory::new().room(&room_id);

        let room_with_timeline = |timeline| {
            let mut room = msc4186::response::Room::new();
            room.required_state = vec![
                f.member(&own_user_id).into_raw_sync_state(),
                f.member(bob).into_raw_sync_state(),
            ];
            room.timeline = timeline;
            (room_id.clone(), room)
        };
        let edit = |body: &str| {
            f.text_msg(format!("* {body}"))
                .edit(event_id!("$1"), RoomMessageEventContentWithoutRelation::text_plain(body))
        };

        let (listener, mut batches) = NotificationBatchCollector::new();
        client.set_notification_event_listener(Some(listener));

        // Edits from someone else are reported, even though the push rules
        // don't notify about them, in order with the other notifications. One
        // from the current user isn't.
        let original = f.text_msg("hello").sender(bob).event_id(event_id!("$1")).into_raw_sync();
        let bob_edit = edit("hello!").sender(bob).event_id(event_id!("$2")).into_raw_sync();
        sliding_sync_rooms(
            &server,
            &sdk_client,
            [room_with_timeline(vec![
                original,
                bob_edit.clone(),
                edit("hi!").sender(&own_user_id).event_id(event_id!("$3")).into_raw_sync(),
                f.text_msg("how are you?").sender(bob).event_id(event_id!("$4")).into_raw_sync(),
            ])],
        )
        .await;

        let mut batch = batches.try_recv().expect("no notifications");
        let notifications = batch.remove(room_id.as_str()).expect("no notifications for the room");
        assert_eq!(timeline_event_ids(&notifications), ["$1", "$2", "$4"]);
        let replaced_events: Vec<_> = notifications
            .iter()
            .map(|notification| {
                let NotificationEvent::Timeline { replaces_event, .. } = &notification.event else {
                    panic!("expected a timeline event");
                };
                replaces_event.as_deref()
            })
            .collect();
        assert_eq!(replaced_events, [None, Some("$1"), None]);
        assert_eq!(notifications[1].has_mention, Some(false));
        assert_eq!(notifications[1].is_noisy, Some(false));
        assert!(batch.is_empty());
        assert!(batches.try_recv().is_err());

        // An edit received before isn't reported again.
        sliding_sync_rooms(&server, &sdk_client, [room_with_timeline(vec![bob_edit])]).await;
        assert!(batches.try_recv().is_err());
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_notification_event_listener_invite() {
        use matrix_sdk_test::event_factory::EventFactory;
        use ruma::{
            api::client::sync::sync_events::msc4186, event_id, events::AnyStrippedStateEvent,
            owned_room_id, serde::Raw, user_id,
        };

        use crate::notification::NotificationEvent;

        let (server, sdk_client, client) = mocked_clients().await;

        let (listener, mut batches) = NotificationBatchCollector::new();
        client.set_notification_event_listener(Some(listener));

        let own_user_id = sdk_client.user_id().unwrap().to_owned();
        let bob = user_id!("@bob:localhost");

        let invited_room_id = owned_room_id!("!invited:localhost");
        let f = EventFactory::new().room(&invited_room_id);
        let power_levels: Raw<AnyStrippedStateEvent> =
            f.power_levels().set_users([(bob, 100)]).sender(bob).into();
        let mut invited_room = msc4186::response::Room::new();
        invited_room.invite_state = Some(vec![
            power_levels,
            f.member(bob).into(),
            f.member(bob).invited(&own_user_id).into(),
        ]);

        let joined_room_id = owned_room_id!("!joined:localhost");
        let f = EventFactory::new().room(&joined_room_id);
        let mut joined_room = msc4186::response::Room::new();
        joined_room.required_state =
            vec![f.member(&own_user_id).into_raw_sync_state(), f.member(bob).into_raw_sync_state()];
        joined_room.timeline =
            vec![f.text_msg("hello").sender(bob).event_id(event_id!("$1")).into_raw_sync()];

        // Notifications of different rooms in the same sync response are
        // reported together.
        sliding_sync_rooms(
            &server,
            &sdk_client,
            [
                (invited_room_id.clone(), invited_room.clone()),
                (joined_room_id.clone(), joined_room),
            ],
        )
        .await;

        let mut batch = batches.try_recv().expect("no notifications");
        assert_eq!(batch.len(), 2);

        let notifications =
            batch.remove(joined_room_id.as_str()).expect("no notifications for the joined room");
        assert_eq!(timeline_event_ids(&notifications), ["$1"]);

        // Only the invite of the current user is reported.
        let mut notifications =
            batch.remove(invited_room_id.as_str()).expect("no notifications for the invite");
        assert_eq!(notifications.len(), 1);
        let notification = notifications.remove(0);
        assert!(notification.raw_event.contains("\"invite\""));
        let NotificationEvent::Invite { sender } = notification.event else {
            panic!("expected an invite")
        };
        assert_eq!(sender, bob.as_str());
        assert!(batches.try_recv().is_err());

        // The homeserver sends the invite again: it isn't reported again.
        sliding_sync_rooms(&server, &sdk_client, [(invited_room_id, invited_room)]).await;
        assert!(batches.try_recv().is_err());
    }
}
