use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use futures_util::future::try_join_all;
use matrix_sdk_base::{
    RequestedRequiredStates, ThreadSubscriptionCatchupToken, sync::SyncResponse, timer,
};
use matrix_sdk_common::{deserialized_responses::ProcessedToDeviceEvent, timeout::timeout};
use ruma::{
    OwnedRoomId,
    api::{
        FeatureFlag, SupportedVersions,
        client::sync::sync_events::{
            msc4186::{self as http, response},
            v4,
        },
    },
    assign,
    directory::RoomTypeFilter,
    events::{GlobalAccountDataEventType, StateEventType},
    presence::PresenceState,
    uint,
};
use tokio::sync::MutexGuard;
use tracing::error;

use super::{SlidingSync, SlidingSyncBuilder};
use crate::{Client, Result, sync::subscribe_to_room_latest_events};

/// The connection ID of the dedicated sliding sync connection used by
/// [`Client::has_encrypted_rooms`].
const HAS_ENCRYPTED_ROOMS_CONNECTION_ID: &str = "encrypted-rooms";

/// The name of the single sliding sync list requested by
/// [`Client::has_encrypted_rooms`].
const HAS_ENCRYPTED_ROOMS_LIST_NAME: &str = "encrypted_rooms";

/// A sliding sync version.
///
/// See [#7465](https://github.com/matrix-org/matrix-rust-sdk/issues/7465) for
/// the move to the stable version.
#[derive(Clone, Debug)]
pub enum Version {
    /// No version. Useful to represent that sliding sync is disabled for
    /// example, and that the version is unknown.
    None,

    /// Use the version of the sliding sync implementation inside Synapse, i.e.
    /// MSC4186.
    Unstable,

    /// Use the stable version of sliding sync, i.e. the merged MSC4186.
    Stable,
}

impl Version {
    #[cfg(test)]
    pub(crate) fn is_unstable(&self) -> bool {
        matches!(self, Self::Unstable)
    }
}

/// An error when building a version.
#[derive(thiserror::Error, Debug)]
pub enum VersionBuilderError {
    /// The `/versions` response is not set.
    #[error("The `/versions` response is not set")]
    MissingVersionsResponse,

    /// `/versions` does not contain `org.matrix.simplified_msc3575` in its
    /// `unstable_features`, or it's not set to true.
    #[error(
        "`/versions` does not contain `org.matrix.simplified_msc3575` in its `unstable_features`, \
         or it's not set to true."
    )]
    UnstableVersionIsUnset,

    /// `/versions` does not contain `org.matrix.simplified_msc3575.stable` in
    /// its `unstable_features`, or it's not set to true.
    #[error(
        "`/versions` does not contain `org.matrix.simplified_msc3575.stable` in its \
         `unstable_features`, or it's not set to true."
    )]
    StableVersionIsUnset,

    /// `/versions` contains neither `org.matrix.simplified_msc3575` nor
    /// `org.matrix.simplified_msc3575.stable` in its `unstable_features`, or
    /// they are not set to true.
    #[error(
        "`/versions` contains neither `org.matrix.simplified_msc3575` nor \
         `org.matrix.simplified_msc3575.stable` in its `unstable_features`, or they are not set \
         to true."
    )]
    NoVersionIsSet,
}

/// A builder for [`Version`].
#[derive(Clone, Debug)]
pub enum VersionBuilder {
    /// Build a [`Version::None`].
    None,

    /// Build a [`Version::Unstable`].
    Unstable,

    /// Build a [`Version::Stable`].
    Stable,

    /// Build a [`Version::Unstable`] by auto-discovering it.
    ///
    /// It is available if the server enables it via `/versions`.
    DiscoverUnstable,

    /// Build a [`Version::Stable`] by auto-discovering it.
    ///
    /// It is available if the server enables it via `/versions`.
    DiscoverStable,

    /// Build a [`Version::Stable`] by auto-discovering it, or a
    /// [`Version::Unstable`] if the stable version isn't available.
    ///
    /// They are available if the server enables them via `/versions`.
    Discover,
}

impl VersionBuilder {
    pub(crate) fn needs_get_supported_versions(&self) -> bool {
        matches!(self, Self::DiscoverUnstable | Self::DiscoverStable | Self::Discover)
    }

    /// Build a [`Version`].
    ///
    /// It can fail if auto-discovering fails, e.g. if `/versions` do contain
    /// invalid data.
    pub fn build(
        self,
        supported: Option<&SupportedVersions>,
    ) -> Result<Version, VersionBuilderError> {
        Ok(match self {
            Self::None => Version::None,

            Self::Unstable => Version::Unstable,

            Self::Stable => Version::Stable,

            Self::DiscoverUnstable => {
                let Some(supported) = supported else {
                    return Err(VersionBuilderError::MissingVersionsResponse);
                };

                if supported.features.contains(&FeatureFlag::Msc4186) {
                    Version::Unstable
                } else {
                    return Err(VersionBuilderError::UnstableVersionIsUnset);
                }
            }

            Self::DiscoverStable => {
                let Some(supported) = supported else {
                    return Err(VersionBuilderError::MissingVersionsResponse);
                };

                if supported.features.contains(&FeatureFlag::Msc4186Stable) {
                    Version::Stable
                } else {
                    return Err(VersionBuilderError::StableVersionIsUnset);
                }
            }

            Self::Discover => {
                let Some(supported) = supported else {
                    return Err(VersionBuilderError::MissingVersionsResponse);
                };

                if supported.features.contains(&FeatureFlag::Msc4186Stable) {
                    Version::Stable
                } else if supported.features.contains(&FeatureFlag::Msc4186) {
                    Version::Unstable
                } else {
                    return Err(VersionBuilderError::NoVersionIsSet);
                }
            }
        })
    }
}

impl Client {
    /// Find all sliding sync versions that are available.
    ///
    /// Be careful: This method may hit the store and will send new requests for
    /// each call. It can be costly to call it repeatedly.
    ///
    /// If `/versions` is unreachable, it will simply move potential sliding
    /// sync versions aside. No error will be reported.
    pub async fn available_sliding_sync_versions(&self) -> Vec<Version> {
        let supported_versions = self.supported_versions().await.ok();

        [VersionBuilder::DiscoverStable, VersionBuilder::DiscoverUnstable]
            .into_iter()
            .filter_map(|version_builder| version_builder.build(supported_versions.as_ref()).ok())
            .collect()
    }

    /// Create a [`SlidingSyncBuilder`] tied to this client, with the given
    /// identifier.
    ///
    /// Note: the identifier must not be more than 16 chars long!
    pub fn sliding_sync(&self, id: impl Into<String>) -> Result<SlidingSyncBuilder> {
        Ok(SlidingSync::builder(id.into(), self.clone())?)
    }

    /// Whether the user has joined at least one encrypted room.
    ///
    /// Spaces, as well as invited, knocked and left rooms, aren't taken into
    /// account. A joined room whose encryption state is still unknown is
    /// considered to be encrypted.
    ///
    /// The local room cache is consulted first. If it doesn't know of any
    /// encrypted room, e.g. on a fresh login, the homeserver is asked directly
    /// via a dedicated SS connection with the appropriate filters.
    pub async fn has_encrypted_rooms(&self, wait: Duration) -> Result<bool> {
        // Ask the local cache first to avoid asking the server if we already
        // know the answer.
        if self.joined_rooms().iter().any(|room| {
            if room.is_space() {
                return false;
            }

            let state = room.encryption_state();
            state.is_encrypted() || state.is_unknown()
        }) {
            return Ok(true);
        }

        let version = self.sliding_sync_version();

        if matches!(version, Version::None) {
            return Err(super::Error::VersionIsMissing.into());
        }

        // Ask the server for an authoritative count using a one-off request on
        // a dedicated SS connection.
        let required_state = assign!(v4::request::RequiredState::new(), {
            include: vec![
                v4::request::RequiredStateElement::new()
                    .with_event_type(StateEventType::RoomEncryption)
                    .with_state_key(String::new()),
            ],
        });
        let list = assign!(v4::request::List::new(required_state, uint!(0)), {
            // Only fetch the first room.
            range: Some((uint!(0), uint!(0))),
            filters: assign!(v4::request::ListFilters::new(), {
                is_encrypted: v4::request::FilterMode::Only,
                is_invited: v4::request::FilterMode::Exclude,
                not_room_types: vec![RoomTypeFilter::Space],
            }),
        });

        let request = assign!(v4::Request::new(), {
            conn_id: Some(HAS_ENCRYPTED_ROOMS_CONNECTION_ID.to_owned()),
            lists: BTreeMap::from([(HAS_ENCRYPTED_ROOMS_LIST_NAME.to_owned(), list)]),
            // This request must not mark the user as online.
            set_presence: PresenceState::Offline,
        });

        let count = timeout(
            async {
                Ok::<_, crate::Error>(match version {
                    Version::Stable => self
                        .send(request)
                        .await?
                        .lists
                        .get(HAS_ENCRYPTED_ROOMS_LIST_NAME)
                        .map(|list| list.count),
                    Version::None | Version::Unstable => self
                        .send(http::Request::from(request))
                        .await?
                        .lists
                        .get(HAS_ENCRYPTED_ROOMS_LIST_NAME)
                        .map(|list| list.count),
                })
            },
            wait,
        )
        .await
        .map_err(|_| crate::Error::Timeout)??;

        let Some(count) = count else {
            return Err(crate::Error::UnknownError(
                "the sliding sync response is missing the encrypted rooms count".into(),
            ));
        };

        Ok(u64::from(count) > 0)
    }

    /// Handle all the information provided in a sliding sync response, except
    /// for the e2ee bits.
    ///
    /// If you need to handle encryption too, use the internal
    /// `SlidingSyncResponseProcessor` instead.
    #[cfg(any(test, feature = "testing"))]
    #[tracing::instrument(skip(self, response))]
    pub async fn process_sliding_sync_test_helper(
        &self,
        response: &http::Response,
        requested_required_states: &RequestedRequiredStates,
    ) -> Result<SyncResponse> {
        let response = self
            .base_client()
            .process_sliding_sync(
                response,
                requested_required_states,
                &self.base_client().state_store_lock().lock().await,
            )
            .await?;

        tracing::debug!("done processing on base_client");

        // The Event Cache now receives the room updates.
        if let Some(event_cache) = self.event_cache() {
            Box::pin(event_cache.handle_room_updates(response.rooms.clone())).await?;
        }

        // Finally, let's call the sync response handler.
        self.call_sync_response_handlers(&response).await?;

        Ok(response)
    }
}

/// Small helper to handle a `SlidingSync` response's sub parts.
///
/// This will properly handle the encryption and the room response
/// independently, if needs be, making sure that both are properly processed by
/// event handlers.
#[must_use]
pub(crate) struct SlidingSyncResponseProcessor {
    client: Client,
    to_device_events: Vec<ProcessedToDeviceEvent>,
    response: Option<SyncResponse>,
}

impl SlidingSyncResponseProcessor {
    pub fn new(client: Client) -> Self {
        Self { client, to_device_events: Vec::new(), response: None }
    }

    #[cfg(feature = "e2e-encryption")]
    pub async fn handle_encryption(
        &mut self,
        extensions: &response::Extensions,
        state_store_guard: &MutexGuard<'_, ()>,
    ) -> Result<()> {
        // This is an internal API misuse if this is triggered (calling
        // `handle_room_response` before this function), so panic is fine.
        assert!(self.response.is_none());

        self.to_device_events = if let Some(to_device_events) = self
            .client
            .base_client()
            .process_sliding_sync_e2ee(
                extensions.to_device.as_ref(),
                &extensions.e2ee,
                state_store_guard,
            )
            .await?
        {
            // Some new keys might have been received, so trigger a backup if
            // needed.
            self.client.encryption().backups().maybe_trigger_backup();

            to_device_events
        } else {
            Vec::new()
        };

        Ok(())
    }

    pub async fn handle_room_response(
        &mut self,
        response: &http::Response,
        requested_required_states: &RequestedRequiredStates,
        state_store_guard: &MutexGuard<'_, ()>,
    ) -> Result<()> {
        subscribe_to_room_latest_events(&self.client, response.rooms.keys()).await;

        let previously_joined_rooms = self
            .client
            .joined_rooms()
            .into_iter()
            .map(|r| r.room_id().to_owned())
            .collect::<BTreeSet<_>>();

        let mut sync_response = self
            .client
            .base_client()
            .process_sliding_sync(response, requested_required_states, state_store_guard)
            .await?;

        handle_receipts_extension(&self.client, response, &mut sync_response, state_store_guard)
            .await?;

        update_in_memory_caches(&self.client, &previously_joined_rooms, &sync_response).await;

        self.response = Some(sync_response);

        Ok(())
    }

    pub async fn handle_thread_subscriptions(
        &mut self,
        previous_pos: Option<&str>,
        thread_subs: response::ThreadSubscriptions,
    ) -> Result<()> {
        let catchup_token =
            thread_subs.prev_batch.map(|prev_batch| ThreadSubscriptionCatchupToken {
                from: prev_batch,
                to: previous_pos.map(|s| s.to_owned()),
            });

        self.client
            .thread_subscription_catchup()
            .sync_subscriptions(thread_subs.subscribed, thread_subs.unsubscribed, catchup_token)
            .await?;

        Ok(())
    }

    pub async fn process_and_take_response(mut self) -> Result<SyncResponse> {
        let mut response = self.response.take().unwrap_or_default();

        response.to_device.extend(self.to_device_events);

        // The Event Cache now receives the room updates.
        if let Some(event_cache) = self.client.event_cache() {
            Box::pin(event_cache.handle_room_updates(response.rooms.clone())).await?;
        }

        // Finally, let's call the sync response handler.
        self.client.call_sync_response_handlers(&response).await?;

        Ok(response)
    }
}

/// Update the caches for the rooms that received updates.
///
/// This will only fill the in-memory caches, not save the info on disk.
async fn update_in_memory_caches(
    client: &Client,
    previously_joined_rooms: &BTreeSet<OwnedRoomId>,
    response: &SyncResponse,
) {
    let _timer = timer!(tracing::Level::TRACE, "update_in_memory_caches");

    // If the push rules have changed, update the cached notification mode for
    // _all_ the joined rooms.
    if response.account_data.iter().any(|event| {
        event
            .get_field::<GlobalAccountDataEventType>("type")
            .ok()
            .flatten()
            .is_some_and(|event_type| event_type == GlobalAccountDataEventType::PushRules)
    }) {
        let notification_settings = client.notification_settings().await;
        let rules = notification_settings.rules().await;

        // Update all joined rooms.
        for room in client.joined_rooms() {
            if let Some(mode) = rules.get_user_defined_room_notification_mode(room.room_id()) {
                room.update_cached_user_defined_notification_mode(mode);
            } else {
                room.clear_user_defined_notification_mode();
            }
        }
    } else {
        // Otherwise, precompute the cached user-defined notification mode only
        // for the newly joined rooms.

        // We'll compute the rules only once, lazily, if needs be.
        let mut rules = None;

        for room_id in response
            .rooms
            .joined
            .keys()
            .filter(|room_id| !previously_joined_rooms.contains(*room_id))
        {
            let Some(room) = client.get_room(room_id) else {
                error!(?room_id, "The room must exist since it has been joined");
                continue;
            };

            // Reuse the previous `Rules` instance, or compute it once and for
            // all.
            let rules = if let Some(rules) = &mut rules {
                rules
            } else {
                rules.insert(client.notification_settings().await.rules().await.clone())
            };

            // Define an initial value for the cached user-defined notification
            // mode.
            if let Some(mode) = rules.get_user_defined_room_notification_mode(room.room_id()) {
                room.update_cached_user_defined_notification_mode(mode);
            }
        }
    }
}

/// Update the receipts extension and compute the read receipt accordingly.
async fn handle_receipts_extension(
    client: &Client,
    response: &http::Response,
    sync_response: &mut SyncResponse,
    state_store_guard: &MutexGuard<'_, ()>,
) -> Result<()> {
    let _timer = timer!(tracing::Level::TRACE, "handle_receipts_extension");

    // We need to compute read receipts for each joined room that has received
    // an update, or from each room that has received a receipt ephemeral event.
    let room_ids = BTreeSet::from_iter(
        sync_response
            .rooms
            .joined
            .keys()
            .cloned()
            .chain(response.extensions.receipts.rooms.keys().cloned()),
    );

    // Process each room concurrently.
    let futures = room_ids.into_iter().map(|room_id| async {
        let receipt_event = client
            .base_client()
            .process_sliding_sync_receipts_extension_for_room(&room_id, response, state_store_guard)
            .await?;

        Result::<_, crate::Error>::Ok(Some((room_id, receipt_event)))
    });

    let updates = try_join_all(futures).await?;

    for (room_id, receipt_event_content) in updates.into_iter().flatten() {
        if let Some(event) = receipt_event_content {
            sync_response.rooms.joined.entry(room_id).or_default().ephemeral.push(event.cast());
        }
    }

    Ok(())
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::{collections::BTreeMap, ops::Not, sync::Arc};

    use assert_matches::assert_matches;
    use matrix_sdk_base::{
        RequestedRequiredStates, RoomInfoNotableUpdate, RoomInfoNotableUpdateReasons, RoomState,
        cross_process_lock::CrossProcessLockConfig,
        notification_settings::RoomNotificationMode,
        store::{MemoryStore, StoreConfig},
    };
    use matrix_sdk_test::{async_test, event_factory::EventFactory};
    use ruma::{
        api::{FeatureFlag, client::discovery::get_supported_versions},
        assign, event_id, room_id,
        serde::Raw,
        user_id,
    };
    use serde_json::json;
    use tokio::task::yield_now;

    use super::{Version, VersionBuilder};
    use crate::{
        SlidingSyncList, SlidingSyncMode,
        error::Result,
        sliding_sync::{VersionBuilderError, client::SlidingSyncResponseProcessor, http},
        test_utils::{client::MockClientBuilder, mocks::MatrixMockServer},
    };

    #[test]
    fn test_version_builder_none() {
        assert_matches!(VersionBuilder::None.build(None), Ok(Version::None));
    }

    #[test]
    fn test_version_builder_unstable() {
        assert_matches!(VersionBuilder::Unstable.build(None), Ok(Version::Unstable));
    }

    #[test]
    fn test_version_builder_stable() {
        assert_matches!(VersionBuilder::Stable.build(None), Ok(Version::Stable));
    }

    #[test]
    fn test_version_builder_discover_stable() {
        let mut response = get_supported_versions::Response::new(vec![]);
        response.unstable_features =
            [(FeatureFlag::Msc4186Stable.as_str().to_owned(), true)].into();

        assert_matches!(
            VersionBuilder::DiscoverStable.build(Some(&response.as_supported_versions())),
            Ok(Version::Stable)
        );
    }

    #[test]
    fn test_version_builder_discover_stable_no_supported_versions() {
        assert_matches!(
            VersionBuilder::DiscoverStable.build(None),
            Err(VersionBuilderError::MissingVersionsResponse)
        );
    }

    #[test]
    fn test_version_builder_discover_stable_with_the_unstable_feature_only() {
        let mut response = get_supported_versions::Response::new(vec![]);
        response.unstable_features = [(FeatureFlag::Msc4186.as_str().to_owned(), true)].into();

        assert_matches!(
            VersionBuilder::DiscoverStable.build(Some(&response.as_supported_versions())),
            Err(VersionBuilderError::StableVersionIsUnset)
        );
    }

    #[test]
    fn test_version_builder_discover() {
        let mut response = get_supported_versions::Response::new(vec![]);
        response.unstable_features = [
            (FeatureFlag::Msc4186.as_str().to_owned(), true),
            (FeatureFlag::Msc4186Stable.as_str().to_owned(), true),
        ]
        .into();

        assert_matches!(
            VersionBuilder::Discover.build(Some(&response.as_supported_versions())),
            Ok(Version::Stable)
        );
    }

    #[test]
    fn test_version_builder_discover_with_the_unstable_feature_only() {
        let mut response = get_supported_versions::Response::new(vec![]);
        response.unstable_features = [(FeatureFlag::Msc4186.as_str().to_owned(), true)].into();

        assert_matches!(
            VersionBuilder::Discover.build(Some(&response.as_supported_versions())),
            Ok(Version::Unstable)
        );
    }

    #[test]
    fn test_version_builder_discover_no_supported_versions() {
        assert_matches!(
            VersionBuilder::Discover.build(None),
            Err(VersionBuilderError::MissingVersionsResponse)
        );
    }

    #[test]
    fn test_version_builder_discover_without_any_feature() {
        let response = get_supported_versions::Response::new(vec![]);

        assert_matches!(
            VersionBuilder::Discover.build(Some(&response.as_supported_versions())),
            Err(VersionBuilderError::NoVersionIsSet)
        );
    }

    #[test]
    fn test_version_builder_discover_unstable() {
        let mut response = get_supported_versions::Response::new(vec![]);
        response.unstable_features = [(FeatureFlag::Msc4186.as_str().to_owned(), true)].into();

        assert_matches!(
            VersionBuilder::DiscoverUnstable.build(Some(&response.as_supported_versions())),
            Ok(Version::Unstable)
        );
    }

    #[test]
    fn test_version_builder_discover_unstable_no_supported_versions() {
        assert_matches!(
            VersionBuilder::DiscoverUnstable.build(None),
            Err(VersionBuilderError::MissingVersionsResponse)
        );
    }

    #[test]
    fn test_version_builder_discover_unstable_unstable_features_is_disabled() {
        let mut response = get_supported_versions::Response::new(vec![]);
        response.unstable_features = [(FeatureFlag::Msc4186.as_str().to_owned(), false)].into();

        assert_matches!(
            VersionBuilder::DiscoverUnstable.build(Some(&response.as_supported_versions())),
            Err(VersionBuilderError::UnstableVersionIsUnset)
        );
    }

    #[async_test]
    async fn test_available_sliding_sync_versions_none() {
        let client = MockClientBuilder::new(None).build().await;
        let available_versions = client.available_sliding_sync_versions().await;

        // `.well-known` and `/versions` aren't available. It's impossible to
        // find any versions.
        assert!(available_versions.is_empty());
    }

    #[async_test]
    async fn test_available_sliding_sync_versions_unstable() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().no_server_versions().build().await;

        server.mock_versions().with_simplified_sliding_sync().ok().mock_once().mount().await;

        let available_versions = client.available_sliding_sync_versions().await;

        // `/versions` is available.
        assert_eq!(available_versions.len(), 1);
        assert_matches!(available_versions[0], Version::Unstable);
    }

    #[async_test]
    async fn test_available_sliding_sync_versions_stable_and_unstable() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().no_server_versions().build().await;

        server
            .mock_versions()
            .with_simplified_sliding_sync()
            .with_feature(FeatureFlag::Msc4186Stable.as_str(), true)
            .ok()
            .mock_once()
            .mount()
            .await;

        let available_versions = client.available_sliding_sync_versions().await;

        // The stable version comes first.
        assert_eq!(available_versions.len(), 2);
        assert_matches!(available_versions[0], Version::Stable);
        assert_matches!(available_versions[1], Version::Unstable);
    }

    #[async_test]
    async fn test_cache_user_defined_notification_mode() -> Result<()> {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = room_id!("!r0:matrix.org");

        let sliding_sync = client
            .sliding_sync("test")?
            .with_account_data_extension(
                assign!(http::request::AccountData::default(), { enabled: Some(true) }),
            )
            .add_list(
                SlidingSyncList::builder("all")
                    .sync_mode(SlidingSyncMode::new_selective().range(0..=10)),
            )
            .build()
            .await?;

        // Mock a sync response. A `m.push_rules` with `room` is cached during
        // the sync.
        {
            let server_response = assign!(http::Response::new("0".to_owned()), {
                rooms: BTreeMap::from([(
                    room_id.to_owned(),
                    http::response::Room::default(),
                )]),
                extensions: assign!(http::response::Extensions::default(), {
                    account_data: assign!(http::response::AccountData::default(), {
                        global: vec![
                            Raw::from_json_string(
                                json!({
                                    "type": "m.push_rules",
                                    "content": {
                                        "global": {
                                            "room": [
                                                {
                                                    "actions": ["notify"],
                                                    "rule_id": room_id,
                                                    "default": false,
                                                    "enabled": true,
                                                },
                                            ],
                                        },
                                    },
                                })
                                .to_string(),
                            ).unwrap()
                        ]
                    })
                })
            });

            let mut pos_guard = sliding_sync.inner.position.clone().lock_owned().await;
            sliding_sync
                .handle_response(
                    server_response.clone(),
                    &mut pos_guard,
                    RequestedRequiredStates::default(),
                )
                .await?;
        }

        // The room must exist, since it's been synced.
        let room = client.get_room(room_id).unwrap();

        // The room has a cached user-defined notification mode.
        assert_eq!(
            room.cached_user_defined_notification_mode(),
            Some(RoomNotificationMode::AllMessages),
        );

        // Mock a sync response. A `m.push_rules` with `room` is cached during
        // the sync. It overwrites the previous cache.
        {
            let server_response = assign!(http::Response::new("0".to_owned()), {
                rooms: BTreeMap::from([(
                    room_id.to_owned(),
                    http::response::Room::default(),
                )]),
                extensions: assign!(http::response::Extensions::default(), {
                    account_data: assign!(http::response::AccountData::default(), {
                        global: vec![
                            Raw::from_json_string(
                                json!({
                                    "type": "m.push_rules",
                                    "content": {
                                        "global": {
                                            "room": [
                                                {
                                                    "actions": [],
                                                    "rule_id": room_id,
                                                    "default": false,
                                                    "enabled": true,
                                                },
                                            ],
                                        },
                                    },
                                })
                                .to_string(),
                            ).unwrap()
                        ]
                    })
                })
            });

            let mut pos_guard = sliding_sync.inner.position.clone().lock_owned().await;
            sliding_sync
                .handle_response(
                    server_response.clone(),
                    &mut pos_guard,
                    RequestedRequiredStates::default(),
                )
                .await?;
        }

        // The room has an updated cached user-defined notification mode.
        assert_eq!(
            room.cached_user_defined_notification_mode(),
            Some(RoomNotificationMode::MentionsAndKeywordsOnly),
        );

        // Mock a sync response. Even if the room doesn't appear in the
        // response, its notification mode will be updated immediately if a new
        // `m.push_rules` is received.
        {
            let server_response = assign!(http::Response::new("0".to_owned()), {
                extensions: assign!(http::response::Extensions::default(), {
                    account_data: assign!(http::response::AccountData::default(), {
                        global: vec![
                            Raw::from_json_string(
                                json!({
                                    "type": "m.push_rules",
                                    "content": {
                                        "global": {
                                            "room": [
                                                {
                                                    "actions": ["notify"],
                                                    "rule_id": room_id,
                                                    "default": false,
                                                    "enabled": true,
                                                },
                                            ],
                                        },
                                    },
                                })
                                .to_string(),
                            ).unwrap()
                        ]
                    })
                })
            });

            let mut pos_guard = sliding_sync.inner.position.clone().lock_owned().await;
            sliding_sync
                .handle_response(
                    server_response.clone(),
                    &mut pos_guard,
                    RequestedRequiredStates::default(),
                )
                .await?;
        }

        // The room notification mode has been updated again!
        assert_eq!(
            room.cached_user_defined_notification_mode(),
            Some(RoomNotificationMode::AllMessages),
        );

        Ok(())
    }

    #[async_test]
    async fn test_cached_user_defined_notification_mode_survives_restart() -> Result<()> {
        let room_id = room_id!("!r0:matrix.org");

        // The state store outlives the clients, like the on-disk store of an
        // app that gets restarted.
        let state_store = Arc::new(MemoryStore::new());

        let build_client = |state_store: Arc<MemoryStore>| {
            MockClientBuilder::new(None)
                .on_builder(move |builder| {
                    builder.store_config(
                        StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                            holder_name: "test".to_owned(),
                        })
                        .state_store(state_store),
                    )
                })
                .build()
        };

        // First run of the app: the room is muted by the user.
        {
            let client = build_client(state_store.clone()).await;

            let sliding_sync = client
                .sliding_sync("test")?
                .with_account_data_extension(
                    assign!(http::request::AccountData::default(), { enabled: Some(true) }),
                )
                .add_list(
                    SlidingSyncList::builder("all")
                        .sync_mode(SlidingSyncMode::new_selective().range(0..=10)),
                )
                .build()
                .await?;

            let server_response = assign!(http::Response::new("0".to_owned()), {
                rooms: BTreeMap::from([(
                    room_id.to_owned(),
                    http::response::Room::default(),
                )]),
                extensions: assign!(http::response::Extensions::default(), {
                    account_data: assign!(http::response::AccountData::default(), {
                        global: vec![
                            Raw::from_json_string(
                                json!({
                                    "type": "m.push_rules",
                                    "content": {
                                        "global": {
                                            "override": [
                                                {
                                                    "actions": [],
                                                    "rule_id": room_id,
                                                    "default": false,
                                                    "enabled": true,
                                                    "conditions": [
                                                        {
                                                            "kind": "event_match",
                                                            "key": "room_id",
                                                            "pattern": room_id,
                                                        },
                                                    ],
                                                },
                                            ],
                                        },
                                    },
                                })
                                .to_string(),
                            ).unwrap()
                        ]
                    })
                })
            });

            let mut pos_guard = sliding_sync.inner.position.clone().lock_owned().await;
            sliding_sync
                .handle_response(
                    server_response,
                    &mut pos_guard,
                    RequestedRequiredStates::default(),
                )
                .await?;

            let room = client.get_room(room_id).unwrap();
            assert_eq!(
                room.cached_user_defined_notification_mode(),
                Some(RoomNotificationMode::Mute)
            );
        }

        // The app is restarted: a new client is built on top of the same state
        // store. Before the first sync, the room info is loaded from the store
        // only, so the cached notification mode must have been persisted.
        let client = build_client(state_store).await;
        let room = client.get_room(room_id).expect("the room must be loaded from the store");

        assert_eq!(
            room.cached_user_defined_notification_mode(),
            Some(RoomNotificationMode::Mute),
            "the user-defined notification mode must survive a restart, before the first sync",
        );

        Ok(())
    }

    #[async_test]
    async fn test_auto_listen_to_latest_events() -> Result<()> {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = room_id!("!r0");

        // Create the room beforehand.
        client.base_client().get_or_create_room(room_id, RoomState::Joined);

        // The latest event “listener” for this room has NOT been enabled.
        assert!(client.latest_events().await.unwrap().is_listening_to_room(room_id).await.not());

        // Create the sliding sync client.
        let sliding_sync = client
            .sliding_sync("test")?
            .add_list(
                SlidingSyncList::builder("all")
                    .sync_mode(SlidingSyncMode::new_selective().range(0..=10)),
            )
            .build()
            .await?;

        // Receive a (mocked) response.
        {
            let server_response = assign!(http::Response::new("0".to_owned()), {
                rooms: BTreeMap::from([(
                    room_id.to_owned(),
                    http::response::Room::default(),
                )]),
            });

            let mut pos_guard = sliding_sync.inner.position.clone().lock_owned().await;

            sliding_sync
                .handle_response(
                    server_response.clone(),
                    &mut pos_guard,
                    RequestedRequiredStates::default(),
                )
                .await?;
        }

        // The room still exists.
        assert!(client.get_room(room_id).is_some());

        // The latest event “listener” for this room has been enabled.
        assert!(client.latest_events().await.unwrap().is_listening_to_room(room_id).await);

        Ok(())
    }

    #[async_test]
    async fn test_read_receipt_can_trigger_a_notable_update_reason() {
        use ruma::api::client::sync::sync_events::msc4186 as http;

        // Given a logged-in client.
        let client = MockClientBuilder::new(None).build().await;

        let mut room_info_notable_update_stream = client.room_info_notable_update_receiver();

        // When I send sliding sync response containing a new room.
        let room_id = room_id!("!r:e.uk");
        let room = http::response::Room::new();
        let mut response = http::Response::new("5".to_owned());
        response.rooms.insert(room_id.to_owned(), room);

        let mut processor = SlidingSyncResponseProcessor::new(client.clone());
        {
            let state_store_guard = client.base_client().state_store_lock().lock().await;
            processor
                .handle_room_response(
                    &response,
                    &RequestedRequiredStates::default(),
                    &state_store_guard,
                )
                .await
                .expect("Failed to process sync");
        }
        processor.process_and_take_response().await.expect("Failed to finish processing sync");

        // Then room info notable updates are received.
        assert_matches!(
            room_info_notable_update_stream.recv().await,
            Ok(RoomInfoNotableUpdate { room_id: received_room_id, reasons: received_reasons }) => {
                assert_eq!(received_room_id, room_id);
                assert!(!received_reasons.contains(RoomInfoNotableUpdateReasons::READ_RECEIPT), "{received_reasons:?}");
            }
        );
        assert_matches!(
            room_info_notable_update_stream.recv().await,
            Ok(RoomInfoNotableUpdate { room_id: received_room_id, reasons: received_reasons }) => {
                assert_eq!(received_room_id, room_id);
                assert!(received_reasons.contains(RoomInfoNotableUpdateReasons::DISPLAY_NAME), "{received_reasons:?}");
            }
        );
        assert!(room_info_notable_update_stream.is_empty());

        // When I send sliding sync response containing a couple of events with
        // no read receipt.
        let room_id = room_id!("!r:e.uk");
        let f = EventFactory::new().room(room_id).sender(user_id!("@u:h.uk"));
        let events = vec![
            f.text_msg("hi").event_id(event_id!("$3")).into_raw_sync(),
            f.text_msg("hi").event_id(event_id!("$4")).into_raw_sync(),
        ];
        let room = assign!(http::response::Room::new(), {
            timeline: events,
        });
        let mut response = http::Response::new("5".to_owned());
        response.rooms.insert(room_id.to_owned(), room);

        let mut processor = SlidingSyncResponseProcessor::new(client.clone());
        {
            let state_store_guard = client.base_client().state_store_lock().lock().await;
            processor
                .handle_room_response(
                    &response,
                    &RequestedRequiredStates::default(),
                    &state_store_guard,
                )
                .await
                .expect("Failed to process sync");
        }
        processor.process_and_take_response().await.expect("Failed to finish processing sync");

        // Then room info notable updates are received.
        //
        // `NONE` because the regular sync process ends up to updating nothing.
        assert_matches!(
            room_info_notable_update_stream.recv().await,
            Ok(RoomInfoNotableUpdate { room_id: received_room_id, reasons: received_reasons }) => {
                assert_eq!(received_room_id, room_id);
                assert!(received_reasons.contains(RoomInfoNotableUpdateReasons::NONE), "{received_reasons:?}");
            }
        );
        // `READ_RECEIPT` because this is what we expect.
        assert_matches!(
            room_info_notable_update_stream.recv().await,
            Ok(RoomInfoNotableUpdate { room_id: received_room_id, reasons: received_reasons }) => {
                assert_eq!(received_room_id, room_id);
                assert!(received_reasons.contains(RoomInfoNotableUpdateReasons::READ_RECEIPT), "{received_reasons:?}");
            }
        );

        // At some point, we receive an update for the `LATEST_EVENT` too, since
        // this is enabled by default.
        assert_matches!(
            room_info_notable_update_stream.recv().await,
            Ok(RoomInfoNotableUpdate { room_id: received_room_id, reasons: received_reasons }) => {
                assert_eq!(received_room_id, room_id);
                assert!(received_reasons.contains(RoomInfoNotableUpdateReasons::LATEST_EVENT), "{received_reasons:?}");
            }
        );

        yield_now().await;

        // Then the stream gets quiet.
        assert!(room_info_notable_update_stream.is_empty());
    }
}
