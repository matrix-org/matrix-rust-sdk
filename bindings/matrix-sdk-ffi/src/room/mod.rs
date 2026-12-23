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

use std::{collections::HashMap, fs, path::PathBuf, pin::pin, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use matrix_sdk::{
    ComposerDraft as SdkComposerDraft, ComposerDraftType as SdkComposerDraftType,
    DraftAttachment as SdkDraftAttachment, DraftAttachmentContent, DraftThumbnail, EncryptionState,
    PredecessorRoom as SdkPredecessorRoom, RoomHeroWithProfile as SdkRoomHeroWithProfile,
    RoomMemberships, RoomState, SuccessorRoom as SdkSuccessorRoom,
    config::RequestConfig,
    deserialized_responses::{RawAnySyncOrStrippedState, TimelineEvent as SdkTimelineEvent},
    encryption::LocalTrust,
    room::{
        Room as SdkRoom, RoomMemberRole, edit::EditedContent, power_levels::RoomPowerLevelChanges,
    },
    send_queue::RoomSendQueueUpdate as SdkRoomSendQueueUpdate,
};
use matrix_sdk_common::{SendOutsideWasm, SyncOutsideWasm};
use matrix_sdk_ui::{
    timeline::{
        DefaultEventFilterOptions, RoomExt, TimelineBuilder, default_event_filter_with_options,
    },
    unable_to_decrypt_hook::UtdHookManager,
};
use mime::Mime;
use ruma::{
    EventId, Int, OwnedDeviceId, OwnedRoomOrAliasId, OwnedServerName, OwnedUserId, RoomAliasId,
    ServerName, UserId, assign,
    events::{
        AnyMessageLikeEventContent, AnySyncTimelineEvent, StateEventType,
        receipt::ReceiptThread as RumaReceiptThread,
        relation::RelationType as RumaRelationType,
        room::{
            MediaSource as RumaMediaSource, avatar::ImageInfo as RumaAvatarImageInfo,
            history_visibility::HistoryVisibility as RumaHistoryVisibility,
            join_rules::JoinRule as RumaJoinRule, message::RoomMessageEventContentWithoutRelation,
            retention::RoomRetentionEventContent,
        },
    },
};
use serde::Deserialize;
use serde_json::value::RawValue as RawJsonValue;
use tokio::sync::broadcast::error::RecvError;
use tracing::{error, warn};

use self::{power_levels::RoomPowerLevels, room_info::RoomInfo};
use crate::{
    TaskHandle,
    chunk_iterator::ChunkIterator,
    client::{JoinRule, RoomVisibility},
    error::{
        ClientError, LiveLocationError, MediaInfoError, NotYetImplemented, QueueWedgeError,
        RoomError,
    },
    event::TimelineEvent,
    identity_status_change::IdentityStatusChange,
    live_locations_observer::LiveLocationsObserver,
    room_member::{RoomMember, RoomMemberWithSenderInfo},
    room_preview::RoomPreview,
    ruma::{
        AudioInfo, FileInfo, ImageInfo, MediaSource, ThumbnailInfo, UserCall, UserStatus, VideoInfo,
    },
    runtime::get_runtime_handle,
    timeline::{
        AbstractProgress, LatestEventValue, ReceiptThread, ReceiptType, SendHandle, Timeline,
        UploadSource, UserReceipt,
        configuration::{TimelineConfiguration, TimelineFilter},
        threads::{ThreadListService, ThreadSubscription},
    },
    utils::{AsyncRuntimeDropped, u64_to_uint},
};

mod delayed_events;
mod image_packs;
mod message_like_events;
mod power_levels;
pub mod room_info;
#[cfg(feature = "unstable-msc4354")]
pub mod sticky_events;

#[derive(Debug, Clone, uniffi::Enum)]
pub enum Membership {
    Invited,
    Joined,
    Left,
    Knocked,
    Banned,
}

impl From<RoomState> for Membership {
    fn from(value: RoomState) -> Self {
        match value {
            RoomState::Invited => Membership::Invited,
            RoomState::Joined => Membership::Joined,
            RoomState::Left => Membership::Left,
            RoomState::Knocked => Membership::Knocked,
            RoomState::Banned => Membership::Banned,
        }
    }
}

#[derive(uniffi::Object)]
pub struct Room {
    pub(super) inner: AsyncRuntimeDropped<SdkRoom>,
    utd_hook_manager: Option<Arc<UtdHookManager>>,
}

impl Room {
    pub(crate) fn new(inner: SdkRoom, utd_hook_manager: Option<Arc<UtdHookManager>>) -> Self {
        Room { inner: AsyncRuntimeDropped::new(inner), utd_hook_manager }
    }
}

#[matrix_sdk_ffi_macros::export]
impl Room {
    /// Returns the room's name from the state event if available, otherwise
    /// compute a room name based on the room's nature (DM or not) and number of
    /// members.
    pub fn display_name(&self) -> Option<String> {
        Some(self.inner.cached_display_name()?.to_string())
    }

    /// The raw name as present in the room state event.
    pub fn raw_name(&self) -> Option<String> {
        self.inner.name()
    }

    pub fn topic(&self) -> Option<String> {
        self.inner.topic()
    }

    pub fn avatar_url(&self) -> Option<String> {
        self.inner.avatar_url().map(|m| m.to_string())
    }

    pub async fn is_direct(&self) -> bool {
        self.inner.is_direct().await.unwrap_or(false)
    }

    /// Whether the room can be publicly joined or not, based on its join rule.
    ///
    /// Can return `None` if the join rule state event is missing.
    pub fn is_public(&self) -> Option<bool> {
        self.inner.is_public()
    }

    pub fn is_space(&self) -> bool {
        self.inner.is_space()
    }

    /// If this room is tombstoned, return the “reference” to the successor room
    /// —i.e. the room replacing this one.
    ///
    /// A room is tombstoned if it has received a [`m.room.tombstone`] state
    /// event.
    ///
    /// [`m.room.tombstone`]: https://spec.matrix.org/v1.14/client-server-api/#mroomtombstone
    pub fn successor_room(&self) -> Option<SuccessorRoom> {
        self.inner.successor_room().map(Into::into)
    }

    /// If this room is the successor of a tombstoned room, return the
    /// “reference” to the predecessor room.
    ///
    /// A room is tombstoned if it has received a [`m.room.tombstone`] state
    /// event.
    ///
    /// To determine if a room is the successor of a tombstoned room, the
    /// [`m.room.create`] must have been received, **with** a `predecessor`
    /// field.
    ///
    /// [`m.room.tombstone`]: https://spec.matrix.org/v1.14/client-server-api/#mroomtombstone
    /// [`m.room.create`]: https://spec.matrix.org/v1.14/client-server-api/#mroomcreate
    pub fn predecessor_room(&self) -> Option<PredecessorRoom> {
        self.inner.predecessor_room().map(Into::into)
    }

    pub fn canonical_alias(&self) -> Option<String> {
        self.inner.canonical_alias().map(|a| a.to_string())
    }

    pub fn alternative_aliases(&self) -> Vec<String> {
        self.inner.alt_aliases().iter().map(|a| a.to_string()).collect()
    }

    /// Get the user who created the invite, if any.
    pub async fn inviter(&self) -> Result<Option<RoomMember>, ClientError> {
        let invite_details = self.inner.invite_details().await?;

        match invite_details.inviter {
            Some(inviter) => Ok(Some(inviter.try_into()?)),
            None => Ok(None),
        }
    }

    /// The room's current membership state.
    pub fn membership(&self) -> Membership {
        self.inner.state().into()
    }

    /// Returns the room heroes for this room.
    pub async fn heroes(&self) -> Vec<RoomHero> {
        self.inner.heroes().await.into_iter().map(Into::into).collect()
    }

    /// Is there a non expired membership with application "m.call" and scope
    /// "m.room" in this room.
    pub fn has_active_room_call(&self) -> bool {
        self.inner.has_active_room_call()
    }

    /// Returns a Vec of userId's that participate in the room call.
    ///
    /// MatrixRTC memberships with application "m.call" and scope "m.room" are
    /// considered. A user can occur twice if they join with two devices.
    /// convert to a set depending if the different users are required or the
    /// amount of sessions.
    ///
    /// The vector is ordered by oldest membership user to newest.
    pub fn active_room_call_participants(&self) -> Vec<String> {
        self.inner.active_room_call_participants().iter().map(|u| u.to_string()).collect()
    }

    /// Forces the currently active room key, which is used to encrypt messages,
    /// to be rotated.
    ///
    /// A new room key will be crated and shared with all the room members the
    /// next time a message will be sent. You don't have to call this method,
    /// room keys will be rotated automatically when necessary. This method is
    /// still useful for debugging purposes.
    pub async fn discard_room_key(&self) -> Result<(), ClientError> {
        self.inner.discard_room_key().await?;
        Ok(())
    }

    /// Create a timeline with a default configuration, i.e. a live timeline
    /// with read receipts and read marker tracking.
    pub async fn timeline(&self) -> Result<Arc<Timeline>, ClientError> {
        Ok(Timeline::new(self.inner.timeline().await?))
    }

    /// Build a new timeline instance with the given configuration.
    pub async fn timeline_with_configuration(
        &self,
        configuration: TimelineConfiguration,
    ) -> Result<Arc<Timeline>, ClientError> {
        let mut builder = matrix_sdk_ui::timeline::TimelineBuilder::new(&self.inner);

        builder = builder
            .with_focus(configuration.focus.try_into()?)
            .with_date_divider_mode(configuration.date_divider_mode.into())
            .track_read_marker_and_receipts(configuration.track_read_receipts);

        let options = DefaultEventFilterOptions::default()
            .with_custom_msgtypes(configuration.custom_msgtypes);

        match configuration.filter {
            TimelineFilter::All => {
                // No filter other than the default one.
                builder = builder.event_filter(move |event, room_version_id| {
                    default_event_filter_with_options(event, room_version_id, &options)
                });
            }

            TimelineFilter::OnlyMessage { types } => {
                builder = builder.event_filter(move |event, room_version_id| {
                    default_event_filter_with_options(event, room_version_id, &options)
                        && match event {
                            AnySyncTimelineEvent::MessageLike(msg) => {
                                match msg.original_content() {
                                    Some(AnyMessageLikeEventContent::RoomMessage(content)) => {
                                        types.contains(&content.msgtype.into())
                                    }
                                    _ => false,
                                }
                            }
                            _ => false,
                        }
                });
            }

            TimelineFilter::EventFilter { filter: event_filter } => {
                builder = builder.event_filter(move |event, room_version_id| {
                    // Always perform the default filter first
                    default_event_filter_with_options(event, room_version_id, &options)
                        && event_filter.filter(event)
                });
            }
        }

        if let Some(internal_id_prefix) = configuration.internal_id_prefix {
            builder = builder.with_internal_id_prefix(internal_id_prefix);
        }

        if configuration.report_utds {
            if let Some(utd_hook_manager) = self.utd_hook_manager.clone() {
                builder = builder.with_unable_to_decrypt_hook(utd_hook_manager);
            } else {
                return Err(ClientError::Generic { msg: "Failed creating timeline because the configuration is set to report UTDs but no hook manager is set".to_owned(), details: None });
            }
        }

        let timeline = builder.build().await?;

        Ok(Timeline::new(timeline))
    }

    pub fn id(&self) -> String {
        self.inner.room_id().to_string()
    }

    pub fn encryption_state(&self) -> EncryptionState {
        self.inner.encryption_state()
    }

    /// Checks whether the room is encrypted or not.
    ///
    /// **Note**: this info may not be reliable if you don't set up
    /// `m.room.encryption` as required state.
    async fn is_encrypted(&self) -> bool {
        self.inner
            .latest_encryption_state()
            .await
            .map(|state| state.is_encrypted())
            .unwrap_or(false)
    }

    async fn latest_event(&self) -> LatestEventValue {
        self.inner.latest_event().await.into()
    }

    pub async fn latest_encryption_state(&self) -> Result<EncryptionState, ClientError> {
        Ok(self.inner.latest_encryption_state().await?)
    }

    pub async fn members(&self) -> Result<Arc<RoomMembersIterator>, ClientError> {
        Ok(Arc::new(RoomMembersIterator::new(self.inner.members(RoomMemberships::empty()).await?)))
    }

    pub async fn members_no_sync(&self) -> Result<Arc<RoomMembersIterator>, ClientError> {
        Ok(Arc::new(RoomMembersIterator::new(
            self.inner.members_no_sync(RoomMemberships::empty()).await?,
        )))
    }

    /// Get the user IDs of the joined and invited members, without the service
    /// members. The current user is part of the result. Fetches the member list
    /// if it is not synced yet.
    pub async fn active_human_member_ids(&self) -> Result<Vec<String>, ClientError> {
        Ok(self
            .inner
            .human_member_ids(RoomMemberships::ACTIVE)
            .await?
            .into_iter()
            .map(String::from)
            .collect())
    }

    /// Same as [`Self::active_human_member_ids`], without a request to the
    /// homeserver, so members can be missing.
    pub async fn active_human_member_ids_no_sync(&self) -> Result<Vec<String>, ClientError> {
        Ok(self
            .inner
            .human_member_ids_no_sync(RoomMemberships::ACTIVE)
            .await?
            .into_iter()
            .map(String::from)
            .collect())
    }

    pub async fn member(&self, user_id: String) -> Result<RoomMember, ClientError> {
        let user_id = UserId::parse(&*user_id)?;
        let member = self.inner.get_member(&user_id).await?.context("User not found")?;
        Ok(member.try_into().context("Unknown state membership")?)
    }

    pub async fn member_avatar_url(&self, user_id: String) -> Result<Option<String>, ClientError> {
        let user_id = UserId::parse(&*user_id)?;
        let member = self.inner.get_member(&user_id).await?.context("User not found")?;
        let avatar_url_string = member.avatar_url().map(|m| m.to_string());
        Ok(avatar_url_string)
    }

    pub async fn member_display_name(
        &self,
        user_id: String,
    ) -> Result<Option<String>, ClientError> {
        let user_id = UserId::parse(&*user_id)?;
        let member = self.inner.get_member(&user_id).await?.context("User not found")?;
        let avatar_url_string = member.display_name().map(|m| m.to_owned());
        Ok(avatar_url_string)
    }

    pub async fn set_own_member_display_name(
        &self,
        display_name: Option<String>,
    ) -> Result<(), ClientError> {
        self.inner.set_own_member_display_name(display_name).await?;
        Ok(())
    }

    /// Get the membership details for the current user.
    ///
    /// Returns:
    ///     - If the user was present in the room, a
    ///       [`matrix_sdk::room::RoomMemberWithSenderInfo`] containing both the
    ///       user info and the member info of the sender of the `m.room.member`
    ///       event.
    ///     - If the current user is not present, an error.
    pub async fn member_with_sender_info(
        &self,
        user_id: String,
    ) -> Result<RoomMemberWithSenderInfo, ClientError> {
        let user_id = UserId::parse(&*user_id)?;
        self.inner.member_with_sender_info(&user_id).await?.try_into()
    }

    pub async fn room_info(&self) -> Result<RoomInfo, ClientError> {
        RoomInfo::new(&self.inner).await
    }

    pub fn subscribe_to_room_info_updates(
        self: Arc<Self>,
        listener: Box<dyn RoomInfoListener>,
    ) -> Arc<TaskHandle> {
        let mut subscriber = self.inner.subscribe_info();
        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            while subscriber.next().await.is_some() {
                match self.room_info().await {
                    Ok(room_info) => listener.call(room_info),
                    Err(e) => {
                        error!("Failed to compute new RoomInfo: {e}");
                    }
                }
            }
        })))
    }

    /// Subscribe to changes of the effective message retention policy of this
    /// room ([MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)).
    ///
    /// The listener is first called with the current effective retention
    /// policy, then whenever it changes, either because the cached homeserver
    /// retention configuration was updated or because the room's
    /// `m.room.retention` state event changed.
    ///
    /// This never makes a request to the homeserver. The policy is `None` while
    /// the homeserver's retention configuration was never fetched.
    pub fn subscribe_to_effective_retention(
        &self,
        listener: Box<dyn EffectiveRetentionListener>,
    ) -> Arc<TaskHandle> {
        let stream = self.inner.subscribe_to_effective_retention();
        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let mut stream = pin!(stream);
            while let Some(retention) = stream.next().await {
                listener.call(retention.map(Into::into));
            }
        })))
    }

    pub async fn set_is_favourite(
        &self,
        is_favourite: bool,
        tag_order: Option<f64>,
    ) -> Result<(), ClientError> {
        self.inner.set_is_favourite(is_favourite, tag_order).await?;
        Ok(())
    }

    pub async fn set_is_low_priority(
        &self,
        is_low_priority: bool,
        tag_order: Option<f64>,
    ) -> Result<(), ClientError> {
        self.inner.set_is_low_priority(is_low_priority, tag_order).await?;
        Ok(())
    }

    /// Send a raw event to the room.
    ///
    /// # Arguments
    ///
    /// * `event_type` - The type of the event to send.
    ///
    /// * `content` - The content of the event to send encoded as JSON string.
    ///
    /// * `request_config_override` - Overrides the client's request config for
    ///   this request. Fields that are not set keep the client's values.
    ///
    /// Returns the event ID of the newly sent event.
    #[uniffi::method(default(request_config_override = None))]
    pub async fn send_raw(
        &self,
        event_type: String,
        content: String,
        request_config_override: Option<RequestConfigOverride>,
    ) -> Result<String, ClientError> {
        let content_json: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| ClientError::Generic {
                msg: format!("Failed to parse JSON: {e}"),
                details: Some(format!("{e:?}")),
            })?;

        let mut request = self.inner.send_raw(&event_type, content_json);
        if let Some(request_config_override) = request_config_override {
            request = request.with_request_config(
                request_config_override.apply_to(self.inner.client().request_config()),
            );
        }
        let response = request.await?;

        Ok(response.response.event_id.to_string())
    }

    /// Send a raw state event to the room.
    ///
    /// # Arguments
    ///
    /// - `event_type` - The type of the state event to send (e.g.
    ///   `"m.room.name"` or a custom type).
    ///
    /// - `state_key` - A unique key which defines the overwriting semantics for
    ///   this piece of room state. This is often an empty string.
    ///
    /// - `content` - The content of the state event encoded as a JSON string.
    ///
    /// - `request_config_override` - Overrides the client's request config for
    ///   this request. Fields that are not set keep the client's values.
    ///
    /// Returns the event ID of the newly created state event.
    #[uniffi::method(default(request_config_override = None))]
    pub async fn send_state_event_raw(
        &self,
        event_type: String,
        state_key: String,
        content: String,
        request_config_override: Option<RequestConfigOverride>,
    ) -> Result<String, ClientError> {
        let content_json: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| ClientError::Generic {
                msg: format!("Failed to parse JSON: {e}"),
                details: Some(format!("{e:?}")),
            })?;

        let mut request = self.inner.send_state_event_raw(&event_type, &state_key, content_json);
        if let Some(request_config_override) = request_config_override {
            request = request.with_request_config(
                request_config_override.apply_to(self.inner.client().request_config()),
            );
        }
        let response = request.await?;

        Ok(response.event_id.to_string())
    }

    /// The current room state events of the given type, one per state key.
    ///
    /// # Arguments
    ///
    /// - `event_type` - The type of the state events to read. For a type that
    ///   has no variant of its own, build one from its string representation
    ///   with `stateEventTypeFromString("com.example.custom")`.
    ///
    /// Only the state the sync asked for is stored locally, so for a custom
    /// event type this is empty unless that type is part of the sliding sync
    /// `required_state`.
    pub async fn state_events(
        &self,
        event_type: StateEventType,
    ) -> Result<Vec<RoomStateEvent>, ClientError> {
        let events = self.inner.get_state_events(event_type).await?;

        Ok(to_state_events(events))
    }

    /// Subscribe to the room state events of the given type.
    ///
    /// The listener is called with the full current list of state events of
    /// that type, one per state key, immediately and then after every sync that
    /// changed any of them. All the changes of one sync are reported as a
    /// single snapshot.
    ///
    /// Use the returned [`TaskHandle`] to cancel the subscription.
    ///
    /// # Arguments
    ///
    /// - `event_type` - The type of the state events to listen to. For a type
    ///   that has no variant of its own, build one from its string
    ///   representation with `stateEventTypeFromString("com.example.custom")`.
    pub fn subscribe_to_state_events(
        self: Arc<Self>,
        event_type: StateEventType,
        listener: Box<dyn RoomStateEventsListener>,
    ) -> Arc<TaskHandle> {
        let snapshots = self.inner.subscribe_to_state_events(event_type);

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let mut snapshots = pin!(snapshots);

            while let Some(snapshot) = snapshots.next().await {
                match snapshot {
                    Ok(events) => listener.on_update(to_state_events(events)),
                    Err(error) => error!("Failed to read the room state: {error}"),
                }
            }
        })))
    }

    /// Subscribe to the updates of this room's members.
    ///
    /// The listener is called whenever something happened that may change the
    /// members returned by [`Room::members_no_sync`]:
    ///
    /// - an `m.room.member` state event is received in a sync response,
    /// - an `m.room.power_levels` state event is received in a sync response,
    ///   as it changes the members' power levels and roles,
    /// - the global profile of one of the members changes,
    /// - the whole list of members is reloaded from the homeserver.
    ///
    /// The listener carries no payload: the members should be reloaded with
    /// [`Room::members_no_sync`] when it is called. A reload may find that
    /// nothing changed.
    ///
    /// This is a simple substitution for the lack of a reactive room members
    /// API.
    ///
    /// Use the returned [`TaskHandle`] to cancel the subscription.
    pub fn subscribe_to_members_updates(
        self: Arc<Self>,
        listener: Box<dyn RoomMembersUpdatesListener>,
    ) -> Arc<TaskHandle> {
        let mut updates = self.inner.room_member_updates_sender.subscribe();

        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            loop {
                match updates.recv().await {
                    Ok(_) => listener.on_update(),
                    // Missed updates may have changed the members too.
                    Err(RecvError::Lagged(_)) => listener.on_update(),
                    Err(RecvError::Closed) => break,
                }
            }
        })))
    }

    /// Redacts an event from the room.
    ///
    /// # Arguments
    ///
    /// - `event_id` - The ID of the event to redact
    /// - `reason` - The reason for the event being redacted (optional). its
    ///   transaction ID (optional). If not given one is created.
    pub async fn redact(
        &self,
        event_id: String,
        reason: Option<String>,
    ) -> Result<(), ClientError> {
        let event_id = EventId::parse(event_id)?;
        self.inner.redact(&event_id, reason.as_deref(), None).await?;
        Ok(())
    }

    pub fn active_members_count(&self) -> u64 {
        self.inner.active_members_count()
    }

    pub fn invited_members_count(&self) -> u64 {
        self.inner.invited_members_count()
    }

    pub fn joined_members_count(&self) -> u64 {
        self.inner.joined_members_count()
    }

    /// Reports an event from the room.
    ///
    /// # Arguments
    ///
    /// - `event_id` - The ID of the event to report
    /// - `reason` - The reason for the event being reported (optional).
    /// - `score` - The score to rate this content as where -100 is most
    ///   offensive and 0 is inoffensive (optional).
    pub async fn report_content(
        &self,
        event_id: String,
        reason: Option<String>,
    ) -> Result<(), ClientError> {
        self.inner.report_content(EventId::parse(event_id)?, reason).await?;

        Ok(())
    }

    /// Reports a room as inappropriate to the server. The caller is not
    /// required to be joined to the room to report it.
    ///
    /// # Arguments
    ///
    /// - `reason` - The reason the room is being reported.
    ///
    /// # Errors
    ///
    /// Returns an error if the room is not found or on rate limit
    pub async fn report_room(&self, reason: String) -> Result<(), ClientError> {
        self.inner.report_room(reason).await?;

        Ok(())
    }

    /// Ignores a user.
    ///
    /// # Arguments
    ///
    /// * `user_id` - The ID of the user to ignore.
    pub async fn ignore_user(&self, user_id: String) -> Result<(), ClientError> {
        let user_id = UserId::parse(user_id)?;
        self.inner.client().account().ignore_user(&user_id).await?;
        Ok(())
    }

    /// Leave this room.
    ///
    /// Only invited and joined rooms can be left.
    pub async fn leave(&self) -> Result<(), ClientError> {
        self.inner.leave().await?;
        Ok(())
    }

    /// Join this room.
    ///
    /// Only invited and left rooms can be joined via this method.
    pub async fn join(&self) -> Result<(), ClientError> {
        self.inner.join().await?;
        Ok(())
    }

    /// Sets a new name to the room.
    pub async fn set_name(&self, name: String) -> Result<(), ClientError> {
        self.inner.set_name(name).await?;
        Ok(())
    }

    /// Sets a new topic in the room.
    pub async fn set_topic(&self, topic: String) -> Result<(), ClientError> {
        self.inner.set_room_topic(&topic).await?;
        Ok(())
    }

    /// Upload and set the room's avatar.
    ///
    /// This will upload the data produced by the reader to the homeserver's
    /// content repository, and set the room's avatar to the MXC URI for the
    /// uploaded file.
    ///
    /// # Arguments
    ///
    /// - `mime_type` - The mime description of the avatar, for example
    ///   image/jpeg
    /// - `data` - The raw data that will be uploaded to the homeserver's
    ///   content repository
    /// - `media_info` - The media info used as avatar image info.
    pub async fn upload_avatar(
        &self,
        mime_type: String,
        data: Vec<u8>,
        media_info: Option<ImageInfo>,
    ) -> Result<(), ClientError> {
        let mime: Mime = mime_type.parse()?;
        self.inner
            .upload_avatar(
                &mime,
                data,
                media_info
                    .map(TryInto::try_into)
                    .transpose()
                    .map_err(|_| RoomError::InvalidMediaInfo)?,
            )
            .await?;
        Ok(())
    }

    /// Removes the current room avatar
    pub async fn remove_avatar(&self) -> Result<(), ClientError> {
        self.inner.remove_avatar().await?;
        Ok(())
    }

    pub async fn invite_user_by_id(&self, user_id: String) -> Result<(), ClientError> {
        let user =
            <&UserId>::try_from(user_id.as_str()).context("Could not create user from string")?;
        self.inner.invite_user_by_id(user).await?;
        Ok(())
    }

    pub async fn ban_user(
        &self,
        user_id: String,
        reason: Option<String>,
    ) -> Result<(), ClientError> {
        let user_id = UserId::parse(&user_id)?;
        Ok(self.inner.ban_user(&user_id, reason.as_deref()).await?)
    }

    pub async fn unban_user(
        &self,
        user_id: String,
        reason: Option<String>,
    ) -> Result<(), ClientError> {
        let user_id = UserId::parse(&user_id)?;
        Ok(self.inner.unban_user(&user_id, reason.as_deref()).await?)
    }

    pub async fn kick_user(
        &self,
        user_id: String,
        reason: Option<String>,
    ) -> Result<(), ClientError> {
        let user_id = UserId::parse(&user_id)?;
        Ok(self.inner.kick_user(&user_id, reason.as_deref()).await?)
    }

    pub fn own_user_id(&self) -> String {
        self.inner.own_user_id().to_string()
    }

    pub async fn typing_notice(&self, is_typing: bool) -> Result<(), ClientError> {
        Ok(self.inner.typing_notice(is_typing).await?)
    }

    pub fn subscribe_to_typing_notifications(
        self: Arc<Self>,
        listener: Box<dyn TypingNotificationsListener>,
    ) -> Arc<TaskHandle> {
        Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let (_event_handler_drop_guard, mut subscriber) =
                self.inner.subscribe_to_typing_notifications();
            while let Ok(typing_user_ids) = subscriber.recv().await {
                let typing_user_ids =
                    typing_user_ids.into_iter().map(|user_id| user_id.to_string()).collect();
                listener.call(typing_user_ids);
            }
        })))
    }

    pub async fn subscribe_to_identity_status_changes(
        &self,
        listener: Box<dyn IdentityStatusChangeListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let room = self.inner.clone();

        let status_changes = room.subscribe_to_identity_status_changes().await?;

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let mut status_changes = pin!(status_changes);
            while let Some(identity_status_changes) = status_changes.next().await {
                listener.call(
                    identity_status_changes
                        .into_iter()
                        .map(|change| {
                            let user_id = change.user_id.to_string();
                            IdentityStatusChange { user_id, changed_to: change.changed_to }
                        })
                        .collect(),
                );
            }
        }))))
    }

    /// Set (or unset) a flag on the room to indicate that the user has
    /// explicitly marked it as unread.
    pub async fn set_unread_flag(&self, new_value: bool) -> Result<(), ClientError> {
        Ok(self.inner.set_unread_flag(new_value).await?)
    }

    /// Mark a room as read, by attaching a read receipt on the latest event.
    ///
    /// Note: this does NOT unset the unread flag; it's the caller's
    /// responsibility to do so, if need be.
    pub async fn mark_as_read(&self, receipt_type: ReceiptType) -> Result<(), ClientError> {
        let timeline = TimelineBuilder::new(&self.inner).build().await?;

        timeline.mark_as_read(receipt_type.into()).await?;
        Ok(())
    }

    /// Load the receipt of the given type for the given user in this room,
    /// optionally scoped to a thread.
    ///
    /// The receipt is read from the local store, which is fed by sync, so it
    /// also reflects receipts sent by the user's other devices. Returns `None`
    /// if the user has no matching receipt in this room.
    ///
    /// Note: [`ReceiptType::FullyRead`] is a marker, not an event receipt, and
    /// is rejected.
    pub async fn load_user_receipt(
        &self,
        receipt_type: ReceiptType,
        thread: ReceiptThread,
        user_id: String,
    ) -> Result<Option<UserReceipt>, ClientError> {
        let user_id = UserId::parse(&*user_id)?;

        Ok(self
            .inner
            .load_user_receipt(receipt_type.try_into()?, &thread.try_into()?, &user_id)
            .await?
            .map(|(event_id, receipt)| UserReceipt {
                event_id: event_id.to_string(),
                receipt: receipt.into(),
            }))
    }

    /// Send a single receipt of the given type for the given event, optionally
    /// scoped to a thread.
    ///
    /// This allows sending receipts for events without instantiating the
    /// [`Timeline`] they belong to, e.g. marking a thread as read from its root
    /// and latest event ids. Note that this won't check whether sending the
    /// receipt is necessary or valid (i.e. it can move a receipt backwards);
    /// prefer [`crate::Timeline::send_read_receipt`] when a timeline is
    /// available.
    pub async fn send_single_receipt(
        &self,
        receipt_type: ReceiptType,
        thread: ReceiptThread,
        event_id: String,
    ) -> Result<(), ClientError> {
        let event_id = EventId::parse(event_id)?;

        self.inner.send_single_receipt(receipt_type.into(), thread.try_into()?, event_id).await?;

        Ok(())
    }

    /// Mark a room as fully read, by attaching a read receipt to the provided
    /// `event_id`.
    ///
    /// **Warning:** using this method is **NOT** recommended, as providing the
    /// latest event id can cause incorrect read receipts. This method won't
    /// check if sending the read receipt is necessary or valid. It should
    /// _only_ be used when some constraint prevents you from instantiating a
    /// [`Timeline`]. For any other case use [`Timeline::mark_as_read`] instead.
    pub async fn mark_as_fully_read_unchecked(&self, event_id: String) -> Result<(), ClientError> {
        let event_id = EventId::parse(event_id)?;

        self.inner
            .send_single_receipt(
                ReceiptType::FullyRead.into(),
                RumaReceiptThread::Unthreaded,
                event_id,
            )
            .await?;

        Ok(())
    }

    pub async fn get_power_levels(&self) -> Result<Arc<RoomPowerLevels>, ClientError> {
        let power_levels = self.inner.power_levels().await.map_err(matrix_sdk::Error::from)?;
        Ok(Arc::new(RoomPowerLevels::new(power_levels, self.inner.own_user_id().to_owned())))
    }

    pub async fn apply_power_level_changes(
        &self,
        changes: RoomPowerLevelChanges,
    ) -> Result<(), ClientError> {
        self.inner.apply_power_level_changes(changes).await?;
        Ok(())
    }

    pub async fn update_power_levels_for_users(
        &self,
        updates: Vec<UserPowerLevelUpdate>,
    ) -> Result<(), ClientError> {
        let updates = updates
            .iter()
            .map(|update| {
                let user_id: &UserId = update.user_id.as_str().try_into()?;
                let power_level = Int::new(update.power_level).context("Invalid power level")?;
                Ok((user_id, power_level))
            })
            .collect::<Result<Vec<_>>>()?;

        self.inner.update_power_levels(updates).await.map_err(ClientError::from_err)?;
        Ok(())
    }

    pub async fn suggested_role_for_user(
        &self,
        user_id: String,
    ) -> Result<RoomMemberRole, ClientError> {
        let user_id = UserId::parse(&user_id)?;
        Ok(self.inner.get_suggested_user_role(&user_id).await?)
    }

    pub async fn reset_power_levels(&self) -> Result<Arc<RoomPowerLevels>, ClientError> {
        Ok(Arc::new(RoomPowerLevels::new(
            self.inner.reset_power_levels().await?,
            self.inner.own_user_id().to_owned(),
        )))
    }

    pub async fn matrix_to_permalink(&self) -> Result<String, ClientError> {
        Ok(self.inner.matrix_to_permalink().await?.to_string())
    }

    pub async fn matrix_to_event_permalink(&self, event_id: String) -> Result<String, ClientError> {
        let event_id = EventId::parse(event_id)?;
        Ok(self.inner.matrix_to_event_permalink(event_id).await?.to_string())
    }

    /// Get a `matrix:` URI permalink to this room.
    ///
    /// If `join` is true, the URI will contain the `action=join` parameter.
    pub async fn matrix_permalink(&self, join: bool) -> Result<String, ClientError> {
        Ok(self.inner.matrix_permalink(join).await?.to_string())
    }

    /// Get a `matrix:` URI permalink to an event in this room.
    pub async fn matrix_event_permalink(&self, event_id: String) -> Result<String, ClientError> {
        let event_id = EventId::parse(event_id)?;
        Ok(self.inner.matrix_event_permalink(event_id).await?.to_string())
    }

    /// Returns whether the send queue for that particular room is enabled or
    /// not.
    pub fn is_send_queue_enabled(&self) -> bool {
        self.inner.send_queue().is_enabled()
    }

    /// Enable or disable the send queue for that particular room.
    pub fn enable_send_queue(&self, enable: bool) {
        self.inner.send_queue().set_enabled(enable);
    }

    /// Subscribe to all send queue updates in this room.
    ///
    /// The given listener will be immediately called with
    /// `RoomSendQueueUpdate::NewLocalEvent` for each local echo existing in the
    /// queue.
    pub async fn subscribe_to_send_queue_updates(
        &self,
        listener: Box<dyn SendQueueListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let q = self.inner.send_queue();
        let (local_echoes, mut subscriber) = q.subscribe().await?;

        for local_echo in local_echoes {
            listener.on_update(RoomSendQueueUpdate::NewLocalEvent {
                transaction_id: local_echo.transaction_id.into(),
            });
        }

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            loop {
                match subscriber.recv().await {
                    Ok(update) => match update.try_into() {
                        Ok(update) => listener.on_update(update),
                        Err(err) => error!("error when converting send queue update: {err}"),
                    },
                    Err(err) => error!("error when listening for send queue updates: {err}"),
                }
            }
        }))))
    }

    /// Store the given `ComposerDraft` in the state store using the current
    /// room id, as identifier.
    pub async fn save_composer_draft(
        &self,
        draft: ComposerDraft,
        thread_root: Option<String>,
    ) -> Result<(), ClientError> {
        let thread_root = thread_root.map(EventId::parse).transpose()?;
        Ok(self.inner.save_composer_draft(draft.try_into()?, thread_root.as_deref()).await?)
    }

    /// Retrieve the `ComposerDraft` stored in the state store for this room.
    pub async fn load_composer_draft(
        &self,
        thread_root: Option<String>,
    ) -> Result<Option<ComposerDraft>, ClientError> {
        let thread_root = thread_root.map(EventId::parse).transpose()?;
        Ok(self.inner.load_composer_draft(thread_root.as_deref()).await?.map(Into::into))
    }

    /// Remove the `ComposerDraft` stored in the state store for this room.
    pub async fn clear_composer_draft(
        &self,
        thread_root: Option<String>,
    ) -> Result<(), ClientError> {
        let thread_root = thread_root.map(EventId::parse).transpose()?;
        Ok(self.inner.clear_composer_draft(thread_root.as_deref()).await?)
    }

    /// Edit an event given its event id.
    ///
    /// Useful outside the context of a timeline, or when a timeline doesn't
    /// have the full content of an event.
    pub async fn edit(
        &self,
        event_id: String,
        new_content: Arc<RoomMessageEventContentWithoutRelation>,
    ) -> Result<(), ClientError> {
        let event_id = EventId::parse(event_id)?;

        let replacement_event = self
            .inner
            .make_edit_event(&event_id, EditedContent::RoomMessage((*new_content).clone()))
            .await?;

        self.inner.send_queue().send(replacement_event).await?;
        Ok(())
    }

    /// Remove verification requirements for the given users and resend messages
    /// that failed to send because their identities were no longer verified (in
    /// response to
    /// `SessionRecipientCollectionError::VerifiedUserChangedIdentity`)
    ///
    /// # Arguments
    ///
    /// - `user_ids` - The list of users identifiers received in the error
    /// - `transaction_id` - The send queue transaction identifier of the local
    ///   echo the send error applies to
    pub async fn withdraw_verification_and_resend(
        &self,
        user_ids: Vec<String>,
        send_handle: Arc<SendHandle>,
    ) -> Result<(), ClientError> {
        let user_ids: Vec<OwnedUserId> =
            user_ids.iter().map(UserId::parse).collect::<Result<_, _>>()?;

        let encryption = self.inner.client().encryption();

        for user_id in user_ids {
            if let Some(user_identity) = encryption.get_user_identity(&user_id).await? {
                user_identity.withdraw_verification().await?;
            }
        }

        send_handle.try_resend().await?;

        Ok(())
    }

    /// Set the local trust for the given devices to `LocalTrust::Ignored` and
    /// resend messages that failed to send because said devices are unverified
    /// (in response to
    /// `SessionRecipientCollectionError::VerifiedUserHasUnsignedDevice`).
    ///
    /// # Arguments
    ///
    /// - `devices` - The map of users identifiers to device identifiers
    ///   received in the error
    /// - `transaction_id` - The send queue transaction identifier of the local
    ///   echo the send error applies to
    pub async fn ignore_device_trust_and_resend(
        &self,
        devices: HashMap<String, Vec<String>>,
        send_handle: Arc<SendHandle>,
    ) -> Result<(), ClientError> {
        let encryption = self.inner.client().encryption();

        for (user_id, device_ids) in devices.iter() {
            let user_id = UserId::parse(user_id)?;

            for device_id in device_ids {
                let device_id: OwnedDeviceId = device_id.as_str().into();

                if let Some(device) = encryption.get_device(&user_id, &device_id).await? {
                    device.set_local_trust(LocalTrust::Ignored).await?;
                }
            }
        }

        send_handle.try_resend().await?;

        Ok(())
    }

    /// Subscribes to requests to join this room (knock member events), using a
    /// `listener` to be notified of the changes.
    ///
    /// The current requests to join the room will be emitted immediately when
    /// subscribing, along with a [`TaskHandle`] to cancel the subscription.
    pub async fn subscribe_to_knock_requests(
        self: Arc<Self>,
        listener: Box<dyn KnockRequestsListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let (stream, seen_ids_cleanup_handle) = self.inner.subscribe_to_knock_requests().await?;

        let handle = Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let mut stream = pin!(stream);
            while let Some(requests) = stream.next().await {
                listener.call(requests.into_iter().map(Into::into).collect());
            }
            // Cancel the seen ids cleanup task
            seen_ids_cleanup_handle.abort();
        })));

        Ok(handle)
    }

    /// Update the canonical alias of the room.
    ///
    /// Note that publishing the alias in the room directory is done separately.
    pub async fn update_canonical_alias(
        &self,
        alias: Option<String>,
        alt_aliases: Vec<String>,
    ) -> Result<(), ClientError> {
        let new_alias = alias.map(TryInto::try_into).transpose()?;
        let new_alt_aliases =
            alt_aliases.into_iter().map(RoomAliasId::parse).collect::<Result<_, _>>()?;
        self.inner
            .privacy_settings()
            .update_canonical_alias(new_alias, new_alt_aliases)
            .await
            .map_err(Into::into)
    }

    /// Publish a new room alias for this room in the room directory.
    ///
    /// Returns:
    ///
    /// - `true` if the room alias didn't exist and it's now published.
    /// - `false` if the room alias was already present so it couldn't be
    ///   published.
    pub async fn publish_room_alias_in_room_directory(
        &self,
        alias: String,
    ) -> Result<bool, ClientError> {
        let new_alias = RoomAliasId::parse(alias)?;
        self.inner
            .privacy_settings()
            .publish_room_alias_in_room_directory(&new_alias)
            .await
            .map_err(Into::into)
    }

    /// Remove an existing room alias for this room in the room directory.
    ///
    /// Returns:
    ///
    /// - `true` if the room alias was present and it's now removed from the
    ///   room directory.
    /// - `false` if the room alias didn't exist so it couldn't be removed.
    pub async fn remove_room_alias_from_room_directory(
        &self,
        alias: String,
    ) -> Result<bool, ClientError> {
        let alias = RoomAliasId::parse(alias)?;
        self.inner
            .privacy_settings()
            .remove_room_alias_from_room_directory(&alias)
            .await
            .map_err(Into::into)
    }

    /// Enable End-to-end encryption in this room.
    pub async fn enable_encryption(&self) -> Result<(), ClientError> {
        self.inner.enable_encryption().await.map_err(Into::into)
    }

    /// Update room history visibility for this room.
    pub async fn update_history_visibility(
        &self,
        visibility: RoomHistoryVisibility,
    ) -> Result<(), ClientError> {
        let visibility: RumaHistoryVisibility = visibility.try_into()?;
        self.inner
            .privacy_settings()
            .update_room_history_visibility(visibility)
            .await
            .map_err(Into::into)
    }

    /// Update the join rule for this room.
    pub async fn update_join_rules(&self, new_rule: JoinRule) -> Result<(), ClientError> {
        let new_rule: RumaJoinRule = new_rule.try_into()?;
        self.inner.privacy_settings().update_join_rule(new_rule).await.map_err(Into::into)
    }

    /// Update the room's visibility in the room directory.
    pub async fn update_room_visibility(
        &self,
        visibility: RoomVisibility,
    ) -> Result<(), ClientError> {
        self.inner
            .privacy_settings()
            .update_room_visibility(visibility.into())
            .await
            .map_err(Into::into)
    }

    /// Returns the visibility for this room in the room directory.
    ///
    /// [Public](`RoomVisibility::Public`) rooms are listed in the room
    /// directory and can be found using it.
    pub async fn get_room_visibility(&self) -> Result<RoomVisibility, ClientError> {
        let visibility = self.inner.privacy_settings().get_room_visibility().await?;
        Ok(visibility.into())
    }

    /// Start the current users live location share in the room.
    pub async fn start_live_location_share(
        &self,
        duration_millis: u64,
    ) -> Result<String, ClientError> {
        let response = self.inner.start_live_location_share(duration_millis, None).await?;
        Ok(response.event_id.into())
    }

    /// Stop the current users live location share in the room.
    pub async fn stop_live_location_share(&self) -> Result<(), LiveLocationError> {
        self.inner.stop_live_location_share().await?;
        Ok(())
    }

    /// Send the current users live location beacon in the room.
    pub async fn send_live_location(&self, geo_uri: String) -> Result<(), LiveLocationError> {
        self.inner.send_location_beacon(geo_uri).await?;
        Ok(())
    }

    /// Declines a call (and stop ringing).
    ///
    /// # Arguments
    ///
    /// - `rtc_notification_event_id` - the event id of the m.rtc.notification
    ///   event.
    pub async fn decline_call(&self, rtc_notification_event_id: String) -> Result<(), ClientError> {
        let parsed_id = EventId::parse(rtc_notification_event_id.as_str())?;

        let content = self.inner.make_decline_call_event(&parsed_id).await?;

        self.inner.send_queue().send(content.into()).await?;

        Ok(())
    }

    /// Subscribes to call decline for a currently ringing call, using a
    /// `listener` to be notified when someone declines.
    ///
    /// Will error if `rtc_notification_event_id` is not a valid event id. Use
    /// the [`TaskHandle`] to cancel the subscription.
    pub fn subscribe_to_call_decline_events(
        self: Arc<Self>,
        rtc_notification_event_id: String,
        listener: Box<dyn CallDeclineListener>,
    ) -> Result<Arc<TaskHandle>, ClientError> {
        let parsed_id = EventId::parse(rtc_notification_event_id.as_str())?;

        Ok(Arc::new(TaskHandle::new(get_runtime_handle().spawn(async move {
            let (_event_handler_drop_guard, mut subscriber) =
                self.inner.subscribe_to_call_decline_events(&parsed_id);

            while let Ok(user_id) = subscriber.recv().await {
                listener.call(user_id.to_string());
            }
        }))))
    }

    /// Returns the active live location shares for this room.
    ///
    /// The returned [`LiveLocationsObserver`] object tracks which users are
    /// currently sharing their live location. It keeps the underlying event
    /// handlers registered — and therefore the share list up-to-date — for as
    /// long as it is alive. Call [`LiveLocationsObserver::subscribe`] on it to
    /// receive an initial snapshot and a stream of incremental updates.
    pub async fn live_locations_observer(&self) -> Arc<LiveLocationsObserver> {
        let inner = self.inner.live_locations_observer().await;
        Arc::new(LiveLocationsObserver::new(inner))
    }

    /// Forget this room.
    ///
    /// This communicates to the homeserver that it should forget the room.
    ///
    /// Only left or banned-from rooms can be forgotten.
    pub async fn forget(&self) -> Result<(), ClientError> {
        self.inner.forget().await?;
        Ok(())
    }

    /// Builds a `RoomPreview` from a room list item. This is intended for
    /// invited, knocked or banned rooms.
    async fn preview_room(&self, via: Vec<String>) -> Result<Arc<RoomPreview>, ClientError> {
        // Validate parameters first.
        let server_names: Vec<OwnedServerName> = via
            .into_iter()
            .map(|server| ServerName::parse(server).map_err(ClientError::from))
            .collect::<Result<_, ClientError>>()?;

        // Do the thing.
        let client = self.inner.client();
        let (room_or_alias_id, mut server_names) = if let Some(alias) = self.inner.canonical_alias()
        {
            let room_or_alias_id: OwnedRoomOrAliasId = alias.into();
            (room_or_alias_id, Vec::new())
        } else {
            let room_or_alias_id: OwnedRoomOrAliasId = self.inner.room_id().to_owned().into();
            (room_or_alias_id, server_names)
        };

        // If no server names are provided and the room's membership is invited,
        // add the server name from the sender's user id as a fallback value
        if server_names.is_empty()
            && let Ok(invite_details) = self.inner.invite_details().await
            && let Some(inviter) = invite_details.inviter
        {
            server_names.push(inviter.user_id().server_name().to_owned());
        }

        let room_preview = client.get_room_preview(&room_or_alias_id, server_names).await?;

        Ok(Arc::new(RoomPreview::new(AsyncRuntimeDropped::new(client), room_preview)))
    }

    /// Set a MSC4306 subscription to a thread in this room, based on the thread
    /// root event id.
    ///
    /// If `subscribed` is `true`, it will subscribe to the thread, with a
    /// precision that the subscription was manually requested by the user (i.e.
    /// not automatic).
    ///
    /// If the thread was already subscribed to (resp. unsubscribed from), while
    /// trying to subscribe to it (resp. unsubscribe from it), it will do
    /// nothing, i.e. subscribing (resp. unsubscribing) to a thread is an
    /// idempotent operation.
    pub async fn set_thread_subscription(
        &self,
        thread_root_event_id: String,
        subscribed: bool,
    ) -> Result<(), ClientError> {
        let thread_root = EventId::parse(thread_root_event_id)?;
        if subscribed {
            // This is a manual subscription.
            let automatic = None;
            self.inner.subscribe_thread(thread_root, automatic).await?;
        } else {
            self.inner.unsubscribe_thread(thread_root).await?;
        }
        Ok(())
    }

    /// Return the current MSC4306 thread subscription for the given thread root
    /// in this room.
    ///
    /// Returns `None` if the thread doesn't exist, or isn't subscribed to, or
    /// the server can't handle MSC4306; otherwise, returns the thread
    /// subscription status.
    pub async fn fetch_thread_subscription(
        &self,
        thread_root_event_id: String,
    ) -> Result<Option<ThreadSubscription>, ClientError> {
        let thread_root = EventId::parse(thread_root_event_id)?;
        Ok(self
            .inner
            .fetch_thread_subscription(thread_root)
            .await?
            .map(|sub| ThreadSubscription { automatic: sub.automatic }))
    }

    /// Creates a new [`ThreadListService`] for this room.
    ///
    /// The returned service provides a reactive, paginated list of thread roots
    /// for the room. Use [`ThreadListService::paginate`] to load pages and
    /// [`ThreadListService::subscribe_to_items_updates`] /
    /// [`ThreadListService::subscribe_to_pagination_state_updates`] to observe
    /// changes.
    pub fn thread_list_service(&self) -> Arc<ThreadListService> {
        // `no reactor running` panics
        let _guard = get_runtime_handle().enter();

        Arc::new(ThreadListService::new(&self.inner))
    }

    /// Either loads the event associated with the `event_id` from the event
    /// cache or fetches it from the homeserver.
    pub async fn load_or_fetch_event(
        &self,
        event_id: String,
    ) -> Result<TimelineEvent, ClientError> {
        let event_id = EventId::parse(event_id)?;
        let timeline_event = self.inner.load_or_fetch_event(&event_id, None).await?;
        Ok(timeline_event
            .kind
            .into_raw()
            .deserialize()?
            .into_full_event(self.inner.room_id().to_owned())
            .into())
    }

    /// Either loads the event associated with the `event_id` from the event
    /// cache or fetches it from the homeserver, along with the events related
    /// to it (e.g. reactions and edits), fetched recursively.
    ///
    /// An optional filter restricts the relation types fetched; no filter
    /// fetches relations of all types.
    pub async fn load_or_fetch_event_with_relations(
        &self,
        event_id: String,
        relation_filter: Option<Vec<RelationType>>,
    ) -> Result<EventWithRelations, ClientError> {
        let event_id = EventId::parse(event_id)?;
        let filter = relation_filter.map(|filter| filter.into_iter().map(Into::into).collect());

        let (event, related_events) =
            self.inner.load_or_fetch_event_with_relations(&event_id, filter, None).await?;

        let as_ffi_event = |event: SdkTimelineEvent| -> Result<Arc<TimelineEvent>, ClientError> {
            Ok(Arc::new(
                event
                    .kind
                    .into_raw()
                    .deserialize()?
                    .into_full_event(self.inner.room_id().to_owned())
                    .into(),
            ))
        };

        Ok(EventWithRelations {
            event: as_ffi_event(event)?,
            related_events: related_events
                .into_iter()
                .map(as_ffi_event)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

#[cfg(feature = "unstable-msc4536")]
#[matrix_sdk_ffi_macros::export]
impl Room {
    /// Gets the members for this room, like [`Room::members`], but also fetches
    /// any missing global profiles for those members in the background (when
    /// supported by the server).
    pub async fn members_fetching_global_profiles(
        &self,
    ) -> Result<Arc<RoomMembersIterator>, ClientError> {
        let members = self.inner.members(RoomMemberships::empty()).await?;

        if let Err(error) = self.inner.fetch_missing_global_profiles_in_background().await {
            warn!(?error, "Failed to start fetching the joined members' missing global profiles");
        }

        Ok(Arc::new(RoomMembersIterator::new(members)))
    }
}

/// The relation types that can be used to filter related events when calling
/// [`Room::load_or_fetch_event_with_relations`].
#[derive(uniffi::Enum)]
pub enum RelationType {
    /// An annotation to an event (e.g. a reaction), `m.annotation`.
    Annotation,
    /// A reference to another event, `m.reference`.
    Reference,
    /// An event that replaces another event (e.g. an edit), `m.replace`.
    Replacement,
    /// An event that belongs to a thread, `m.thread`.
    Thread,
}

impl From<RelationType> for RumaRelationType {
    fn from(value: RelationType) -> Self {
        match value {
            RelationType::Annotation => Self::Annotation,
            RelationType::Reference => Self::Reference,
            RelationType::Replacement => Self::Replacement,
            RelationType::Thread => Self::Thread,
        }
    }
}

/// Overrides of the client's request config for a single request.
///
/// Fields that are not set keep the values of the client's request config.
#[derive(Clone, uniffi::Record)]
pub struct RequestConfigOverride {
    /// Max number of retries. `0` disables retries.
    pub retry_limit: Option<u64>,
    /// Timeout for a single attempt of the request, in milliseconds.
    pub timeout: Option<u64>,
}

impl RequestConfigOverride {
    /// Apply the fields that are set in this override on top of `config`.
    pub(crate) fn apply_to(self, mut config: RequestConfig) -> RequestConfig {
        if let Some(retry_limit) = self.retry_limit {
            config = config.retry_limit(retry_limit.try_into().unwrap_or(usize::MAX));
        }
        if let Some(timeout) = self.timeout {
            config = config.timeout(Duration::from_millis(timeout));
        }
        config
    }
}

/// An event and the events related to it, as returned by
/// [`Room::load_or_fetch_event_with_relations`].
#[derive(uniffi::Record)]
pub struct EventWithRelations {
    /// The event itself.
    pub event: Arc<TimelineEvent>,
    /// The events related to it, directly or (recursively) through other
    /// related events.
    pub related_events: Vec<Arc<TimelineEvent>>,
}

/// A room state event, as exposed over FFI.
#[derive(uniffi::Record)]
pub struct RoomStateEvent {
    /// The event type, e.g. `m.room.name`.
    pub event_type: StateEventType,
    /// The state key this event is stored under.
    pub state_key: String,
    /// The event sender.
    pub sender: String,
    /// The `content` of the event, as a JSON string.
    pub content_json: String,
    /// The event id, or `None` for the stripped state of a room we are only
    /// invited to.
    pub event_id: Option<String>,
    /// When the event was sent, in milliseconds since the Unix epoch, or `None`
    /// for the stripped state of a room we are only invited to.
    pub timestamp: Option<u64>,
}

impl RoomStateEvent {
    fn from_raw(raw: &RawAnySyncOrStrippedState) -> Result<Self, serde_json::Error> {
        /// The subset of a state event that is exposed over FFI. Both the sync
        /// and the stripped shape deserialize into this.
        #[derive(Deserialize)]
        struct RoomStateEventHelper<'a> {
            #[serde(rename = "type")]
            event_type: StateEventType,
            state_key: String,
            sender: String,
            #[serde(borrow)]
            content: &'a RawJsonValue,
            event_id: Option<String>,
            origin_server_ts: Option<u64>,
        }

        let json = match raw {
            RawAnySyncOrStrippedState::Sync(raw) => raw.json(),
            RawAnySyncOrStrippedState::Stripped(raw) => raw.json(),
        };
        let helper: RoomStateEventHelper<'_> = serde_json::from_str(json.get())?;

        Ok(Self {
            event_type: helper.event_type,
            state_key: helper.state_key,
            sender: helper.sender,
            content_json: helper.content.get().to_owned(),
            event_id: helper.event_id,
            timestamp: helper.origin_server_ts,
        })
    }
}

/// Converts the raw state of a room, skipping (and logging) any event that
/// can't be parsed.
fn to_state_events(raw_events: Vec<RawAnySyncOrStrippedState>) -> Vec<RoomStateEvent> {
    raw_events
        .iter()
        .filter_map(|raw| match RoomStateEvent::from_raw(raw) {
            Ok(event) => Some(event),
            Err(error) => {
                warn!("Skipping malformed state event: {error}");
                None
            }
        })
        .collect()
}

/// A listener for the room state events of a single type, registered with
/// [`Room::subscribe_to_state_events`].
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait RoomStateEventsListener: SyncOutsideWasm + SendOutsideWasm {
    fn on_update(&self, events: Vec<RoomStateEvent>);
}

/// A listener for the updates of a room's members, registered with
/// [`Room::subscribe_to_members_updates`].
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait RoomMembersUpdatesListener: SyncOutsideWasm + SendOutsideWasm {
    fn on_update(&self);
}

/// A listener for receiving call decline events in a room.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait CallDeclineListener: SyncOutsideWasm + SendOutsideWasm {
    fn call(&self, decliner_user_id: String);
}

impl From<matrix_sdk::room::knock_requests::KnockRequest> for KnockRequest {
    fn from(request: matrix_sdk::room::knock_requests::KnockRequest) -> Self {
        Self {
            event_id: request.event_id.to_string(),
            user_id: request.member_info.user_id.to_string(),
            room_id: request.room_id().to_string(),
            display_name: request.member_info.display_name.clone(),
            avatar_url: request.member_info.avatar_url.as_ref().map(|url| url.to_string()),
            reason: request.member_info.reason.clone(),
            timestamp: request.timestamp.map(|ts| ts.into()),
            is_seen: request.is_seen,
            actions: Arc::new(KnockRequestActions { inner: request }),
        }
    }
}

/// A listener for receiving new requests to a join a room.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait KnockRequestsListener: SendOutsideWasm + SyncOutsideWasm {
    fn call(&self, join_requests: Vec<KnockRequest>);
}

/// An FFI representation of a request to join a room.
#[derive(Debug, Clone, uniffi::Record)]
pub struct KnockRequest {
    /// The event id of the event that contains the `knock` membership change.
    pub event_id: String,
    /// The user id of the user who's requesting to join the room.
    pub user_id: String,
    /// The room id of the room whose access was requested.
    pub room_id: String,
    /// The optional display name of the user who's requesting to join the room.
    pub display_name: Option<String>,
    /// The optional avatar url of the user who's requesting to join the room.
    pub avatar_url: Option<String>,
    /// An optional reason why the user wants join the room.
    pub reason: Option<String>,
    /// The timestamp when this request was created.
    pub timestamp: Option<u64>,
    /// Whether the knock request has been marked as `seen` so it can be
    /// filtered by the client.
    pub is_seen: bool,
    /// A set of actions to perform for this knock request.
    pub actions: Arc<KnockRequestActions>,
}

/// A set of actions to perform for a knock request.
#[derive(Debug, Clone, uniffi::Object)]
pub struct KnockRequestActions {
    inner: matrix_sdk::room::knock_requests::KnockRequest,
}

#[matrix_sdk_ffi_macros::export]
impl KnockRequestActions {
    /// Accepts the knock request by inviting the user to the room.
    pub async fn accept(&self) -> Result<(), ClientError> {
        self.inner.accept().await.map_err(Into::into)
    }

    /// Declines the knock request by kicking the user from the room with an
    /// optional reason.
    pub async fn decline(&self, reason: Option<String>) -> Result<(), ClientError> {
        self.inner.decline(reason.as_deref()).await.map_err(Into::into)
    }

    /// Declines the knock request by banning the user from the room with an
    /// optional reason.
    pub async fn decline_and_ban(&self, reason: Option<String>) -> Result<(), ClientError> {
        self.inner.decline_and_ban(reason.as_deref()).await.map_err(Into::into)
    }

    /// Marks the knock request as 'seen'.
    ///
    /// **IMPORTANT**: this won't update the current reference to this request,
    /// a new one with the updated value should be emitted instead.
    pub async fn mark_as_seen(&self) -> Result<(), ClientError> {
        self.inner.mark_as_seen().await.map_err(Into::into)
    }
}

/// Generates a `matrix.to` permalink to the given room alias.
#[matrix_sdk_ffi_macros::export]
pub fn matrix_to_room_alias_permalink(
    room_alias: String,
) -> std::result::Result<String, ClientError> {
    let room_alias = RoomAliasId::parse(room_alias)?;
    Ok(room_alias.matrix_to_uri().to_string())
}

/// Generates a `matrix:` URI permalink to the given room alias.
#[matrix_sdk_ffi_macros::export]
pub fn matrix_room_alias_permalink(room_alias: String) -> std::result::Result<String, ClientError> {
    let room_alias = RoomAliasId::parse(room_alias)?;
    Ok(room_alias.matrix_uri(false).to_string())
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait RoomInfoListener: SyncOutsideWasm + SendOutsideWasm {
    fn call(&self, room_info: RoomInfo);
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait EffectiveRetentionListener: SyncOutsideWasm + SendOutsideWasm {
    fn call(&self, retention: Option<RoomRetentionPolicy>);
}

/// A message retention policy
/// ([MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)).
#[derive(Clone, Debug, uniffi::Record)]
pub struct RoomRetentionPolicy {
    /// The minimum amount of time messages should be kept, if any.
    pub min_lifetime: Option<Duration>,
    /// The maximum amount of time messages should be kept, if any.
    pub max_lifetime: Option<Duration>,
}

impl From<RoomRetentionEventContent> for RoomRetentionPolicy {
    fn from(content: RoomRetentionEventContent) -> Self {
        Self { min_lifetime: content.min_lifetime(), max_lifetime: content.max_lifetime() }
    }
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait TypingNotificationsListener: SyncOutsideWasm + SendOutsideWasm {
    fn call(&self, typing_user_ids: Vec<String>);
}

#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait IdentityStatusChangeListener: SyncOutsideWasm + SendOutsideWasm {
    fn call(&self, identity_status_change: Vec<IdentityStatusChange>);
}

#[derive(uniffi::Object)]
pub struct RoomMembersIterator {
    chunk_iterator: ChunkIterator<matrix_sdk::room::RoomMember>,
}

impl RoomMembersIterator {
    fn new(members: Vec<matrix_sdk::room::RoomMember>) -> Self {
        Self { chunk_iterator: ChunkIterator::new(members) }
    }
}

#[matrix_sdk_ffi_macros::export]
impl RoomMembersIterator {
    fn len(&self) -> u32 {
        self.chunk_iterator.len()
    }

    fn next_chunk(&self, chunk_size: u32) -> Option<Vec<RoomMember>> {
        self.chunk_iterator
            .next(chunk_size)
            .map(|members| members.into_iter().filter_map(|m| m.try_into().ok()).collect())
    }
}

/// Information about a member considered to be a room hero.
#[derive(uniffi::Record)]
pub struct RoomHero {
    /// The user ID of the hero.
    user_id: String,
    /// The display name of the hero.
    display_name: Option<String>,
    /// The avatar URL of the hero.
    avatar_url: Option<String>,
    /// The hero's user-set status, taken from their global profile.
    status: Option<UserStatus>,
    /// The hero's call indicator, taken from their global profile.
    call: Option<UserCall>,
}

impl From<SdkRoomHeroWithProfile> for RoomHero {
    fn from(value: SdkRoomHeroWithProfile) -> Self {
        Self {
            user_id: value.user_id.to_string(),
            display_name: value.display_name.clone(),
            avatar_url: value.avatar_url.as_ref().map(ToString::to_string),
            status: value.status.map(UserStatus::from),
            call: value.call.map(UserCall::from),
        }
    }
}

/// An update for a particular user's power level within the room.
#[derive(uniffi::Record)]
pub struct UserPowerLevelUpdate {
    /// The user ID of the user to update.
    user_id: String,
    /// The power level to assign to the user.
    power_level: i64,
}

impl TryFrom<ImageInfo> for RumaAvatarImageInfo {
    type Error = MediaInfoError;

    fn try_from(value: ImageInfo) -> Result<Self, MediaInfoError> {
        let thumbnail_url = if let Some(media_source) = value.thumbnail_source {
            match &media_source.as_ref().media_source {
                RumaMediaSource::Plain(mxc_uri) => Some(mxc_uri.clone()),
                RumaMediaSource::Encrypted(_) => return Err(MediaInfoError::InvalidField),
            }
        } else {
            None
        };

        Ok(assign!(RumaAvatarImageInfo::new(), {
            height: value.height.map(u64_to_uint),
            width: value.width.map(u64_to_uint),
            mimetype: value.mimetype,
            size: value.size.map(u64_to_uint),
            thumbnail_info: value.thumbnail_info.map(Into::into).map(Box::new),
            thumbnail_url: thumbnail_url,
            blurhash: value.blurhash,
        }))
    }
}

/// Current draft of the composer for the room.
#[derive(uniffi::Record)]
pub struct ComposerDraft {
    /// The draft content in plain text.
    pub plain_text: String,
    /// If the message is formatted in HTML, the HTML representation of the
    /// message.
    pub html_text: Option<String>,
    /// The type of draft.
    pub draft_type: ComposerDraftType,
    /// Attachments associated with this draft.
    pub attachments: Vec<DraftAttachment>,
}

impl From<SdkComposerDraft> for ComposerDraft {
    fn from(value: SdkComposerDraft) -> Self {
        let SdkComposerDraft { plain_text, html_text, draft_type, attachments } = value;
        Self {
            plain_text,
            html_text,
            draft_type: draft_type.into(),
            attachments: attachments.into_iter().map(|a| a.into()).collect(),
        }
    }
}

impl TryFrom<ComposerDraft> for SdkComposerDraft {
    type Error = ClientError;

    fn try_from(value: ComposerDraft) -> std::result::Result<Self, Self::Error> {
        let ComposerDraft { plain_text, html_text, draft_type, attachments } = value;
        Ok(Self {
            plain_text,
            html_text,
            draft_type: draft_type.try_into()?,
            attachments: attachments
                .into_iter()
                .map(|a| a.try_into())
                .collect::<std::result::Result<Vec<_>, _>>()?,
        })
    }
}

/// An attachment stored with a composer draft.
#[derive(uniffi::Enum)]
pub enum DraftAttachment {
    Audio { audio_info: AudioInfo, source: UploadSource },
    File { file_info: FileInfo, source: UploadSource },
    Image { image_info: ImageInfo, source: UploadSource, thumbnail_source: Option<UploadSource> },
    Video { video_info: VideoInfo, source: UploadSource, thumbnail_source: Option<UploadSource> },
}

impl From<SdkDraftAttachment> for DraftAttachment {
    fn from(value: SdkDraftAttachment) -> Self {
        match value.content {
            DraftAttachmentContent::Image {
                data,
                mimetype,
                size,
                width,
                height,
                blurhash,
                thumbnail,
            } => {
                let thumbnail_source = thumbnail.as_ref().map(|t| UploadSource::Data {
                    bytes: t.data.clone(),
                    filename: t.filename.clone(),
                });
                let thumbnail_info = thumbnail.map(|t| ThumbnailInfo {
                    width: t.width,
                    height: t.height,
                    mimetype: t.mimetype,
                    size: t.size,
                });
                DraftAttachment::Image {
                    image_info: ImageInfo {
                        height,
                        width,
                        mimetype,
                        size,
                        thumbnail_info,
                        thumbnail_source: None,
                        blurhash,
                        is_animated: None,
                    },
                    source: UploadSource::Data { bytes: data, filename: value.filename },
                    thumbnail_source,
                }
            }
            DraftAttachmentContent::Video {
                data,
                mimetype,
                size,
                width,
                height,
                duration,
                blurhash,
                thumbnail,
            } => {
                let thumbnail_source = thumbnail.as_ref().map(|t| UploadSource::Data {
                    bytes: t.data.clone(),
                    filename: t.filename.clone(),
                });
                let thumbnail_info = thumbnail.map(|t| ThumbnailInfo {
                    width: t.width,
                    height: t.height,
                    mimetype: t.mimetype,
                    size: t.size,
                });
                DraftAttachment::Video {
                    video_info: VideoInfo {
                        duration,
                        height,
                        width,
                        mimetype,
                        size,
                        thumbnail_info,
                        thumbnail_source: None,
                        blurhash,
                        #[cfg(feature = "unstable-msc4546")]
                        circle: false,
                    },
                    source: UploadSource::Data { bytes: data, filename: value.filename },
                    thumbnail_source,
                }
            }
            DraftAttachmentContent::Audio { data, mimetype, size, duration } => {
                DraftAttachment::Audio {
                    audio_info: AudioInfo { duration, size, mimetype },
                    source: UploadSource::Data { bytes: data, filename: value.filename },
                }
            }
            DraftAttachmentContent::File { data, mimetype, size } => DraftAttachment::File {
                file_info: FileInfo {
                    mimetype,
                    size,
                    thumbnail_info: None,
                    thumbnail_source: None,
                },
                source: UploadSource::Data { bytes: data, filename: value.filename },
            },
        }
    }
}

/// Resolve the bytes and filename from an `UploadSource`, reading the file
/// contents if needed.
fn read_upload_source(source: UploadSource) -> Result<(Vec<u8>, String), ClientError> {
    match source {
        UploadSource::Data { bytes, filename } => Ok((bytes, filename)),
        UploadSource::File { filename } => {
            let path: PathBuf = filename.into();
            let filename = path
                .file_name()
                .ok_or(ClientError::Generic {
                    msg: "Invalid attachment path".to_owned(),
                    details: None,
                })?
                .to_str()
                .ok_or(ClientError::Generic {
                    msg: "Invalid attachment path".to_owned(),
                    details: None,
                })?
                .to_owned();

            let bytes = fs::read(&path).map_err(|_| ClientError::Generic {
                msg: "Could not load file".to_owned(),
                details: None,
            })?;

            Ok((bytes, filename))
        }
    }
}

impl TryFrom<DraftAttachment> for SdkDraftAttachment {
    type Error = ClientError;

    fn try_from(value: DraftAttachment) -> Result<Self, Self::Error> {
        fn draft_thumbnail(
            thumbnail_info: Option<ThumbnailInfo>,
            thumbnail_source: Option<UploadSource>,
        ) -> Result<Option<DraftThumbnail>, ClientError> {
            if let Some(info) = thumbnail_info
                && let Some(source) = thumbnail_source
            {
                let (data, filename) = read_upload_source(source)?;
                Ok(Some(DraftThumbnail {
                    filename,
                    data,
                    mimetype: info.mimetype,
                    width: info.width,
                    height: info.height,
                    size: info.size,
                }))
            } else {
                Ok(None)
            }
        }

        match value {
            DraftAttachment::Image { image_info, source, thumbnail_source, .. } => {
                let (data, filename) = read_upload_source(source)?;
                Ok(Self {
                    filename,
                    content: DraftAttachmentContent::Image {
                        data,
                        mimetype: image_info.mimetype,
                        size: image_info.size,
                        width: image_info.width,
                        height: image_info.height,
                        blurhash: image_info.blurhash,
                        thumbnail: draft_thumbnail(image_info.thumbnail_info, thumbnail_source)?,
                    },
                })
            }
            DraftAttachment::Video { video_info, source, thumbnail_source, .. } => {
                let (data, filename) = read_upload_source(source)?;
                Ok(Self {
                    filename,
                    content: DraftAttachmentContent::Video {
                        data,
                        mimetype: video_info.mimetype,
                        size: video_info.size,
                        width: video_info.width,
                        height: video_info.height,
                        duration: video_info.duration,
                        blurhash: video_info.blurhash,
                        thumbnail: draft_thumbnail(video_info.thumbnail_info, thumbnail_source)?,
                    },
                })
            }
            DraftAttachment::Audio { audio_info, source, .. } => {
                let (data, filename) = read_upload_source(source)?;
                Ok(Self {
                    filename,
                    content: DraftAttachmentContent::Audio {
                        data,
                        mimetype: audio_info.mimetype,
                        size: audio_info.size,
                        duration: audio_info.duration,
                    },
                })
            }
            DraftAttachment::File { file_info, source, .. } => {
                let (data, filename) = read_upload_source(source)?;
                Ok(Self {
                    filename,
                    content: DraftAttachmentContent::File {
                        data,
                        mimetype: file_info.mimetype,
                        size: file_info.size,
                    },
                })
            }
        }
    }
}

/// The type of draft of the composer.
#[derive(uniffi::Enum)]
pub enum ComposerDraftType {
    /// The draft is a new message.
    NewMessage,
    /// The draft is a reply to an event.
    Reply {
        /// The ID of the event being replied to.
        event_id: String,
    },
    /// The draft is an edit of an event.
    Edit {
        /// The ID of the event being edited.
        event_id: String,
    },
}

impl From<SdkComposerDraftType> for ComposerDraftType {
    fn from(value: SdkComposerDraftType) -> Self {
        match value {
            SdkComposerDraftType::NewMessage => Self::NewMessage,
            SdkComposerDraftType::Reply { event_id } => Self::Reply { event_id: event_id.into() },
            SdkComposerDraftType::Edit { event_id } => Self::Edit { event_id: event_id.into() },
        }
    }
}

impl TryFrom<ComposerDraftType> for SdkComposerDraftType {
    type Error = ruma::IdParseError;

    fn try_from(value: ComposerDraftType) -> std::result::Result<Self, Self::Error> {
        let draft_type = match value {
            ComposerDraftType::NewMessage => Self::NewMessage,
            ComposerDraftType::Reply { event_id } => Self::Reply { event_id: event_id.try_into()? },
            ComposerDraftType::Edit { event_id } => Self::Edit { event_id: event_id.try_into()? },
        };

        Ok(draft_type)
    }
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum RoomHistoryVisibility {
    /// Previous events are accessible to newly joined members from the point
    /// they were invited onwards.
    ///
    /// Events stop being accessible when the member's state changes to
    /// something other than _invite_ or _join_.
    Invited,

    /// Previous events are accessible to newly joined members from the point
    /// they joined the room onwards. Events stop being accessible when the
    /// member's state changes to something other than _join_.
    Joined,

    /// Previous events are always accessible to newly joined members.
    ///
    /// All events in the room are accessible, even those sent when the member
    /// was not a part of the room.
    Shared,

    /// All events while this is the `HistoryVisibility` value may be shared by
    /// any participating homeserver with anyone, regardless of whether they
    /// have ever joined the room.
    WorldReadable,

    /// A custom visibility value.
    Custom { value: String },
}

impl TryFrom<RumaHistoryVisibility> for RoomHistoryVisibility {
    type Error = NotYetImplemented;
    fn try_from(value: RumaHistoryVisibility) -> Result<Self, Self::Error> {
        match value {
            RumaHistoryVisibility::Invited => Ok(RoomHistoryVisibility::Invited),
            RumaHistoryVisibility::Shared => Ok(RoomHistoryVisibility::Shared),
            RumaHistoryVisibility::WorldReadable => Ok(RoomHistoryVisibility::WorldReadable),
            RumaHistoryVisibility::Joined => Ok(RoomHistoryVisibility::Joined),
            RumaHistoryVisibility::_Custom(_) => {
                Ok(RoomHistoryVisibility::Custom { value: value.to_string() })
            }
            _ => Err(NotYetImplemented),
        }
    }
}

impl TryFrom<RoomHistoryVisibility> for RumaHistoryVisibility {
    type Error = NotYetImplemented;
    fn try_from(value: RoomHistoryVisibility) -> Result<Self, Self::Error> {
        match value {
            RoomHistoryVisibility::Invited => Ok(RumaHistoryVisibility::Invited),
            RoomHistoryVisibility::Shared => Ok(RumaHistoryVisibility::Shared),
            RoomHistoryVisibility::Joined => Ok(RumaHistoryVisibility::Joined),
            RoomHistoryVisibility::WorldReadable => Ok(RumaHistoryVisibility::WorldReadable),
            RoomHistoryVisibility::Custom { .. } => Err(NotYetImplemented),
        }
    }
}

/// When a room A is tombstoned, it is replaced by a room B. The room A is the
/// predecessor of B, and B is the successor of A. This type holds information
/// about the successor room. See [`Room::successor_room`].
///
/// A room is tombstoned if it has received a [`m.room.tombstone`] state event.
///
/// [`m.room.tombstone`]: https://spec.matrix.org/v1.14/client-server-api/#mroomtombstone
#[derive(uniffi::Record)]
pub struct SuccessorRoom {
    /// The ID of the replacement room.
    pub room_id: String,

    /// The message explaining why the room has been tombstoned.
    pub reason: Option<String>,
}

impl From<SdkSuccessorRoom> for SuccessorRoom {
    fn from(value: SdkSuccessorRoom) -> Self {
        Self { room_id: value.room_id.to_string(), reason: value.reason }
    }
}

/// When a room A is tombstoned, it is replaced by a room B. The room A is the
/// predecessor of B, and B is the successor of A. This type holds information
/// about the predecessor room. See [`Room::predecessor_room`].
///
/// To know the predecessor of a room, the [`m.room.create`] state event must
/// have been received.
///
/// [`m.room.create`]: https://spec.matrix.org/v1.14/client-server-api/#mroomcreate
#[derive(uniffi::Record)]
pub struct PredecessorRoom {
    /// The ID of the replacement room.
    pub room_id: String,
}

impl From<SdkPredecessorRoom> for PredecessorRoom {
    fn from(value: SdkPredecessorRoom) -> Self {
        Self { room_id: value.room_id.to_string() }
    }
}

/// A listener to send queue updates in a specific room.
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait SendQueueListener: SyncOutsideWasm + SendOutsideWasm {
    /// Called every time the send queue dispatches an update for the given
    /// room.
    fn on_update(&self, update: RoomSendQueueUpdate);
}

/// An update to a room send queue.
#[derive(uniffi::Enum)]
pub enum RoomSendQueueUpdate {
    /// A new local event is being sent.
    NewLocalEvent {
        /// Transaction id used to identify this event.
        transaction_id: String,
    },

    /// A local event that hadn't been sent to the server yet has been cancelled
    /// before sending.
    CancelledLocalEvent {
        /// Transaction id used to identify this event.
        transaction_id: String,
    },

    /// A local event's content has been replaced with something else.
    ReplacedLocalEvent {
        /// Transaction id used to identify this event.
        transaction_id: String,
    },

    /// An error happened when an event was being sent.
    ///
    /// The event has not been removed from the queue. All the send queues will
    /// be disabled after this happens, and must be manually re-enabled.
    SendError {
        /// Transaction id used to identify this event.
        transaction_id: String,
        /// Error received while sending the event.
        error: QueueWedgeError,
        /// Whether the error is considered recoverable or not.
        ///
        /// An error that's recoverable will disable the room's send queue,
        /// while an unrecoverable error will be parked, until the user decides
        /// to cancel sending it.
        is_recoverable: bool,
    },

    /// The event has been unwedged and sending is now being retried.
    RetryEvent {
        /// Transaction id used to identify this event.
        transaction_id: String,
    },

    /// The event has been sent to the server, and the query returned
    /// successfully.
    SentEvent {
        /// Transaction id used to identify this event.
        transaction_id: String,
        /// Received event id from the send response.
        event_id: String,
    },

    /// A media upload (consisting of a file and possibly a thumbnail) has made
    /// progress.
    MediaUpload {
        /// The media event this uploaded media relates to.
        related_to: String,

        /// The final media source for the file if it has finished uploading.
        file: Option<Arc<MediaSource>>,

        /// The index of the media within the transaction. A file and its
        /// thumbnail share the same index. Will always be 0 for non-gallery
        /// media uploads.
        index: u64,

        /// The combined upload progress across the file and, if existing, its
        /// thumbnail. For gallery uploads, the progress is reported per indexed
        /// gallery item.
        progress: AbstractProgress,
    },
}

impl TryFrom<SdkRoomSendQueueUpdate> for RoomSendQueueUpdate {
    type Error = ClientError;

    fn try_from(value: SdkRoomSendQueueUpdate) -> std::result::Result<Self, Self::Error> {
        Ok(match value {
            SdkRoomSendQueueUpdate::CancelledLocalEvent { transaction_id } => {
                Self::CancelledLocalEvent { transaction_id: transaction_id.into() }
            }
            SdkRoomSendQueueUpdate::MediaUpload { related_to, file, index, progress } => {
                Self::MediaUpload {
                    related_to: related_to.into(),
                    file: file.map(|source| source.try_into().map(Arc::new)).transpose()?,
                    index,
                    progress: progress.into(),
                }
            }
            SdkRoomSendQueueUpdate::NewLocalEvent(local_echo) => {
                Self::NewLocalEvent { transaction_id: local_echo.transaction_id.into() }
            }
            SdkRoomSendQueueUpdate::ReplacedLocalEvent { transaction_id, .. } => {
                Self::ReplacedLocalEvent { transaction_id: transaction_id.into() }
            }
            SdkRoomSendQueueUpdate::RetryEvent { transaction_id } => {
                Self::RetryEvent { transaction_id: transaction_id.into() }
            }
            SdkRoomSendQueueUpdate::SendError { transaction_id, error, is_recoverable } => {
                let as_queue_wedge_error: matrix_sdk::QueueWedgeError = (&*error).into();
                Self::SendError {
                    transaction_id: transaction_id.into(),
                    error: as_queue_wedge_error.into(),
                    is_recoverable,
                }
            }
            SdkRoomSendQueueUpdate::SentEvent { transaction_id, event_id } => {
                Self::SentEvent { transaction_id: transaction_id.into(), event_id: event_id.into() }
            }
        })
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::time::Duration;

    use matrix_sdk::{ruma::room_id, test_utils::mocks::MatrixMockServer};
    use tempfile::tempdir;

    use super::*;

    /// Dropping an FFI [`Room`] on a non-tokio thread must not panic.
    ///
    /// Regression test: when `Room.inner` was `SdkRoom` (not wrapped in
    /// [`AsyncRuntimeDropped`]), garbage-collection of an orphaned `Room` on
    /// the Hermes JS thread caused `SyncWrapper<rusqlite::Connection>::drop` to
    /// call `tokio::task::spawn_blocking` from a thread with no tokio runtime
    /// context. Rust turns a panic inside `Drop` into SIGABRT.
    ///
    /// The fix wraps `inner` in [`AsyncRuntimeDropped`], which enters the
    /// global tokio runtime context before running `SdkRoom`'s destructor.
    #[tokio::test]
    async fn room_drop_on_non_tokio_thread_does_not_panic() {
        let server = MatrixMockServer::new().await;
        let dir = tempdir().unwrap();

        let client =
            server.client_builder().on_builder(|b| b.sqlite_store(dir.path(), None)).build().await;

        // Allow background init tasks to complete; after this the only strong
        // reference to `ClientInner` is the local `client` variable.
        tokio::time::sleep(Duration::from_secs(1)).await;

        let room_id = room_id!("!test:example.com");
        let sdk_room = server.sync_joined_room(&client, room_id).await;
        let ffi_room = Room::new(sdk_room, None);

        // Dropping `client` makes `ffi_room` the sole Arc holder of
        // `ClientInner`, mirroring the situation where the FFI client has
        // already been released and GC finalises the last room JS object.
        drop(client);

        // Simulate Hermes GC on the JS thread (a non-tokio thread). Without the
        // `AsyncRuntimeDropped` wrapper this causes a SIGABRT.
        std::thread::spawn(move || drop(ffi_room))
            .join()
            .expect("Room::drop panicked on a non-tokio thread");
    }
}
