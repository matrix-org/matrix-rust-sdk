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

//! The SDK's representation of the result of a `/sync` request.

use std::{
    collections::{BTreeMap, btree_map},
    fmt,
    time::Duration,
};

pub use matrix_sdk_base::sync::*;
use matrix_sdk_base::{
    debug::{
        DebugInvitedRoom, DebugKnockedRoom, DebugListOfProcessedToDeviceEvents,
        DebugListOfRawEventsNoId,
    },
    deserialized_responses::RawAnySyncOrStrippedTimelineEvent,
    sleep::sleep,
    sync::SyncResponse as BaseSyncResponse,
    timer,
};
use matrix_sdk_common::{
    deserialized_responses::ProcessedToDeviceEvent, serde_helpers::extract_relation,
};
use ruma::{
    OwnedEventId, OwnedRoomId, OwnedUserId, RoomId,
    api::client::sync::sync_events::{
        self,
        v3::{InvitedRoom, KnockedRoom},
    },
    events::{AnyGlobalAccountDataEvent, presence::PresenceEvent, relation::RelationType},
    serde::Raw,
    time::Instant,
};
use tracing::{Level, error, instrument, trace, warn};

use crate::{Client, Result, Room, event_handler::HandlerKind};

/// The notifications of a sync response, grouped by room.
///
/// See [`Client::register_sync_notifications_handler`].
#[derive(Clone, Debug, Default)]
pub struct SyncNotifications {
    /// The notifications computed from the push rules, grouped by room.
    pub notifications: BTreeMap<OwnedRoomId, Vec<Notification>>,

    /// The edits (events with an `m.replace` relation) sent by other users
    /// that the push rules didn't notify about, grouped by room.
    ///
    /// The push rules usually suppress notifications for edits, these are
    /// reported separately so that the handler can decide what to do with
    /// them. Their [`Notification::actions`] are the actions computed from the
    /// push rules, which don't contain [`Action::Notify`].
    ///
    /// [`Action::Notify`]: ruma::push::Action::Notify
    pub edits: BTreeMap<OwnedRoomId, Vec<Notification>>,
}

impl SyncNotifications {
    /// Whether there are neither notifications nor edits.
    pub fn is_empty(&self) -> bool {
        self.notifications.values().all(Vec::is_empty) && self.edits.values().all(Vec::is_empty)
    }
}

/// The processed response of a `/sync` request.
#[derive(Clone, Default)]
pub struct SyncResponse {
    /// The batch token to supply in the `since` param of the next `/sync`
    /// request.
    pub next_batch: String,
    /// Updates to rooms.
    pub rooms: RoomUpdates,
    /// Updates to the presence status of other users.
    pub presence: Vec<Raw<PresenceEvent>>,
    /// The global private data created by this user.
    pub account_data: Vec<Raw<AnyGlobalAccountDataEvent>>,
    /// Messages sent directly between devices.
    pub to_device: Vec<ProcessedToDeviceEvent>,
    /// New notifications per room.
    ///
    /// Events that were already received before, and sent again by the
    /// homeserver, don't produce notifications again.
    pub notifications: BTreeMap<OwnedRoomId, Vec<Notification>>,
}

impl SyncResponse {
    pub(crate) fn new(next_batch: String, base_response: BaseSyncResponse) -> Self {
        let BaseSyncResponse { rooms, presence, account_data, to_device, notifications } =
            base_response;

        Self { next_batch, rooms, presence, account_data, to_device, notifications }
    }
}

#[cfg(not(tarpaulin_include))]
impl fmt::Debug for SyncResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncResponse")
            .field("next_batch", &self.next_batch)
            .field("rooms", &self.rooms)
            .field("account_data", &DebugListOfRawEventsNoId(&self.account_data))
            .field("to_device", &DebugListOfProcessedToDeviceEvents(&self.to_device))
            .field("notifications", &self.notifications)
            .finish_non_exhaustive()
    }
}

/// A batch of updates to a room.
#[derive(Clone)]
pub enum RoomUpdate {
    /// Updates to a room the user is no longer in.
    Left {
        /// Room object with general information on the room.
        room: Room,
        /// Updates to the room.
        updates: LeftRoomUpdate,
    },
    /// Updates to a room the user is currently in.
    Joined {
        /// Room object with general information on the room.
        room: Room,
        /// Updates to the room.
        updates: JoinedRoomUpdate,
    },
    /// Updates to a room the user is invited to.
    Invited {
        /// Room object with general information on the room.
        room: Room,
        /// Updates to the room.
        updates: InvitedRoom,
    },
    /// Updates to a room the user knocked on.
    Knocked {
        /// Room object with general information on the room.
        room: Room,
        /// Updates to the room.
        updates: KnockedRoom,
    },
}

#[cfg(not(tarpaulin_include))]
impl fmt::Debug for RoomUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Left { room, updates } => {
                f.debug_struct("Left").field("room", room).field("updates", updates).finish()
            }
            Self::Joined { room, updates } => {
                f.debug_struct("Joined").field("room", room).field("updates", updates).finish()
            }
            Self::Invited { room, updates } => f
                .debug_struct("Invited")
                .field("room", room)
                .field("updates", &DebugInvitedRoom(updates))
                .finish(),
            Self::Knocked { room, updates } => f
                .debug_struct("Knocked")
                .field("room", room)
                .field("updates", &DebugKnockedRoom(updates))
                .finish(),
        }
    }
}

/// Internal functionality related to getting events from the server
/// (`sync_events` endpoint)
impl Client {
    /// Receive a sync response, compute extra information out of it and store
    /// the interesting bits in the database, then call all the handlers.
    pub(crate) async fn process_sync(
        &self,
        response: sync_events::v3::Response,
    ) -> Result<BaseSyncResponse> {
        subscribe_to_room_latest_events(
            self,
            response.rooms.join.keys().chain(response.rooms.leave.keys()),
        )
        .await;

        let mut response = Box::pin(self.base_client().receive_sync_response(response)).await?;

        // Some new keys might have been received, so trigger a backup if
        // needed.
        #[cfg(feature = "e2e-encryption")]
        self.encryption().backups().maybe_trigger_backup();

        // Before the Event Cache receives the new events, so it still tells
        // which ones were already known.
        Box::pin(self.remove_notifications_for_known_events(&mut response.notifications)).await;
        let edits = Box::pin(self.edits_for_sync_notifications_handlers(&response)).await;

        // The Event Cache now receives the room updates.
        if let Some(event_cache) = self.event_cache() {
            Box::pin(event_cache.handle_room_updates(response.rooms.clone())).await?;
        }

        // Finally, let's call the sync response handler.
        self.call_sync_response_handlers(&response, edits).await?;

        Ok(response)
    }

    /// Remove the notifications for timeline events that the Event Cache
    /// already knows about.
    ///
    /// A homeserver may send events that were already received again, e.g.
    /// when sliding sync starts a new session: they must not notify again.
    ///
    /// This must be called before the Event Cache receives the events of the
    /// sync response that `notifications` were computed from. It does nothing
    /// if the Event Cache isn't available, and keeps a notification if looking
    /// up its event fails.
    pub(crate) async fn remove_notifications_for_known_events(
        &self,
        notifications: &mut BTreeMap<OwnedRoomId, Vec<Notification>>,
    ) {
        let Some(event_cache) = self.event_cache() else { return };

        for (room_id, room_notifications) in notifications.iter_mut() {
            // Stripped state events of invites aren't stored in the Event
            // Cache, so there's nothing to look up if there are
            // only invite notifications.
            if !room_notifications.iter().any(|notification| {
                matches!(notification.event, RawAnySyncOrStrippedTimelineEvent::Sync(_))
            }) {
                continue;
            }

            let room_event_cache = match event_cache.room(room_id).await {
                Ok((room_event_cache, _drop_handles)) => room_event_cache,
                Err(err) => {
                    warn!(?room_id, "Can't check for already known notifying events: {err}");
                    continue;
                }
            };

            let mut kept = Vec::with_capacity(room_notifications.len());

            for notification in room_notifications.drain(..) {
                let event_id = match &notification.event {
                    RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
                        raw.get_field::<OwnedEventId>("event_id").ok().flatten()
                    }
                    RawAnySyncOrStrippedTimelineEvent::Stripped(_) => None,
                };

                let is_known = match &event_id {
                    Some(event_id) => {
                        matches!(room_event_cache.find_event(event_id).await, Ok(Some(_)))
                    }
                    None => false,
                };

                if is_known {
                    trace!(?room_id, ?event_id, "Not notifying for an already known event");
                } else {
                    kept.push(notification);
                }
            }

            *room_notifications = kept;
        }

        notifications.retain(|_, room_notifications| !room_notifications.is_empty());
    }

    /// Collect the new edits of the joined rooms of a sync response, for the
    /// handlers registered with
    /// [`Client::register_sync_notifications_handler`].
    ///
    /// Only the edits sent by other users, that didn't produce a notification
    /// and that the Event Cache doesn't know about yet are kept. Like
    /// [`Client::remove_notifications_for_known_events`], this must be called
    /// before the Event Cache receives the events of the sync response, and
    /// after the notifications for known events have been removed. It does
    /// nothing if there isn't any such handler.
    pub(crate) async fn edits_for_sync_notifications_handlers(
        &self,
        response: &BaseSyncResponse,
    ) -> BTreeMap<OwnedRoomId, Vec<Notification>> {
        let mut edits = BTreeMap::new();

        if self.sync_notifications_handlers().await.is_empty() {
            return edits;
        }

        let Some(own_user_id) = self.user_id() else { return edits };
        let event_cache = self.event_cache();

        for (room_id, updates) in &response.rooms.joined {
            let notified_event_ids: Vec<OwnedEventId> = response
                .notifications
                .get(room_id)
                .into_iter()
                .flatten()
                .filter_map(|notification| match &notification.event {
                    RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
                        raw.get_field::<OwnedEventId>("event_id").ok().flatten()
                    }
                    RawAnySyncOrStrippedTimelineEvent::Stripped(_) => None,
                })
                .collect();

            let candidates: Vec<_> = updates
                .timeline
                .events
                .iter()
                .filter(|event| {
                    matches!(extract_relation(event.raw()), Some((RelationType::Replacement, _)))
                        && event
                            .raw()
                            .get_field::<OwnedUserId>("sender")
                            .ok()
                            .flatten()
                            .is_some_and(|sender| sender != own_user_id)
                        && event.event_id().is_some_and(|event_id| {
                            !notified_event_ids.iter().any(|notified| *notified == event_id)
                        })
                })
                .collect();

            if candidates.is_empty() {
                continue;
            }

            let room_event_cache = match &event_cache {
                Some(event_cache) => match event_cache.room(room_id).await {
                    Ok((room_event_cache, _drop_handles)) => Some(room_event_cache),
                    Err(err) => {
                        warn!(?room_id, "Can't check for already known edits: {err}");
                        None
                    }
                },
                None => None,
            };

            let mut room_edits = Vec::with_capacity(candidates.len());

            for event in candidates {
                if let (Some(room_event_cache), Some(event_id)) =
                    (&room_event_cache, event.event_id())
                    && matches!(room_event_cache.find_event(event_id).await, Ok(Some(_)))
                {
                    trace!(?room_id, ?event_id, "Not reporting an already known edit");
                    continue;
                }

                room_edits.push(Notification {
                    actions: event.push_actions().map(<[_]>::to_vec).unwrap_or_default(),
                    event: RawAnySyncOrStrippedTimelineEvent::Sync(event.raw().clone()),
                });
            }

            if !room_edits.is_empty() {
                edits.insert(room_id.clone(), room_edits);
            }
        }

        edits
    }

    /// Calls event handlers and notification handlers after a sync response has
    /// been processed.
    ///
    /// At this point, the sync response's data has been taken into account and
    /// persisted in the store, if needs be. This function is only calling the
    /// event, room update and notification handlers.
    #[tracing::instrument(skip(self, response))]
    ///
    /// `edits` are the edits to report to the handlers registered with
    /// [`Client::register_sync_notifications_handler`], see
    /// [`Client::edits_for_sync_notifications_handlers`].
    pub(crate) async fn call_sync_response_handlers(
        &self,
        response: &BaseSyncResponse,
        edits: BTreeMap<OwnedRoomId, Vec<Notification>>,
    ) -> Result<()> {
        let _timer = timer!(Level::TRACE, "_method");

        let BaseSyncResponse { rooms, presence, account_data, to_device, notifications } = response;

        let timer = timer!(Level::DEBUG, "Run event handlers");

        self.handle_sync_events(HandlerKind::GlobalAccountData, None, account_data).await?;
        self.handle_sync_events(HandlerKind::Presence, None, presence).await?;
        self.handle_sync_to_device_events(to_device).await?;

        // Broadcast updates if and only if there is at least one receiver. The
        // goal is to avoid to clone `rooms`.
        //
        // What if a receiver is created right after `receiver_count` is called?
        // Well, the same thing as if this condition didn't exist: if the
        // receiver would be created right after `send` is called, it would have
        // missed the update. That's okay.
        if self.inner.room_updates_sender.receiver_count() > 0 {
            // Ignore errors when there are no receivers.
            let _ = self.inner.room_updates_sender.send(rooms.clone());
        }

        for (room_id, updates) in &rooms.joined {
            let Some(room) = self.get_room(room_id) else {
                error!(?room_id, "Can't call event handler, room not found");
                continue;
            };

            self.send_room_update(room_id, || RoomUpdate::Joined {
                room: room.clone(),
                updates: updates.clone(),
            });

            let JoinedRoomUpdate {
                unread_notifications: _,
                timeline,
                state,
                account_data,
                ephemeral,
                ambiguity_changes: _,
                avatar_changes: _,
            } = updates;

            let room = Some(&room);
            self.handle_sync_events(HandlerKind::RoomAccountData, room, account_data).await?;
            self.handle_sync_state_events(room, state).await?;
            self.handle_sync_timeline_events(room, &timeline.events).await?;
            // Handle ephemeral events after timeline, read receipts in here
            // could refer to timeline events from the same response.
            self.handle_sync_events(HandlerKind::EphemeralRoomData, room, ephemeral).await?;
        }

        for (room_id, updates) in &rooms.left {
            let Some(room) = self.get_room(room_id) else {
                error!(?room_id, "Can't call event handler, room not found");
                continue;
            };

            self.send_room_update(room_id, || RoomUpdate::Left {
                room: room.clone(),
                updates: updates.clone(),
            });

            let LeftRoomUpdate { timeline, state, account_data, ambiguity_changes: _ } = updates;

            let room = Some(&room);
            self.handle_sync_events(HandlerKind::RoomAccountData, room, account_data).await?;
            self.handle_sync_state_events(room, state).await?;
            self.handle_sync_timeline_events(room, &timeline.events).await?;
        }

        for (room_id, updates) in &rooms.invited {
            let Some(room) = self.get_room(room_id) else {
                error!(?room_id, "Can't call event handler, room not found");
                continue;
            };

            self.send_room_update(room_id, || RoomUpdate::Invited {
                room: room.clone(),
                updates: updates.clone(),
            });

            let invite_state = &updates.invite_state.events;
            self.handle_sync_events(HandlerKind::StrippedState, Some(&room), invite_state).await?;
        }

        for (room_id, updates) in &rooms.knocked {
            let Some(room) = self.get_room(room_id) else {
                error!(?room_id, "Can't call event handler, room not found");
                continue;
            };

            self.send_room_update(room_id, || RoomUpdate::Knocked {
                room: room.clone(),
                updates: updates.clone(),
            });

            let knock_state = &updates.knock_state.events;
            self.handle_sync_events(HandlerKind::StrippedState, Some(&room), knock_state).await?;
        }

        drop(timer);

        let timer = timer!(Level::DEBUG, "Run notification handlers");

        // Construct notification event handler futures
        let mut futures = Vec::new();
        for handler in &*self.notification_handlers().await {
            for (room_id, room_notifications) in notifications {
                let Some(room) = self.get_room(room_id) else {
                    warn!(?room_id, "Can't call notification handler, room not found");
                    continue;
                };

                futures.extend(room_notifications.iter().map(|notification| {
                    (handler)(notification.clone(), room.clone(), self.clone())
                }));
            }
        }

        // Run the notification handler futures with the
        // `self.notification_handlers` lock no longer being held, in order.
        for fut in futures {
            fut.await;
        }

        // Then the handlers of all the notifications of the sync response at
        // once.
        let sync_notifications = SyncNotifications { notifications: notifications.clone(), edits };

        if !sync_notifications.is_empty() {
            let futures: Vec<_> = self
                .sync_notifications_handlers()
                .await
                .iter()
                .map(|handler| (handler)(sync_notifications.clone(), self.clone()))
                .collect();

            // Run them with the `self.sync_notifications_handlers` lock no
            // longer being held, in order.
            for fut in futures {
                fut.await;
            }
        }

        drop(timer);

        Ok(())
    }

    fn send_room_update(&self, room_id: &RoomId, make_msg: impl FnOnce() -> RoomUpdate) {
        if let btree_map::Entry::Occupied(entry) =
            self.inner.room_update_channels.lock().unwrap().entry(room_id.to_owned())
        {
            let tx = entry.get();
            if tx.receiver_count() == 0 {
                entry.remove();
            } else {
                _ = tx.send(make_msg());
            }
        }
    }

    async fn sleep() {
        sleep(Duration::from_secs(1)).await;
    }

    pub(crate) async fn sync_loop_helper(
        &self,
        sync_settings: &mut crate::config::SyncSettings,
    ) -> Result<SyncResponse> {
        let response = self.sync_once(sync_settings.clone()).await;

        match response {
            Ok(r) => {
                sync_settings.token = r.next_batch.clone().into();
                Ok(r)
            }
            Err(e) => {
                error!("Received an invalid response: {e}");
                Err(e)
            }
        }
    }

    pub(crate) async fn delay_sync(last_sync_time: &mut Option<Instant>) {
        let now = Instant::now();

        // If the last sync happened less than a second ago, sleep for a while
        // to not hammer out requests if the server doesn't respect the sync
        // timeout.
        if let Some(t) = last_sync_time
            && now - *t <= Duration::from_secs(1)
        {
            Self::sleep().await;
        }

        *last_sync_time = Some(now);
    }
}

/// Call `LatestEvents::listen_to_room` for rooms in `response` if
/// `LatestEvents` is enabled.
///
/// That way, the latest event is computed and updated for all rooms receiving
/// an update from the sync.
#[instrument(skip_all)]
pub(crate) async fn subscribe_to_room_latest_events<'a, R>(client: &'a Client, room_ids: R)
where
    R: Iterator<Item = &'a OwnedRoomId>,
{
    if let Some(latest_events) = client.latest_events().await {
        for room_id in room_ids {
            if let Err(error) = latest_events.listen_to_room(room_id).await {
                error!(?error, ?room_id, "Failed to listen to the latest event for this room");
            }
        }
    }
}
