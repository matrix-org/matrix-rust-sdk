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
// See the License for the specific language governing permissions and
// limitations under the License.

use std::{iter::empty, mem};

use eyeball::SharedObservable;
use eyeball_im::VectorDiff;
use matrix_sdk_base::{
    RoomInfoNotableUpdateReasons, apply_redaction,
    event_cache::{Event, Gap, store::EventCacheStoreLockGuard},
    linked_chunk::{
        ChunkContent, ChunkIdentifierGenerator, LinkedChunkId, OwnedLinkedChunkId, Position,
        Update, lazy_loader,
    },
    serde_helpers::extract_redaction_target,
    sync::Timeline,
};
use matrix_sdk_common::executor::spawn;
use ruma::{
    EventId, OwnedEventId, OwnedRoomId, OwnedUserId,
    events::{
        receipt::ReceiptEventContent, relation::RelationType,
        room::redaction::SyncRoomRedactionEvent,
    },
    room_version_rules::RoomVersionRules,
};
use tracing::{debug, error, instrument, trace, warn};

#[cfg(feature = "e2e-encryption")]
use super::super::super::redecryptor::MaybeResolvedEvent;
use super::{
    super::{
        super::{
            EventCacheError,
            back_pagination_queue::BackPaginationQueue,
            deduplicator::{DeduplicationOutcome, filter_duplicate_events},
            persistence::{
                find_event, find_event_relations, find_event_with_relations,
                load_linked_chunk_metadata, send_updates_to_store,
            },
            states::{ReloadPreprocessing, StateLockReadGuard, StateLockWriteGuard},
        },
        EventLocation,
        event_linked_chunk::EventLinkedChunk,
        pagination::SharedPaginationStatus,
        read_receipts::{
            EditTargetCache, MaybeReceiptEventContent, RoomReadReceiptEventFilter,
            compute_unread_counts, find_threaded_edit_targets,
        },
        subscriber::SubscribersHandle,
    },
    RFindMapOutcome, RoomEventCacheUpdateSender, sort_positions_descending,
};
#[cfg(feature = "e2e-encryption")]
use crate::event_cache::redecryptor;
use crate::{event_cache::caches::room::LinkedChunkUpdateSender, room::WeakRoom};

pub struct RoomEventCacheState {
    /// Whether thread support has been enabled for the event cache.
    pub enabled_thread_support: bool,

    /// The room this state relates to.
    pub room_id: OwnedRoomId,

    /// A weak reference to the actual room.
    weak_room: WeakRoom,

    /// The user's own user id.
    pub own_user_id: OwnedUserId,

    /// The loaded events for the current room, that is, the in-memory linked
    /// chunk for this room.
    room_linked_chunk: EventLinkedChunk,

    pagination_status: SharedObservable<SharedPaginationStatus>,

    /// A clone of [`super::RoomEventCacheInner::update_sender`].
    ///
    /// This is used only by the [`RoomEventCacheStateLock::read`] and
    /// [`RoomEventCacheStateLock::write`] when the state must be reset.
    pub update_sender: RoomEventCacheUpdateSender,

    /// A clone of
    /// [`super::super::EventCacheInner::linked_chunk_update_sender`].
    pub(super) linked_chunk_update_sender: LinkedChunkUpdateSender,

    /// The rules for the version of this room.
    room_version_rules: RoomVersionRules,

    /// Have we ever waited for a previous-batch-token to come from sync, in the
    /// context of pagination? We do this at most once per room, the first time
    /// we try to run backward pagination. We reset that upon clearing the
    /// timeline events.
    waited_for_initial_prev_token: bool,

    /// Our sent events that sync hasn't returned yet, and that the last sync
    /// missed.
    send_queue_events_missed_by_sync: Vec<OwnedEventId>,

    /// A handle for subscribers.
    subscribers_handle: SubscribersHandle,

    /// A handle to the shared back-pagination queue.
    back_pagination_queue: Option<BackPaginationQueue>,

    /// What is known about the events targeted by an edit seen while
    /// computing the unread counts, so that none of them is looked up twice.
    ///
    /// It is emptied whenever the room's events are forgotten.
    threaded_edit_targets: EditTargetCache,
}

impl RoomEventCacheState {
    /// Create a new state, or reload it from storage if it's been enabled.
    ///
    /// Not all events are going to be loaded. Only a portion of them. The
    /// [`EventLinkedChunk`] relies on a [`LinkedChunk`] to store all events.
    /// Only the last chunk will be loaded. It means the events are loaded from
    /// the most recent to the oldest. To load more events, see
    /// [`RoomPagination`].
    ///
    /// [`LinkedChunk`]: matrix_sdk_common::linked_chunk::LinkedChunk
    /// [`RoomPagination`]: super::RoomPagination
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        own_user_id: OwnedUserId,
        room_id: OwnedRoomId,
        weak_room: WeakRoom,
        room_version_rules: RoomVersionRules,
        enabled_thread_support: bool,
        update_sender: RoomEventCacheUpdateSender,
        linked_chunk_update_sender: LinkedChunkUpdateSender,
        store_guard: EventCacheStoreLockGuard,
        pagination_status: SharedObservable<SharedPaginationStatus>,
        back_pagination_queue: Option<BackPaginationQueue>,
    ) -> Result<Self, EventCacheError> {
        let linked_chunk_id = LinkedChunkId::Room(&room_id);

        // Load the full linked chunk's metadata, so as to feed the order
        // tracker.
        //
        // If loading the full linked chunk failed, we'll clear the event cache,
        // as it indicates that at some point, there's some malformed data.
        let mut full_linked_chunk_metadata =
            match load_linked_chunk_metadata(&store_guard, linked_chunk_id).await {
                Ok(metas) => metas,
                Err(err) => {
                    error!("error when loading a linked chunk's metadata from the store: {err}");

                    // Try to clear storage for this room.
                    store_guard
                        .handle_linked_chunk_updates(linked_chunk_id, vec![Update::Clear])
                        .await?;

                    // Restart with an empty linked chunk.
                    None
                }
            };

        let linked_chunk = match store_guard
            .load_last_chunk(linked_chunk_id)
            .await
            .map_err(EventCacheError::from)
            .and_then(|(last_chunk, chunk_identifier_generator)| {
                lazy_loader::from_last_chunk(last_chunk, chunk_identifier_generator)
                    .map_err(EventCacheError::from)
            }) {
            Ok(linked_chunk) => linked_chunk,
            Err(err) => {
                error!("error when loading a linked chunk's latest chunk from the store: {err}");

                // The metadata no longer reflects the storage, which is about
                // to be cleared. Drop it, so that the order
                // tracker doesn't start from a stale state.
                full_linked_chunk_metadata = None;

                // Try to clear storage for this room.
                store_guard
                    .handle_linked_chunk_updates(linked_chunk_id, vec![Update::Clear])
                    .await?;

                None
            }
        };

        Ok(RoomEventCacheState {
            own_user_id,
            enabled_thread_support,
            room_id,
            weak_room,
            room_linked_chunk: EventLinkedChunk::with_initial_linked_chunk(
                linked_chunk,
                full_linked_chunk_metadata,
            ),
            pagination_status,
            update_sender,
            linked_chunk_update_sender,
            room_version_rules,
            waited_for_initial_prev_token: false,
            send_queue_events_missed_by_sync: Vec::new(),
            subscribers_handle: Default::default(),
            back_pagination_queue,
            threaded_edit_targets: Default::default(),
        })
    }

    /// Return a read-only reference to the underlying room linked chunk.
    pub fn room_linked_chunk(&self) -> &EventLinkedChunk {
        &self.room_linked_chunk
    }
}

impl<'a> StateLockReadGuard<'a, RoomEventCacheState> {
    /// Return a reference to subscribers handle.
    pub fn subscribers_handle(&self) -> &SubscribersHandle {
        &self.state.subscribers_handle
    }

    /// See documentation of [`find_event`].
    pub async fn find_event(
        &self,
        event_id: &EventId,
    ) -> Result<Option<(EventLocation, Event)>, EventCacheError> {
        find_event(event_id, &self.room_id, &self.room_linked_chunk, &self.store).await
    }

    /// See documentation of [`find_event_with_relations`].
    pub async fn find_event_with_relations(
        &self,
        event_id: &EventId,
        filters: Option<Vec<RelationType>>,
    ) -> Result<Option<(Event, Vec<Event>)>, EventCacheError> {
        find_event_with_relations(
            event_id,
            &self.room_id,
            filters,
            &self.room_linked_chunk,
            &self.store,
        )
        .await
    }

    /// See documentation of [`find_event_relations`].
    pub async fn find_event_relations(
        &self,
        event_id: &EventId,
        filters: Option<Vec<RelationType>>,
    ) -> Result<Vec<Event>, EventCacheError> {
        find_event_relations(event_id, &self.room_id, filters, &self.room_linked_chunk, &self.store)
            .await
    }

    //// Find a single event in this room, starting from the most recent event.
    /// The `predicate` receives the current event as its single argument.
    ///
    /// **Warning**! It looks into the loaded events from the in-memory linked
    /// chunk **only**. It doesn't look inside the storage, contrary to
    /// [`Self::find_event`].
    pub fn rfind_map_event_in_memory_by<O, P>(&self, mut predicate: P) -> Option<O>
    where
        P: FnMut(&Event) -> Option<O>,
    {
        self.state.room_linked_chunk.revents().find_map(|(_, event)| predicate(event))
    }

    /// Find a single event in this room, starting from the most recent event,
    /// and carrying on through the stored chunks preceding the in-memory ones,
    /// until a gap or the start of the room.
    ///
    /// The `predicate` receives the current event as its single argument.
    ///
    /// The `max_stored_chunks` dictates up to how many paginations we can do in
    /// the store if no suitable latest event is found in memory.
    pub async fn rfind_map_event_until_gap_by<O, P>(
        &self,
        max_stored_chunks: usize,
        mut predicate: P,
    ) -> Result<RFindMapOutcome<O>, EventCacheError>
    where
        P: FnMut(&Event) -> Option<O>,
    {
        if let Some(found) = self.rfind_map_event_in_memory_by(&mut predicate) {
            return Ok(RFindMapOutcome::Found(found));
        }

        if max_stored_chunks == 0 {
            return Ok(RFindMapOutcome::ReachedLimit);
        }

        // Events behind an in-memory gap are unknown, so they may be newer than
        // anything stored before it.
        if self.state.room_linked_chunk.rgap().is_some() {
            return Ok(RFindMapOutcome::ReachedGap);
        }

        let linked_chunk_id = LinkedChunkId::Room(&self.state.room_id);
        let first_chunk_id = self.state.room_linked_chunk.first_chunk().identifier();
        let mut prev_chunk_id = first_chunk_id;

        for _ in 0..max_stored_chunks {
            let Some(chunk) =
                self.store.load_previous_chunk(linked_chunk_id, prev_chunk_id).await?
            else {
                return Ok(RFindMapOutcome::ReachedStart);
            };
            match chunk.content {
                ChunkContent::Gap(_) => return Ok(RFindMapOutcome::ReachedGap),
                ChunkContent::Items(events) => {
                    if let Some(found) = events.iter().rev().find_map(&mut predicate) {
                        return Ok(RFindMapOutcome::Found(found));
                    }
                }
            }

            prev_chunk_id = chunk.identifier;
        }

        Ok(RFindMapOutcome::ReachedLimit)
    }

    #[cfg(test)]
    pub fn is_dirty(&self) -> bool {
        EventCacheStoreLockGuard::is_dirty(&self.store)
    }
}

impl<'a> StateLockWriteGuard<'a, RoomEventCacheState> {
    /// Return a mutable reference to the underlying room linked chunk.
    pub fn room_linked_chunk_mut(&mut self) -> &mut EventLinkedChunk {
        &mut self.state.room_linked_chunk
    }

    /// Get the `waited_for_initial_prev_token` value.
    pub fn waited_for_initial_prev_token(&self) -> bool {
        self.state.waited_for_initial_prev_token
    }

    /// Get a mutable reference to the `waited_for_initial_prev_token` value.
    pub fn waited_for_initial_prev_token_mut(&mut self) -> &mut bool {
        &mut self.state.waited_for_initial_prev_token
    }

    /// See documentation of [`find_event`].
    pub async fn find_event(
        &self,
        event_id: &EventId,
    ) -> Result<Option<(EventLocation, Event)>, EventCacheError> {
        find_event(event_id, &self.room_id, &self.room_linked_chunk, &self.store).await
    }

    /// Reload the room: only the last events will be reloaded, shrinking the
    /// in-memory size of the cache.
    ///
    /// If `preprocessing` is set to [`ReloadPreprocessing::ForgetAll`], all
    /// events will be erased before reloaded.
    #[must_use = "Propagate `VectorDiff` updates via `RoomEventCacheUpdate`"]
    pub async fn reload(
        &mut self,
        preprocessing: ReloadPreprocessing,
    ) -> Result<Vec<VectorDiff<Event>>, EventCacheError> {
        match preprocessing {
            ReloadPreprocessing::ForgetAll => {
                // Clear the `LinkedChunk` and broadcast the updates to the
                // store.
                self.room_linked_chunk_mut().reset();
                self.state.threaded_edit_targets = Default::default();
                self.propagate_changes().await?;

                // Reset the pagination state too: pretend we never waited for
                // the initial prev-batch token, and indicate that we're not at
                // the start of the timeline, since we don't know about that
                // anymore.
                *self.waited_for_initial_prev_token_mut() = false;

                // Note: this may cancel an ongoing pagination.
                self.state
                    .pagination_status
                    .set(SharedPaginationStatus::Idle { hit_timeline_start: false });
            }

            ReloadPreprocessing::None => {}
        }

        self.shrink_to_last_reloaded_chunk().await?;

        Ok(self.room_linked_chunk_mut().updates_as_vector_diffs())
    }

    /// If storage is enabled, unload all the chunks, then reloads only the last
    /// one.
    ///
    /// If storage's enabled, return a diff update that starts with a clear of
    /// all events; as a result, the caller may override any pending diff
    /// updates with the result of this function.
    ///
    /// Otherwise, returns `None`.
    #[instrument(skip(self))]
    async fn shrink_to_last_reloaded_chunk(&mut self) -> Result<(), EventCacheError> {
        // Attempt to load the last chunk.
        let linked_chunk_id = LinkedChunkId::Room(&self.state.room_id);

        let mut full_linked_chunk_metadata =
            match load_linked_chunk_metadata(&self.store, linked_chunk_id).await {
                Ok(metas) => metas,
                Err(err) => {
                    error!("error when reloading a linked chunk's metadata from the store: {err}");

                    // Try to clear storage for this room.
                    self.store
                        .handle_linked_chunk_updates(linked_chunk_id, vec![Update::Clear])
                        .await?;

                    // Restart with an empty linked chunk.
                    None
                }
            };

        let (last_chunk, chunk_identifier_generator) =
            match self.store.load_last_chunk(linked_chunk_id).await {
                Ok(pair) => pair,

                Err(err) => {
                    // If loading the last chunk failed, clear the entire linked
                    // chunk.
                    error!("error when reloading a linked chunk from memory: {err}");

                    // The metadata no longer reflects the storage, which is
                    // about to be cleared. Drop it, so that the order tracker
                    // doesn't start from a stale state.
                    full_linked_chunk_metadata = None;

                    // Clear storage for this room.
                    self.store
                        .handle_linked_chunk_updates(linked_chunk_id, vec![Update::Clear])
                        .await?;

                    // Restart with an empty linked chunk.
                    (None, ChunkIdentifierGenerator::new_from_scratch())
                }
            };

        debug!("unloading the linked chunk, and resetting it to its last chunk");

        // Remove all the chunks from the linked chunks, except for the last
        // one, and updates the chunk identifier generator.
        if let Err(err) = self.state.room_linked_chunk.shrink_to_last_reloaded_chunk(
            last_chunk,
            chunk_identifier_generator,
            full_linked_chunk_metadata,
        ) {
            error!("error when replacing the linked chunk: {err}");

            self.state.room_linked_chunk.reset();
            self.state.threaded_edit_targets = Default::default();
            self.propagate_changes().await?;

            // Reset the pagination state too: pretend we never waited for the
            // initial prev-batch token, and indicate that we're not at the
            // start of the timeline, since we don't know about that anymore.
            self.state.waited_for_initial_prev_token = false;

            // Note: this may cancel an ongoing pagination.
            self.state
                .pagination_status
                .set(SharedPaginationStatus::Idle { hit_timeline_start: false });

            return Ok(());
        }

        // Let pagination observers know that we may have not reached the start
        // of the timeline. This may cancel an ongoing pagination.
        self.state
            .pagination_status
            .set(SharedPaginationStatus::Idle { hit_timeline_start: false });

        Ok(())
    }

    /// Automatically shrink the room if there are no more subscribers, as
    /// indicated by the atomic number of active subscribers.
    #[must_use = "Propagate `VectorDiff` updates via `RoomEventCacheUpdate`"]
    pub async fn auto_shrink_if_no_subscribers(
        &mut self,
    ) -> Result<Option<Vec<VectorDiff<Event>>>, EventCacheError> {
        let number_of_subscribers = self.state.subscribers_handle.count();

        trace!(number_of_subscribers, "received request to auto-shrink");

        if number_of_subscribers == 0 {
            // There is no more subscribers listening to this cache, we can
            // shrink the state to its last chunk to save memory.
            //
            // In theory, between the condition (`… == 0`) and this instruction,
            // a new subscriber could be created, creating a race, except that
            // this method takes a `&mut`, ensuring an exclusive access to the
            // state, ensuring no other subscribers can be created.
            self.shrink_to_last_reloaded_chunk().await?;

            Ok(Some(self.state.room_linked_chunk.updates_as_vector_diffs()))
        } else {
            Ok(None)
        }
    }

    /// Remove events by their position, in `EventLinkedChunk` and in
    /// `EventCacheStore`.
    ///
    /// This method is purposely isolated because it must ensure that positions
    /// are sorted appropriately or it can be disastrous.
    #[instrument(skip_all)]
    pub async fn remove_events(
        &mut self,
        in_memory_events: Vec<(OwnedEventId, Position)>,
        in_store_events: Vec<(OwnedEventId, Position)>,
    ) -> Result<(), EventCacheError> {
        // In-store events.
        if !in_store_events.is_empty() {
            let mut positions = in_store_events
                .into_iter()
                .map(|(_event_id, position)| position)
                .collect::<Vec<_>>();

            sort_positions_descending(&mut positions);

            let updates =
                positions.into_iter().map(|pos| Update::RemoveItem { at: pos }).collect::<Vec<_>>();

            self.apply_store_only_updates(updates).await?;
        }

        // In-memory events.
        if in_memory_events.is_empty() {
            // Nothing else to do, return early.
            return Ok(());
        }

        // `remove_events_by_position` is responsible of sorting positions.
        self.state
            .room_linked_chunk
            .remove_events_by_position(
                in_memory_events.into_iter().map(|(_event_id, position)| position).collect(),
            )
            .expect("failed to remove an event");

        self.propagate_changes().await
    }

    pub(super) async fn propagate_changes(&mut self) -> Result<(), EventCacheError> {
        let updates = self.state.room_linked_chunk.store_updates().take();

        self.send_updates_to_store(updates).await
    }

    /// Apply some updates that are effective only on the store itself.
    ///
    /// This method should be used only for updates that happen _outside_ the
    /// in-memory linked chunk. Such updates must be applied onto the ordering
    /// tracker as well as to the persistent storage.
    async fn apply_store_only_updates(
        &mut self,
        updates: Vec<Update<Event, Gap>>,
    ) -> Result<(), EventCacheError> {
        self.state.room_linked_chunk.order_tracker.map_updates(&updates);
        self.send_updates_to_store(updates).await
    }

    async fn send_updates_to_store(
        &mut self,
        updates: Vec<Update<Event, Gap>>,
    ) -> Result<(), EventCacheError> {
        let linked_chunk_id = OwnedLinkedChunkId::Room(self.state.room_id.clone());

        send_updates_to_store(
            &self.store,
            linked_chunk_id,
            &self.state.linked_chunk_update_sender,
            updates,
        )
        .await
    }

    /// Handle the result of a sync.
    ///
    /// It may send room event cache updates to the given sender, if it
    /// generated any of those.
    ///
    /// Returns `true` for the first part of the tuple if a new gap
    /// (previous-batch token) has been inserted, `false` otherwise.
    #[must_use = "Propagate `VectorDiff` updates via `RoomEventCacheUpdate`"]
    pub async fn handle_sync(
        &mut self,
        mut timeline: Timeline,
        read_receipt_event: &MaybeReceiptEventContent,
    ) -> Result<(bool, Vec<VectorDiff<Event>>), EventCacheError> {
        let mut prev_batch_token = timeline.prev_batch.take();

        let DeduplicationOutcome {
            all_events: mut events,
            mut in_memory_duplicated_event_ids,
            mut in_store_duplicated_event_ids,
            non_empty_all_duplicates: all_duplicates,
        } = filter_duplicate_events(
            &self.state.own_user_id,
            &self.store,
            LinkedChunkId::Room(&self.state.room_id),
            &self.state.room_linked_chunk,
            timeline.events,
        )
        .await?;

        let from_send_queue = events.iter().any(|event| event.waiting_on_remote_echo);

        // Sync was faster than the send response: keep its copy, which is the
        // authoritative one.
        events.retain(|event| {
            !event.waiting_on_remote_echo
                || !in_memory_duplicated_event_ids
                    .iter()
                    .chain(&in_store_duplicated_event_ids)
                    .any(|(event_id, _)| event.event_id() == Some(event_id))
        });
        let is_in_batch =
            |event_id: &OwnedEventId| events.iter().any(|event| event.event_id() == Some(event_id));
        in_memory_duplicated_event_ids.retain(|(event_id, _)| is_in_batch(event_id));
        in_store_duplicated_event_ids.retain(|(event_id, _)| is_in_batch(event_id));

        // If the timeline isn't limited, and we already knew about some past
        // events, then this definitely knows what the timeline head is (either
        // we know about all the events persisted in storage, or we have a gap
        // somewhere). In this case, we can ditch the previous-batch token,
        // which is an optimization to avoid unnecessary future back-pagination
        // requests.
        //
        // We can also ditch it if we knew about all the events that came from
        // sync, namely, they were all deduplicated. In this case, using the
        // previous-batch token would only result in fetching other events we
        // knew about. This is slightly incorrect in the presence of network
        // splits, but this has shown to be Good Enough™.
        if !timeline.limited && self.state.room_linked_chunk.events().next().is_some()
            || all_duplicates
        {
            prev_batch_token = None;
        }

        let has_new_gap = prev_batch_token.is_some();

        // Our sent events that sync hasn't returned yet are replaced in place
        // below instead of being removed.
        let mut send_queue_events = if has_new_gap || from_send_queue {
            Vec::new()
        } else {
            self.send_queue_events_after_last_gap()
        };

        // A sync built before the send response may miss our sent events, but
        // the next one can't, since syncs are handled one after the other. Stop
        // waiting for the ones missed twice: sync won't return them, e.g. they
        // were skipped by a gappy sync.
        let mut missed_twice = Vec::new();

        if !from_send_queue {
            let missed_once = mem::take(&mut self.state.send_queue_events_missed_by_sync);

            send_queue_events.retain(|(position, event_id, event)| {
                if events.iter().any(|event| event.event_id() == Some(event_id)) {
                    true
                } else if missed_once.contains(event_id) {
                    missed_twice.push((*position, event.clone()));
                    false
                } else {
                    self.state.send_queue_events_missed_by_sync.push(event_id.clone());
                    true
                }
            });

            for (position, mut event) in missed_twice.iter().cloned() {
                event.waiting_on_remote_echo = false;
                self.state
                    .room_linked_chunk
                    .replace_event_at(position, event)
                    .expect("a send queue event must exist at its position");
            }
        }

        let is_send_queue_event =
            |event_id: &OwnedEventId| send_queue_events.iter().any(|(_, id, _)| id == event_id);
        let sync_has_send_queue_events = in_memory_duplicated_event_ids
            .iter()
            .any(|(event_id, _)| is_send_queue_event(event_id));
        in_memory_duplicated_event_ids.retain(|(event_id, _)| !is_send_queue_event(event_id));

        if all_duplicates && !sync_has_send_queue_events && missed_twice.is_empty() {
            // No new events, none of our sent events returned or given up on,
            // and no gap (per the previous check), thus no need to change the
            // room state. We're done!
            //
            // We might have a new read receipt, though! If that's the case,
            // handle it for unread counts tracking.
            //
            // Post-process the ephemeral events.
            self.post_process_upserted_events(empty(), read_receipt_event.as_ref()).await?;

            return Ok((false, Vec::new()));
        }

        // If we've never waited for an initial previous-batch token, and we've
        // now inserted a gap, no need to wait for a previous-batch token later.
        if !self.state.waited_for_initial_prev_token && has_new_gap {
            self.state.waited_for_initial_prev_token = true;
        }

        // Remove the old duplicated events.
        //
        // We don't have to worry the removals can change the position of the
        // existing events, because we are pushing all _new_ `events` at the
        // back, or before our send queue events.
        self.remove_events(in_memory_duplicated_event_ids, in_store_duplicated_event_ids).await?;

        if send_queue_events.is_empty() {
            self.state.room_linked_chunk.push_live_events(
                prev_batch_token.map(|prev_token| Gap { token: prev_token }),
                &events,
            );
        } else {
            self.insert_live_events_before_send_queue_events(&events);
        }

        // Update the store.
        self.propagate_changes().await?;

        // Post-process newly inserted events.
        self.post_process_upserted_events(events.iter(), read_receipt_event.as_ref()).await?;

        if timeline.limited && has_new_gap {
            // If there was a previous batch token for a limited timeline,
            // unload the chunks so it only contains the last one; otherwise,
            // there might be a valid gap in between, and observers may not
            // render it (yet).
            //
            // We must do this _after_ persisting these events to storage.
            self.shrink_to_last_reloaded_chunk().await?;
        }

        let timeline_event_diffs = self.room_linked_chunk.updates_as_vector_diffs();

        Ok((has_new_gap, timeline_event_diffs))
    }

    // --------------------------------------------
    //
    // ## Utility methods

    /// Our sent events that sync hasn't returned yet, oldest first.
    ///
    /// Only the ones after the last gap count: sync won't return the ones
    /// before it. And since events from sync go before them, there are none
    /// before an event from someone else.
    fn send_queue_events_after_last_gap(&self) -> Vec<(Position, OwnedEventId, Event)> {
        let own_user_id = &self.state.own_user_id;

        let mut send_queue_events = self
            .state
            .room_linked_chunk
            .rchunks()
            .map_while(|chunk| match chunk.content() {
                ChunkContent::Items(events) => Some((chunk.identifier(), events)),
                ChunkContent::Gap(_) => None,
            })
            .flat_map(|(chunk_identifier, events)| {
                events
                    .iter()
                    .enumerate()
                    .rev()
                    .map(move |(index, event)| (Position::new(chunk_identifier, index), event))
            })
            .take_while(|(_, event)| event.sender().as_ref() == Some(own_user_id))
            .filter(|(_, event)| event.waiting_on_remote_echo)
            .filter_map(|(position, event)| {
                Some((position, event.event_id()?.to_owned(), event.clone()))
            })
            .collect::<Vec<_>>();

        send_queue_events.reverse();
        send_queue_events
    }

    /// Insert events from sync while some of our sent events haven't been
    /// returned by sync yet.
    ///
    /// The ones sync returns are replaced in place. The others go before the
    /// first one sync hasn't returned yet, so they stay at the back.
    fn insert_live_events_before_send_queue_events(&mut self, events: &[Event]) {
        // Positions may have changed since the duplicated events were removed.
        let mut send_queue_events = self.send_queue_events_after_last_gap();
        let mut replacements = Vec::new();
        let mut insertions: Vec<(Option<Position>, Vec<Event>)> = Vec::new();

        for event in events {
            if let Some(index) = send_queue_events
                .iter()
                .position(|(_, event_id, _)| event.event_id() == Some(event_id))
            {
                let (position, ..) = send_queue_events.remove(index);
                replacements.push((position, event.clone()));
            } else {
                let anchor = send_queue_events.first().map(|(position, ..)| *position);

                match insertions.last_mut() {
                    Some((last_anchor, group)) if *last_anchor == anchor => {
                        group.push(event.clone())
                    }
                    _ => insertions.push((anchor, vec![event.clone()])),
                }
            }
        }

        let linked_chunk = &mut self.state.room_linked_chunk;

        // Replacing doesn't move any event.
        for (position, event) in replacements {
            linked_chunk
                .replace_event_at(position, event)
                .expect("a send queue event must exist at its position");
        }

        // Insert from the back, so that the positions before stay valid.
        for (anchor, group) in insertions.into_iter().rev() {
            match anchor {
                Some(position) => linked_chunk
                    .insert_events_at(position, group)
                    .expect("a send queue event must exist at its position"),
                None => linked_chunk.push_live_events(None, &group),
            }
        }
    }

    /// Post-process newly inserted or updated events.
    pub(super) async fn post_process_upserted_events<'i, I>(
        &mut self,
        events: I,
        receipt_event: Option<&ReceiptEventContent>,
    ) -> Result<(), EventCacheError>
    where
        I: Iterator<Item = &'i Event>,
    {
        #[cfg(feature = "e2e-encryption")]
        let room: Option<crate::Room> = self.state.weak_room.get();

        for event in events {
            // Handle redaction.
            self.maybe_apply_new_redaction(event).await?;

            #[cfg_attr(not(feature = "e2e-encryption"), allow(unused_mut))]
            if let Some(mut bundled_thread) = event.bundled_latest_thread_event() {
                // Attempt to decrypt the bundled thread event in place. No-op
                // if unencrypted or we know concretely why it
                // can't be decrypted.
                #[cfg(feature = "e2e-encryption")]
                redecryptor::try_decrypt_in_place(&mut bundled_thread, room.as_ref()).await;
                self.save_events([bundled_thread]).await?;
            }
        }

        self.update_read_receipts(receipt_event).await?;

        Ok(())
    }

    /// Update read receipts for all events in the room, based on the current
    /// state of the in-memory linked chunk.
    pub async fn update_read_receipts(
        &mut self,
        receipt_event: Option<&ReceiptEventContent>,
    ) -> Result<(), EventCacheError> {
        let Some(room) = self.state.weak_room.get() else {
            debug!("can't update read receipts: client's closing");
            return Ok(());
        };

        let prev_read_receipts = room.read_receipts().clone();
        let mut read_receipts = prev_read_receipts.clone();

        let client = room.client();

        // Edits of in-thread events must be attributed to their thread. The
        // edited event may not be loaded in the linked chunk, so look it up in
        // the store too. Only the edits the count is going to look at are
        // considered, and what is found is kept in the state for the next
        // computations.
        if self.state.enabled_thread_support {
            // Take the cache out of the state, so that `self` can be borrowed
            // by the lookup.
            let mut targets = mem::take(&mut self.state.threaded_edit_targets);
            let this = &*self;

            find_threaded_edit_targets(
                &this.state.room_linked_chunk,
                read_receipts.latest_active.as_ref().map(|latest| latest.event_id.as_ref()),
                &mut targets,
                |event_id| async move {
                    match this.find_event(&event_id).await {
                        Ok(found) => found.map(|(_location, event)| event),
                        Err(error) => {
                            warn!(%event_id, ?error, "failed to look up an edited event");
                            None
                        }
                    }
                },
            )
            .await;

            self.state.threaded_edit_targets = targets;
        }

        let event_filter = RoomReadReceiptEventFilter::new(
            &self.state,
            client.state_store(),
            &self.state.threaded_edit_targets,
        );

        compute_unread_counts(
            &self.state.own_user_id,
            receipt_event,
            &self.state.room_linked_chunk,
            &event_filter,
            &mut read_receipts,
            self.state.back_pagination_queue.as_ref(),
        )
        .await;

        if prev_read_receipts != read_receipts {
            // The read receipt has changed! Do a little dance to update the
            // `RoomInfo` in the state store, and then in the room itself, so
            // that observers can be notified of the change.
            let result = room
                .update_and_save_room_info(|mut room_info| {
                    room_info.set_read_receipts(read_receipts);
                    (room_info, RoomInfoNotableUpdateReasons::READ_RECEIPT)
                })
                .await;

            if let Err(error) = result {
                error!(room_id = ?room.room_id(), ?error, "Failed to save the changes");
            }
        }

        Ok(())
    }

    /// Replaces a single event, be it saved in memory or in the store.
    ///
    /// If it was saved in memory, this will emit a notification to observers
    /// that a single item has been replaced. Otherwise, such a notification is
    /// not emitted, because observers are unlikely to observe the store updates
    /// directly.
    pub async fn replace_event_at(
        &mut self,
        location: EventLocation,
        event: Event,
    ) -> Result<(), EventCacheError> {
        match location {
            EventLocation::Memory(position) => {
                self.state
                    .room_linked_chunk
                    .replace_event_at(position, event)
                    .expect("should have been a valid position of an item");
                // We just changed the in-memory representation; synchronize
                // this with the store.
                self.propagate_changes().await?;
            }
            EventLocation::Store => {
                self.save_events([event]).await?;
            }
        }

        Ok(())
    }

    /// If the given event is a redaction, try to retrieve the to-be-redacted
    /// event in the chunk, and replace it by the redacted form.
    #[instrument(skip_all)]
    async fn maybe_apply_new_redaction(&mut self, event: &Event) -> Result<(), EventCacheError> {
        let Some(target_event_id) =
            extract_redaction_target(event.raw(), &self.room_version_rules.redaction)
        else {
            trace!("missing target event id from the redaction event");
            return Ok(());
        };

        // Replace the redacted event by a redacted form, if we knew about it.
        let Some((location, mut target_event)) = self.find_event(&target_event_id).await? else {
            trace!("redacted event is missing from the linked chunk");
            return Ok(());
        };

        let target_event_raw = target_event.raw();

        // Don't redact already redacted events.
        if let Ok(deserialized) = target_event_raw.deserialize()
            && deserialized.is_redacted()
        {
            return Ok(());
        }

        if let Some(redacted_event) = apply_redaction(
            target_event_raw,
            event.raw().cast_ref_unchecked::<SyncRoomRedactionEvent>(),
            &self.room_version_rules.redaction,
        ) {
            // It's safe to cast `redacted_event` here:
            //
            // - either the event was an `AnyTimelineEvent` cast to
            //   `AnySyncTimelineEvent` when calling .raw(), so it's still one
            //   under the hood.
            // - or it wasn't, and it's a plain `AnySyncTimelineEvent` in this
            //   case.
            target_event.replace_raw(redacted_event.cast_unchecked());

            self.replace_event_at(location, target_event.clone()).await?;
        }

        Ok(())
    }

    /// Try to locate the events in the linked chunk corresponding to the given
    /// list of resolved events, and replace them, while alerting observers
    /// about the update.
    #[cfg(feature = "e2e-encryption")]
    #[must_use = "Propagate `VectorDiff` updates via `TimelineVectorDiffs`"]
    pub(in super::super::super) async fn replace_in_memory_utds(
        &mut self,
        resolved_events: &[MaybeResolvedEvent],
    ) -> Result<Option<Vec<VectorDiff<Event>>>, EventCacheError> {
        Ok(if self.room_linked_chunk_mut().replace_utds(resolved_events) {
            // Drain the updates to the store, events have already been updated
            // with `save_events`!
            let _ = self.room_linked_chunk_mut().store_updates().take();

            self.post_process_upserted_events(
                resolved_events.iter().filter_map(|resolved_event| resolved_event.as_resolved()),
                // Read receipt events aren't encrypted, so we can't have
                // decrypted a new one here. As a result, we don't have any new
                // receipt events to post-process, so we can just pass `None`
                // here.
                //
                // Note: read receipts may be updated anyhow in the
                // post-processing step, as the redecryption may have decrypted
                // some events that don't count as unreads.
                None,
            )
            .await?;

            Some(self.room_linked_chunk_mut().updates_as_vector_diffs())
        } else {
            None
        })
    }

    /// Save events into the database, without notifying observers.
    pub async fn save_events(
        &mut self,
        events: impl IntoIterator<Item = Event>,
    ) -> Result<(), EventCacheError> {
        let store = self.store.clone();
        let room_id = self.state.room_id.clone();
        let events = events.into_iter().collect::<Vec<_>>();

        // Spawn a task so the save is uninterrupted by task cancellation.
        spawn(async move {
            for event in events {
                store.save_event(&room_id, event).await?;
            }
            super::Result::Ok(())
        })
        .await
        .expect("joining failed")?;

        Ok(())
    }

    #[cfg(test)]
    pub fn is_dirty(&self) -> bool {
        EventCacheStoreLockGuard::is_dirty(&self.store)
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk_base::RoomState;
    use matrix_sdk_test::{TestRoom, User, async_test, event_factory::EventFactory};
    use ruma::event_id;

    use crate::test_utils::client::MockClientBuilder;

    #[async_test]
    async fn test_save_event() {
        let client = MockClientBuilder::new(None).build().await;
        let room_id = TestRoom::Default;

        let f = EventFactory::new().room(room_id).sender(User::Default);
        let event_id = event_id!("$1");

        client.base_client().get_or_create_room(room_id.into(), RoomState::Joined);
        let event_cache = client.event_cache().unwrap();

        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();
        room_event_cache
            .inner
            .state
            .write()
            .await
            .unwrap()
            .save_events([f.text_msg("hey there").event_id(event_id).into()])
            .await
            .unwrap();

        // Retrieving the event at the room-wide cache works.
        assert!(room_event_cache.find_event(event_id).await.unwrap().is_some());
    }
}
