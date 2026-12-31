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

//! # Client-side read receipts computation
//!
//! While Matrix servers have the ability to provide basic information about the
//! unread status of rooms, via [`crate::sync::UnreadNotificationsCount`], it's
//! not reliable for encrypted rooms. Indeed, the server doesn't have access to
//! the content of encrypted events, so it can only makes guesses when
//! estimating unread and highlight counts.
//!
//! Instead, this module provides facilities to compute the number of unread
//! messages, unread notifications (based on the push rules) and unread
//! highlights in a room. More precisely, instead of speaking about room, we
//! will speak about _timeline_ as in _collection of events handled by a cache_
//! like [`RoomEventCache`] or [`ThreadEventCache`].
//!
//! Counting unread messages is performed by looking at the latest receipt of
//! the current user, and inferring which events are following it, according to
//! the sync ordering.
//!
//! For notifications and highlights to be precisely accounted for, we also need
//! to pay attention to the user's notification settings. Fortunately, this is
//! also something we need for notifications, so we can reuse this code.
//!
//! Of course, not all events are created equal, and some are less interesting
//! than others, and shouldn't cause a room to be marked unread. This module's
//! [`marks_as_unread`] function shows the opinionated set of rules that will
//! filter out uninterested events.
//!
//! The only `pub(crate)` method in that module is [`compute_unread_counts`],
//! which updates the [`RoomInfo`] in place according to the new counts.
//!
//! ## Implementation details: How to get the latest receipt?
//!
//! ### Preliminary context
//!
//! We reuse a room event cache's linked chunk, and iterate over the events that
//! are stored in memory.
//!
//! ### How-to
//!
//! When we call [`compute_unread_counts`], that's for one of two reasons (and
//! maybe both at once, or maybe none at all):
//!
//! - we received a new receipt,
//! - new events came in.
//!
//! A read receipt is considered _active_ if it's been received from sync
//! *and* it matches a known event in the in-memory linked chunk.
//!
//! The *latest active* receipt is the one that's active, with the latest order
//! (according to the event cache ordering, aka its position in the linked
//! chunk).
//!
//! The problem of keeping a precise read count is thus equivalent to finding
//! the latest active receipt, and counting interesting events after it.
//!
//! When we need to recompute the unread counts, we go through all the linked
//! chunk's events to select a "better" active receipt, using the following
//! rules:
//!
//! - an event we sent counts as a read receipt (it's called the implicit read
//!   receipt in the spec),
//! - an event which is referenced in the read receipt event content (either a
//!   private or a public read receipt, of type unthreaded or main, to keep
//!   maximal compatibility with thread-unaware clients),
//! - a previously stashed read receipt we've received from a read receipt event
//!   content, but for which we couldn't find the corresponding event. It's
//!   possible that a read receipt is received before the corresponding event
//!   (think about limited sync response).
//!
//! The read receipt that wins is always the one that points to the most recent
//! event in the linked chunk ordering. In other words, the receipt type (as
//! described above) doesn't matter; it's the relative position in the linked
//! chunk ordering which does.
//!
//! Once we have a new *better active receipt*, we'll save it in the
//! [`ReadReceipts`] data (stored in [`RoomInfo`]), and we'll compute the
//! counts, starting from the event the better active receipt was referring to.
//!
//! If we *don't* have a better active receipt, that means that all the events
//! received in that batch aren't referred to by a known read receipt, _and_ we
//! didn't get a new better receipt that matched known events. In that case, we
//! can just consider that all the events are new, and count them as such.
//!
//! [`RoomInfo`]: crate::RoomInfo
//! [`RoomEventCache`]: super::room::RoomEventCache
//! [`ThreadEventCache`]: super::thread::ThreadEventCache

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::{ControlFlow, Deref, DerefMut},
};

use matrix_sdk_base::{
    read_receipts::{LatestReadReceipt, ReadReceipts},
    serde_helpers::extract_relation,
    store::DynStateStore,
};
use matrix_sdk_common::{
    deserialized_responses::TimelineEvent, ring_buffer::RingBuffer,
    serde_helpers::extract_thread_root,
};
use ruma::{
    EventId, OwnedEventId, OwnedUserId, RoomId, UserId,
    events::{
        AnySyncTimelineEvent, MessageLikeEventType,
        receipt::{
            Receipt, ReceiptEventContent, ReceiptThread, ReceiptType, Receipts, UserReceipts,
        },
        relation::RelationType,
    },
    serde::Raw,
};
use tracing::{debug, instrument, trace, warn};

use super::{
    super::back_pagination_queue::{
        BATCH_SIZE, BackPaginationLimit, BackPaginationQueue, BackPaginationRequest, Priority,
    },
    event_linked_chunk::EventLinkedChunk,
};
use crate::event_cache::caches::pagination::BackPaginationOutcome;

/// Number of paginations allowed per read-receipt request: the safety net for a
/// receipt target that never surfaces.
const READ_RECEIPT_MAX_BATCHES: usize = 20;

/// Enqueue a fire-and-forget, batch-capped back-pagination for a room whose
/// read receipt points at an event that isn't loaded yet. It stops as soon as a
/// batch contains one of `targets`.
fn paginate_for_read_receipt(
    queue: &BackPaginationQueue,
    room_id: &RoomId,
    targets: HashSet<OwnedEventId>,
) {
    debug!(%room_id, "started backfill request for read receipts");

    let request = BackPaginationRequest {
        room_id: room_id.to_owned(),
        priority: Priority::Normal,
        stop: Box::new(stop_on_event_ids(targets)),
        batch_size: BATCH_SIZE,
        // A receipt target that never surfaces mustn't reload the whole stored
        // history in memory.
        limit: BackPaginationLimit::StoreAndNetwork(READ_RECEIPT_MAX_BATCHES),
    };

    match queue.enqueue(request) {
        // Fire-and-forget: nobody awaits the result, so detach the handle to
        // let the request run to completion instead of cancelling it on drop.
        Ok(handle) => handle.detach(),
        Err(err) => warn!(%room_id, "couldn't enqueue a read-receipt backfill request: {err}"),
    }
}

/// A stop predicate that fires as soon as a batch loads any of `targets`. With
/// no targets it never fires, so the request runs to its batch cap.
fn stop_on_event_ids(
    targets: HashSet<OwnedEventId>,
) -> impl FnMut(&BackPaginationOutcome) -> ControlFlow<()> + Send + 'static {
    move |outcome| {
        if outcome
            .events
            .iter()
            .any(|event| event.event_id().is_some_and(|id| targets.contains(id)))
        {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

trait ReadReceiptsExt {
    /// Update the [`ReadReceipts`] unread counts according to the new event.
    ///
    /// Returns whether a new event triggered a new unread/notification/mention.
    fn process_event(&mut self, event: &TimelineEvent, user_id: &UserId);

    fn reset(&mut self);

    /// Try to find the event to which the receipt attaches to, and if found,
    /// will update the notification count in the room.
    ///
    /// `events` must be iterated from the most recent to the least recent
    /// event.
    fn find_and_process_events<'a>(
        &mut self,
        receipt_event_id: &EventId,
        user_id: &UserId,
        events: impl Iterator<Item = &'a TimelineEvent>,
    ) -> bool;
}

impl ReadReceiptsExt for ReadReceipts {
    /// Update the [`ReadReceipts`] unread counts according to the new event.
    ///
    /// Returns whether a new event triggered a new unread/notification/mention.
    #[inline(always)]
    fn process_event(&mut self, event: &TimelineEvent, user_id: &UserId) {
        if marks_as_unread(event.raw(), user_id) {
            self.num_unread += 1;
        }

        // A redacted event keeps the push actions it had when it arrived (e.g.
        // a "notify" for an undecryptable event), but once redacted
        // there's nothing left to be notified about.
        if is_redacted(event.raw()) {
            return;
        }

        let mut has_notify = false;
        let mut has_mention = false;

        let Some(actions) = event.push_actions() else {
            return;
        };

        for action in actions.iter() {
            if !has_notify && action.should_notify() {
                self.num_notifications += 1;
                has_notify = true;
            }
            if !has_mention && action.is_highlight() {
                self.num_mentions += 1;
                has_mention = true;
            }
        }
    }

    #[inline(always)]
    fn reset(&mut self) {
        self.num_unread = 0;
        self.num_notifications = 0;
        self.num_mentions = 0;
    }

    /// Try to find the event to which the receipt attaches to, and if found,
    /// will update the notification count in the room.
    ///
    /// `events` must be iterated from the most recent to the least recent
    /// event, so that only the events after the receipt are visited.
    #[instrument(skip_all)]
    fn find_and_process_events<'a>(
        &mut self,
        receipt_event_id: &EventId,
        user_id: &UserId,
        events: impl Iterator<Item = &'a TimelineEvent>,
    ) -> bool {
        // Keep the previous counts, in case the receipt event isn't found.
        let (num_unread, num_notifications, num_mentions) =
            (self.num_unread, self.num_notifications, self.num_mentions);

        self.reset();

        for event in events {
            // Sliding sync sometimes sends the same event multiple times, so it
            // can be at the beginning and end of a batch, for instance. In that
            // case, only the events after the most recent occurrence of the
            // event matching the receipt must be counted: since we're iterating
            // backwards, it's the first one we see.
            if event.event_id() == Some(receipt_event_id) {
                trace!("Found the event the receipt was referring to! Stopping the count.");
                return true;
            }

            self.process_event(event, user_id);
        }

        // The receipt event hasn't been found: restore the previous counts.
        self.num_unread = num_unread;
        self.num_notifications = num_notifications;
        self.num_mentions = num_mentions;

        false
    }
}

/// A trait to filter events from a [`LinkedChunk`] that will be consumed by
/// this module.
pub trait EventFilter {
    /// Room ID of the room containing all the events.
    fn room_id(&self) -> &RoomId;

    /// Decide whether an event is a candidate for a read receipt.
    fn filter(&self, event: &TimelineEvent) -> bool;

    /// Check whether a given [`ReceiptThread`] is valid, i.e. matches our
    /// expectation of possible `ReceiptThread` for `Self`.
    fn receipt_thread_matches(&self, receipt_thread: &ReceiptThread) -> bool;

    /// Find the receipt event for a specific user in the store.
    async fn stored_receipt_event_for_user(
        &self,
        user_id: &UserId,
        receipt_type: ReceiptType,
    ) -> Option<(OwnedEventId, Receipt)>;
}

/// Type to filter room events that are candidates for read receipts.
pub struct RoomReadReceiptEventFilter<'cache> {
    /// The room ID.
    room_id: &'cache RoomId,

    /// Whether thread support is enabled.
    with_threading_support: bool,

    /// What is known about the events that are the target of an edit.
    ///
    /// An edit of an in-thread event carries no `m.thread` relation itself, so
    /// it must be attributed to the thread by looking at the event it
    /// replaces. See [`find_threaded_edit_targets`].
    threaded_edit_targets: &'cache EditTargetCache,

    /// The state store to access stored receipt events.
    state_store: &'cache DynStateStore,
}

impl<'cache> RoomReadReceiptEventFilter<'cache> {
    /// Construct a new [`ReadReceiptsForRoom`].
    pub fn new(
        room_event_cache_state: &'cache super::room::RoomEventCacheState,
        state_store: &'cache DynStateStore,
        threaded_edit_targets: &'cache EditTargetCache,
    ) -> Self {
        Self {
            room_id: &room_event_cache_state.room_id,
            with_threading_support: room_event_cache_state.enabled_thread_support,
            threaded_edit_targets,
            state_store,
        }
    }
}

impl<'cache> EventFilter for RoomReadReceiptEventFilter<'cache> {
    fn room_id(&self) -> &RoomId {
        self.room_id
    }

    fn filter(&self, event: &TimelineEvent) -> bool {
        // This type is built from a `RoomEventCacheState`. The room event cache
        // contains all events, including in-thread events. We need to filter
        // them!
        if !self.with_threading_support {
            return true;
        }

        if extract_thread_root(event.raw()).is_some() {
            return false;
        }

        // An edit of an in-thread event carries no `m.thread` relation itself,
        // but it belongs to the thread of the event it replaces: it must not be
        // counted in the main timeline either.
        if let Some((RelationType::Replacement, edited_event_id)) = extract_relation(event.raw())
            && self.threaded_edit_targets.get(&*edited_event_id) == Some(&true)
        {
            return false;
        }

        true
    }

    fn receipt_thread_matches(&self, receipt_thread: &ReceiptThread) -> bool {
        matches!(receipt_thread, ReceiptThread::Unthreaded | ReceiptThread::Main)
    }

    async fn stored_receipt_event_for_user(
        &self,
        user_id: &UserId,
        receipt_type: ReceiptType,
    ) -> Option<(OwnedEventId, Receipt)> {
        // We want to prioritize an `Unthreaded` receipt over a `Main`-threaded
        // one, for better compatibility with thread-unaware clients.
        for receipt_thread in [ReceiptThread::Unthreaded, ReceiptThread::Main] {
            let receipt_event = self
                .state_store
                .get_user_room_receipt_event(
                    self.room_id,
                    receipt_type.clone(),
                    &receipt_thread,
                    user_id,
                )
                .await
                .ok()
                .flatten();

            if receipt_event.is_some() {
                return receipt_event;
            }
        }

        None
    }
}

/// What is known about the events targeted by an edit: for each of them,
/// whether it is an in-thread event.
///
/// It is filled by [`find_threaded_edit_targets`], and meant to be kept as
/// long as the events of the room are, so that a target is never looked up
/// twice. An empty cache doesn't allocate.
pub(super) type EditTargetCache = HashMap<OwnedEventId, bool>;

/// Tell whether an event loaded in the linked chunk is an in-thread event, or
/// `None` if it isn't loaded.
fn loaded_event_is_in_thread(linked_chunk: &EventLinkedChunk, event_id: &EventId) -> Option<bool> {
    linked_chunk
        .revents()
        .find(|(_pos, event)| event.event_id() == Some(event_id))
        .map(|(_pos, event)| extract_thread_root(event.raw()).is_some())
}

/// Find which of the events targeted by an edit are in-thread events, and
/// record them in `cache`.
///
/// An edit of an in-thread event has no `m.thread` relation itself, so it
/// can't be attributed to a thread on its own: its thread is the one of the
/// event it replaces.
///
/// Only the edits that the unread count is going to look at are considered:
/// the linked chunk is walked backwards from the latest event, like the count
/// does, up to the latest active receipt (or all the way if there is none, or
/// if it isn't loaded). The work is thus proportional to the events that are
/// visited, not to the size of the linked chunk, and a room without any edit
/// among them does no lookup and allocates nothing.
///
/// A target that is already in `cache` isn't looked up again. Otherwise, it is
/// searched in the linked chunk first, then with `find_event`, which looks it
/// up elsewhere, e.g. in the event cache store (it may be older than the
/// loaded events). Both outcomes, in-thread or not, are remembered. A target
/// that can't be found at all (e.g. the edit was received before the edited
/// event) is *not* remembered, since the edited event may arrive later: it is
/// looked up again next time, and until then the edit is considered to be a
/// main-timeline event.
pub(super) async fn find_threaded_edit_targets<F, Fut>(
    linked_chunk: &EventLinkedChunk,
    latest_active_receipt: Option<&EventId>,
    cache: &mut EditTargetCache,
    find_event: F,
) where
    F: Fn(OwnedEventId) -> Fut,
    Fut: Future<Output = Option<TimelineEvent>>,
{
    // The targets that aren't loaded. The linked chunk can't be held across
    // an `await`, so they are only looked up once the walk is over.
    let mut to_look_up: Vec<OwnedEventId> = Vec::new();

    for (_pos, event) in linked_chunk.revents() {
        if let Some((RelationType::Replacement, target)) = extract_relation(event.raw())
            && !cache.contains_key(&*target)
        {
            match loaded_event_is_in_thread(linked_chunk, &target) {
                Some(in_thread) => {
                    cache.insert(target, in_thread);
                }
                None => {
                    if !to_look_up.contains(&target) {
                        to_look_up.push(target);
                    }
                }
            }
        }

        // The count doesn't go past the latest active receipt.
        if let Some(receipt) = latest_active_receipt
            && event.event_id() == Some(receipt)
        {
            break;
        }
    }

    for target in to_look_up {
        if let Some(event) = find_event(target.clone()).await {
            cache.insert(target, extract_thread_root(event.raw()).is_some());
        }
    }
}

/// Type to filter in-thread events that are candidates for read receipts.
pub struct ThreadReadReceiptEventFilter<'cache> {
    room_id: &'cache RoomId,
    thread_id: &'cache EventId,
    state_store: &'cache DynStateStore,
}

impl<'cache> ThreadReadReceiptEventFilter<'cache> {
    /// Construct a new [`ReadReceiptsForThread`].
    pub fn new(
        thread_event_cache_state: &'cache super::thread::ThreadEventCacheState,
        state_store: &'cache DynStateStore,
    ) -> Self {
        Self {
            room_id: &thread_event_cache_state.room_id,
            thread_id: &thread_event_cache_state.thread_id,
            state_store,
        }
    }
}

impl<'cache> EventFilter for ThreadReadReceiptEventFilter<'cache> {
    fn room_id(&self) -> &RoomId {
        self.room_id
    }

    fn filter(&self, _event: &TimelineEvent) -> bool {
        // This type is built from a `ThreadEventCacheState`. The thread event
        // cache contains all in-thread events for this particular thread. No
        // need to filter them.
        true
    }

    fn receipt_thread_matches(&self, receipt_thread: &ReceiptThread) -> bool {
        matches!(
            receipt_thread,
            ReceiptThread::Thread(thread_id) if self.thread_id == thread_id
        )
    }

    async fn stored_receipt_event_for_user(
        &self,
        user_id: &UserId,
        receipt_type: ReceiptType,
    ) -> Option<(OwnedEventId, Receipt)> {
        self.state_store
            .get_user_room_receipt_event(
                self.room_id,
                receipt_type,
                &ReceiptThread::Thread(self.thread_id.to_owned()),
                user_id,
            )
            .await
            .ok()
            .flatten()
    }
}

/// The receipt types we look for, in order of priority (the first ones are more
/// likely to be ahead in the timeline, so we look for them first).
const ALL_RECEIPT_TYPES: [ReceiptType; 2] = [ReceiptType::ReadPrivate, ReceiptType::Read];

/// Return a new better (i.e. more recent) receipt based on a search of the
/// linked chunk.
///
/// A receipt is selected if:
///
/// - it's an implicit read receipt (i.e. an event we've sent),
/// - it's holding onto a new read receipt we've just received,
/// - it was a pending receipt for which we found the event now.
///
/// A receipt returned in this function **must** point to an event that is in
/// the linked chunk.
fn select_best_receipt<T>(
    user_id: &UserId,
    linked_chunk: &EventLinkedChunk,
    event_filter: &T,
    pending_receipts: &mut RingBuffer<OwnedEventId>,
    new_receipt_event: Option<&ReceiptEventContent>,
    latest_active: Option<&EventId>,
) -> Option<OwnedEventId>
where
    T: EventFilter,
{
    // If we had a new receipt event, add the receipts it contains to the
    // pending receipts list. We'll try to chase them later.
    if let Some(receipt_event) = new_receipt_event {
        for (event_id, receipts) in &receipt_event.0 {
            for ty in ALL_RECEIPT_TYPES {
                if let Some(receipts) = receipts.get(&ty)
                    && let Some(receipt) = receipts.get(user_id)
                    && event_filter.receipt_thread_matches(&receipt.thread)
                {
                    // Add it to the pending receipts list.
                    trace!(%event_id, "found new receipt (added to pending)");
                    pending_receipts.push(event_id.clone());
                }
            }
        }
    }

    // This loop folds two actions at once:
    //
    // - try to find the most recent receipt, by looking at the events in
    //   reverse order (i.e. from the most recent to the least recent),
    // - try to match stashed receipts against known events in the linked chunk,
    //   so as to shrink the stash of pending receipts.
    //
    // We can early exit out of this loop, as soon as there's no more work to
    // do, i.e., we've found a better receipt, _and_ there's no more pending
    // receipt to try to match against events in the linked chunk.

    let mut receipt = None;

    for (event, event_id) in linked_chunk.revents().filter_map(|(_pos, event)| {
        event_filter.filter(event).then_some((event, event.event_id()?))
    }) {
        if receipt.is_none() {
            // Try to see if the latest active receipt is still the most recent
            // receipt.
            if latest_active == Some(event_id) {
                // The latest active receipt is still the most recent receipt,
                // so keep it.
                trace!(active = %event_id, "the latest active receipt is still the most recent; stopping search");
                receipt = Some(event_id.to_owned());
            }
            // Try to find an implicit read receipt (i.e. an event sent by the
            // current user).
            else if event.sender().as_deref() == Some(user_id) {
                trace!(implicit = %event_id, "found an implicit receipt; stopping search");
                receipt = Some(event_id.to_owned());
            }
        }

        // Early exit condition (see the comment above): we've already found a
        // most recent receipt, and there's no other pending receipts to match
        // against known events.
        if receipt.is_some() && pending_receipts.is_empty() {
            trace!("exiting loop; found a better receipt, and no more pending receipt to match");
            break;
        }

        // Try to match pending receipts to events known in the linked chunk. If
        // we haven't found any receipt yet, the first matched pending receipt
        // is a better one!
        pending_receipts.retain(|pending| {
            if *pending == event_id {
                if receipt.is_none() {
                    trace!(pending = %event_id, "found a pending receipt; stopping search");
                    receipt = Some(event_id.to_owned());
                } else {
                    trace!(%event_id, "discarding a pending receipt that wasn't selected");
                }

                // Don't keep the pending receipt in the pending list: we've
                // already identified a better, more recent receipt at this
                // point (found == Some).
                false
            } else {
                // Keep the receipt, in case the associated event shows up
                // later.
                true
            }
        });
    }

    receipt
}

/// Try to find extra read receipts that were in the store but never saved in
/// the [`ReadReceipts`] data structure.
///
/// Doesn't return a `Result`, because this is entirely optional; if the store
/// fails to load these receipts, the worst that can happen is incorrect unread
/// counts until the next receipt event is received from sync.
async fn try_find_stored_receipts<T>(
    user_id: &UserId,
    event_filter: &T,
    read_receipts: &mut ReadReceipts,
) where
    T: EventFilter,
{
    for receipt_type in ALL_RECEIPT_TYPES {
        if let Some((event_id, _receipt)) =
            event_filter.stored_receipt_event_for_user(user_id, receipt_type).await
        {
            trace!(%event_id, "Found a dormant receipt in the store");

            if read_receipts.latest_active.is_none() {
                read_receipts.latest_active = Some(LatestReadReceipt { event_id });
            } else {
                // This loop has already flagged a read receipt as the new
                // `latest_active`. Extra read receipts can go to the pending
                // receipts list, as they're lower priority, by the
                // implementation notes above.
                read_receipts.pending.push(event_id);
            }
        }
    }
}

/// Given a set of events coming from sync, for a _timeline_, update the
/// [`ReadReceipts`]'s counts of unread messages, notifications and highlights'
/// in place.
///
/// See this module's documentation for more information.
#[instrument(skip_all, fields(room_id = %event_filter.room_id()))]
pub(crate) async fn compute_unread_counts<T>(
    user_id: &UserId,
    receipt_event: Option<&ReceiptEventContent>,
    linked_chunk: &EventLinkedChunk,
    event_filter: &T,
    read_receipts: &mut ReadReceipts,
    back_pagination_queue: Option<&BackPaginationQueue>,
) where
    T: EventFilter,
{
    debug!(?read_receipts, "Starting");

    // If we don't have a latest active receipt for this timeline, try to reload
    // one from the state store into the `ReadReceipts`.
    if read_receipts.latest_active.is_none() {
        try_find_stored_receipts(user_id, event_filter, read_receipts).await;
    }

    let better_receipt = select_best_receipt(
        user_id,
        linked_chunk,
        event_filter,
        &mut read_receipts.pending,
        receipt_event,
        read_receipts.latest_active.as_ref().map(|latest_active| latest_active.event_id.as_ref()),
    );

    if let Some(event_id) = better_receipt {
        // We've found the id of an event to which the receipt attaches. The
        // associated event may either come from the new batch of events
        // associated to this sync, or it may live in the past timeline events
        // we know about.

        // First, save the event id as the latest one that has a read receipt.
        trace!(%event_id, "Saving a new active read receipt");
        read_receipts.latest_active = Some(LatestReadReceipt { event_id: event_id.clone() });

        // The event for the receipt is in the linked chunk, so we'll find it
        // and can count safely from here. Iterate backwards, so that only the
        // events after the receipt are visited, instead of the whole linked
        // chunk.
        read_receipts.find_and_process_events(
            &event_id,
            user_id,
            linked_chunk
                .revents()
                .filter_map(|(_pos, event)| event_filter.filter(event).then_some(event)),
        );

        debug!(?read_receipts, "after finding a better receipt");
        return;
    }

    // Request a pagination: we haven't found a better receipt, but we haven't
    // even found the latest active receipt! Hand it the receipt event ids we're
    // chasing so the backfill can stop as soon as one of them is loaded.
    if let Some(back_pagination_queue) = back_pagination_queue {
        let targets = read_receipts
            .pending
            .iter()
            .cloned()
            .chain(read_receipts.latest_active.as_ref().map(|receipt| receipt.event_id.clone()))
            .collect::<HashSet<_>>();

        paginate_for_read_receipt(back_pagination_queue, event_filter.room_id(), targets);
    }

    // If we haven't returned at this point, it means we don't have any new
    // "active" read receipt. So either there was a previous one further in the
    // past, or none.
    //
    // In that case, the number of unreads is _at most_ the number of processed
    // events. Reset the number of unreads, and recount them all.
    read_receipts.reset();

    for event in linked_chunk
        .events()
        .filter_map(|(_pos, event)| event_filter.filter(event).then_some(event))
    {
        read_receipts.process_event(event, user_id);
    }

    debug!(?read_receipts, "no better receipt");
}

/// Is the event worth marking a timeline as unread?
fn marks_as_unread(event: &Raw<AnySyncTimelineEvent>, user_id: &UserId) -> bool {
    // Parse the sender from the raw event.
    if event.get_field::<OwnedUserId>("sender").ok().flatten().as_deref() == Some(user_id) {
        tracing::trace!("not interesting because sent by the current user");
        return false;
    }

    let Some(event_type) = event.get_field::<MessageLikeEventType>("type").ok().flatten() else {
        tracing::trace!(
            "failed to parse event type for event with id {:?}, skipping it",
            event.get_field::<OwnedEventId>("event_id").ok().flatten()
        );
        return false;
    };

    match event_type {
        MessageLikeEventType::Message
        | MessageLikeEventType::PollStart
        | MessageLikeEventType::UnstablePollStart
        | MessageLikeEventType::PollEnd
        | MessageLikeEventType::UnstablePollEnd
        | MessageLikeEventType::RoomEncrypted
        | MessageLikeEventType::RoomMessage
        | MessageLikeEventType::Sticker => {}

        _ => {
            tracing::trace!("not interesting because not an interesting message-like");
            return false;
        }
    }

    // Filter out edits.
    if let Some((RelationType::Replacement, _)) = extract_relation(event) {
        tracing::trace!("not interesting because edited");
        return false;
    }

    // Filter out redacted events.
    if is_redacted(event) {
        tracing::trace!("not interesting because redacted");
        return false;
    }

    true
}

/// Has the event been redacted?
fn is_redacted(event: &Raw<AnySyncTimelineEvent>) -> bool {
    #[derive(serde::Deserialize)]
    struct UnsignedContent {
        redacted_because: Option<Raw<AnySyncTimelineEvent>>,
    }

    matches!(
        event.get_field::<UnsignedContent>("unsigned"),
        Ok(Some(UnsignedContent { redacted_because: Some(_) }))
    )
}

/// An inline read receipt, as a tuple.
pub(super) type ReadReceiptTuple<'a> =
    (&'a OwnedEventId, (&'a ReceiptType, (&'a UserId, &'a Receipt)));

/// A type representing `Option<ReceiptEventContent>`.
///
/// It is useful because it implements [`FromIterator`], similarly to
/// [`ReceiptEventContent`], except it produces `None` if source iterator is
/// empty instead of an empty `BTreeMap`.
pub struct MaybeReceiptEventContent(Option<ReceiptEventContent>);

impl MaybeReceiptEventContent {
    pub fn none() -> Self {
        Self(None)
    }

    #[cfg(test)]
    pub fn into_inner(self) -> Option<ReceiptEventContent> {
        self.0
    }
}

impl Deref for MaybeReceiptEventContent {
    type Target = Option<ReceiptEventContent>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for MaybeReceiptEventContent {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<'a> FromIterator<ReadReceiptTuple<'a>> for MaybeReceiptEventContent {
    fn from_iter<T>(iterator: T) -> Self
    where
        T: IntoIterator<Item = ReadReceiptTuple<'a>>,
    {
        let mut default = Self(None);

        let mut iterator = iterator.into_iter().peekable();

        if iterator.peek().is_some() {
            default.extend(iterator);
        }

        default
    }
}

impl<'a> Extend<ReadReceiptTuple<'a>> for MaybeReceiptEventContent {
    fn extend<I>(&mut self, iterator: I)
    where
        I: IntoIterator<Item = ReadReceiptTuple<'a>>,
    {
        let receipt_event_content =
            self.get_or_insert_with(|| ReceiptEventContent(BTreeMap::new()));

        for (event_id, (receipt_type, (user_id, receipt))) in iterator {
            let receipts: &mut Receipts =
                receipt_event_content.entry(event_id.clone()).or_default();
            let user_receipts: &mut UserReceipts =
                receipts.entry(receipt_type.clone()).or_default();
            user_receipts.insert(user_id.to_owned(), receipt.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, collections::HashMap, num::NonZeroUsize, ops::Not as _};

    use matrix_sdk_base::{read_receipts::ReadReceipts, store::MemoryStore};
    use matrix_sdk_common::{deserialized_responses::TimelineEvent, ring_buffer::RingBuffer};
    use matrix_sdk_test::{TestRoom, User, async_test, event_factory::EventFactory};
    use ruma::{
        EventId, MilliSecondsSinceUnixEpoch, event_id,
        events::{
            receipt::{Receipt, ReceiptThread, ReceiptType},
            room::{member::MembershipState, message::MessageType},
        },
        owned_event_id,
        push::{Action, HighlightTweakValue, Tweak},
    };

    use super::{
        EditTargetCache, EventFilter, MaybeReceiptEventContent, ReadReceiptsExt as _,
        RoomReadReceiptEventFilter, ThreadReadReceiptEventFilter, compute_unread_counts,
        find_threaded_edit_targets, marks_as_unread, select_best_receipt, stop_on_event_ids,
    };
    use crate::event_cache::caches::{
        event_linked_chunk::EventLinkedChunk, pagination::BackPaginationOutcome,
    };

    /// A filter for the main timeline of the default test room, with threading
    /// support.
    fn room_filter<'a>(
        state_store: &'a MemoryStore,
        threaded_edit_targets: &'a EditTargetCache,
    ) -> RoomReadReceiptEventFilter<'a> {
        RoomReadReceiptEventFilter {
            room_id: TestRoom::Default.into(),
            with_threading_support: true,
            threaded_edit_targets,
            state_store,
        }
    }

    /// `stop_on_event_ids` breaks as soon as one of its target ids is loaded;
    /// with no targets it never breaks (falls back to the batch cap).
    #[test]
    fn test_stop_on_event_ids() {
        use std::collections::HashSet;

        use matrix_sdk_test::User;

        let f = EventFactory::new().default_room().sender(User::Bob);
        let outcome = BackPaginationOutcome {
            reached_start: false,
            events: vec![
                f.text_msg("a").event_id(event_id!("$1")).into_event(),
                f.text_msg("b").event_id(event_id!("$2")).into_event(),
            ],
            from_network: false,
        };

        // A target present in the batch → stop.
        assert!(stop_on_event_ids(HashSet::from([owned_event_id!("$2")]))(&outcome).is_break());
        // No target in the batch → keep going.
        assert!(stop_on_event_ids(HashSet::from([owned_event_id!("$3")]))(&outcome).is_continue());
        // No targets at all → never stops on content.
        assert!(stop_on_event_ids(HashSet::new())(&outcome).is_continue());
    }

    #[test]
    fn test_room_message_marks_as_unread() {
        let user_id = User::Alice;
        let other_user_id = User::Bob;

        let f = EventFactory::new();

        // A message from somebody else marks the room as unread...
        let ev = f.text_msg("A").event_id(event_id!("$ida")).sender(other_user_id).into_raw_sync();
        assert!(marks_as_unread(&ev, user_id.into()));

        // ... but a message from ourselves doesn't.
        let ev = f.text_msg("A").event_id(event_id!("$ida")).sender(user_id).into_raw_sync();
        assert!(marks_as_unread(&ev, user_id.into()).not());
    }

    #[test]
    fn test_room_edit_does_not_mark_as_unread() {
        let user_id = User::Alice;
        let other_user_id = User::Bob;

        // An edit to a message from somebody else doesn't mark the room as
        // unread.
        let ev = EventFactory::new()
            .text_msg("* edited message")
            .edit(
                event_id!("$someeventid:localhost"),
                MessageType::text_plain("edited message").into(),
            )
            .event_id(event_id!("$ida"))
            .sender(other_user_id)
            .into_raw_sync();

        assert!(marks_as_unread(&ev, user_id.into()).not());
    }

    #[test]
    fn test_redaction_does_not_mark_room_as_unread() {
        let user_id = User::Alice;
        let other_user_id = User::Bob;

        // A redact of a message from somebody else doesn't mark the room as
        // unread.
        let ev = EventFactory::new()
            .redaction(event_id!("$151957878228ssqrj:localhost"))
            .sender(other_user_id)
            .event_id(event_id!("$151957878228ssqrJ:localhost"))
            .into_raw_sync();

        assert!(marks_as_unread(&ev, user_id.into()).not());
    }

    #[test]
    fn test_reaction_does_not_mark_room_as_unread() {
        let user_id = User::Alice;
        let other_user_id = User::Bob;

        // A reaction from somebody else to a message doesn't mark the room as
        // unread.
        let ev = EventFactory::new()
            .reaction(event_id!("$15275047031IXQRj:localhost"), "👍")
            .sender(other_user_id)
            .event_id(event_id!("$15275047031IXQRi:localhost"))
            .into_raw_sync();

        assert!(marks_as_unread(&ev, user_id.into()).not());
    }

    #[test]
    fn test_state_event_does_not_mark_as_unread() {
        let user_id = User::Alice;
        let event_id = event_id!("$1");

        let ev = EventFactory::new()
            .member(user_id)
            .membership(MembershipState::Join)
            .display_name("Alice")
            .event_id(event_id)
            .into_raw_sync();
        assert!(marks_as_unread(&ev, user_id.into()).not());

        let other_user_id = User::Bob;
        assert!(marks_as_unread(&ev, other_user_id.into()).not());
    }

    #[test]
    fn test_redacted_event_does_not_count_as_notification() {
        use ruma::events::room::message::RedactedRoomMessageEventContent;

        let user_id = User::Alice;
        let other_user_id = User::Bob;

        // An event that notified when it arrived (e.g. because it was
        // undecryptable) and was redacted since: it keeps its push actions.
        let mut event = EventFactory::new()
            .redacted(other_user_id, RedactedRoomMessageEventContent::new())
            .event_id(event_id!("$ida"))
            .into_event();
        event.set_push_actions(vec![Action::Notify]);

        let mut receipts = ReadReceipts::default();
        receipts.process_event(&event, user_id.into());
        assert_eq!(receipts.num_unread, 0);
        assert_eq!(receipts.num_notifications, 0, "redacted event counted as a notification");
    }

    #[test]
    fn test_count_unread_and_mentions() {
        fn make_event(user_id: User, push_actions: Vec<Action>) -> TimelineEvent {
            let mut ev = EventFactory::new()
                .text_msg("A")
                .sender(user_id)
                .event_id(event_id!("$ida"))
                .into_event();
            ev.set_push_actions(push_actions);
            ev
        }

        let user_id = User::Alice;
        let other_user_id = User::Bob;

        // An interesting event from oneself doesn't count as a new unread
        // message.
        let event = make_event(user_id, Vec::new());
        let mut receipts = ReadReceipts::default();
        receipts.process_event(&event, user_id.into());
        assert_eq!(receipts.num_unread, 0);
        assert_eq!(receipts.num_mentions, 0);
        assert_eq!(receipts.num_notifications, 0);

        // An interesting event from someone else does count as a new unread
        // message.
        let event = make_event(other_user_id, Vec::new());
        let mut receipts = ReadReceipts::default();
        receipts.process_event(&event, user_id.into());
        assert_eq!(receipts.num_unread, 1);
        assert_eq!(receipts.num_mentions, 0);
        assert_eq!(receipts.num_notifications, 0);

        // Push actions computed beforehand are respected.
        let event = make_event(other_user_id, vec![Action::Notify]);
        let mut receipts = ReadReceipts::default();
        receipts.process_event(&event, user_id.into());
        assert_eq!(receipts.num_unread, 1);
        assert_eq!(receipts.num_mentions, 0);
        assert_eq!(receipts.num_notifications, 1);

        let event = make_event(
            other_user_id,
            vec![Action::SetTweak(Tweak::Highlight(HighlightTweakValue::Yes))],
        );
        let mut receipts = ReadReceipts::default();
        receipts.process_event(&event, user_id.into());
        assert_eq!(receipts.num_unread, 1);
        assert_eq!(receipts.num_mentions, 1);
        assert_eq!(receipts.num_notifications, 0);

        let event = make_event(
            other_user_id,
            vec![Action::SetTweak(Tweak::Highlight(HighlightTweakValue::Yes)), Action::Notify],
        );
        let mut receipts = ReadReceipts::default();
        receipts.process_event(&event, user_id.into());
        assert_eq!(receipts.num_unread, 1);
        assert_eq!(receipts.num_mentions, 1);
        assert_eq!(receipts.num_notifications, 1);

        // Technically this `push_actions` set would be a bug somewhere else,
        // but let's make sure to resist against it.
        let event = make_event(other_user_id, vec![Action::Notify, Action::Notify]);
        let mut receipts = ReadReceipts::default();
        receipts.process_event(&event, user_id.into());
        assert_eq!(receipts.num_unread, 1);
        assert_eq!(receipts.num_mentions, 0);
        assert_eq!(receipts.num_notifications, 1);
    }

    #[test]
    fn test_find_and_process_events() {
        let ev0 = event_id!("$0");
        let user_id = User::Alice;

        // When provided with no events, we report not finding the event to
        // which the receipt relates.
        let mut receipts = ReadReceipts::default();
        assert!(receipts.find_and_process_events(ev0, user_id.into(), [].iter().rev()).not());
        assert_eq!(receipts.num_unread, 0);
        assert_eq!(receipts.num_notifications, 0);
        assert_eq!(receipts.num_mentions, 0);

        // When provided with one event, that's not the receipt event, we don't
        // count it.
        fn make_event(event_id: &EventId) -> TimelineEvent {
            EventFactory::new().text_msg("A").sender(User::Bob).event_id(event_id).into()
        }

        let mut receipts = ReadReceipts {
            num_unread: 42,
            num_notifications: 13,
            num_mentions: 37,
            ..Default::default()
        };
        assert!(
            receipts
                .find_and_process_events(
                    ev0,
                    user_id.into(),
                    [make_event(event_id!("$1"))].iter().rev()
                )
                .not()
        );
        assert_eq!(receipts.num_unread, 42);
        assert_eq!(receipts.num_notifications, 13);
        assert_eq!(receipts.num_mentions, 37);

        // When provided with one event that's the receipt target, we find it,
        // reset the count, and since there's nothing else, we stop there and
        // end up with zero counts.
        let mut receipts = ReadReceipts {
            num_unread: 42,
            num_notifications: 13,
            num_mentions: 37,
            ..Default::default()
        };
        assert!(receipts.find_and_process_events(
            ev0,
            user_id.into(),
            [make_event(ev0)].iter().rev()
        ));
        assert_eq!(receipts.num_unread, 0);
        assert_eq!(receipts.num_notifications, 0);
        assert_eq!(receipts.num_mentions, 0);

        // When provided with multiple events and not the receipt event, we do
        // not count anything..
        let mut receipts = ReadReceipts {
            num_unread: 42,
            num_notifications: 13,
            num_mentions: 37,
            ..Default::default()
        };
        assert!(
            receipts
                .find_and_process_events(
                    ev0,
                    user_id.into(),
                    [
                        make_event(event_id!("$1")),
                        make_event(event_id!("$2")),
                        make_event(event_id!("$3"))
                    ]
                    .iter()
                    .rev(),
                )
                .not()
        );
        assert_eq!(receipts.num_unread, 42);
        assert_eq!(receipts.num_notifications, 13);
        assert_eq!(receipts.num_mentions, 37);

        // When provided with multiple events including one that's the receipt
        // event, we find it and count from it.
        let mut receipts = ReadReceipts {
            num_unread: 42,
            num_notifications: 13,
            num_mentions: 37,
            ..Default::default()
        };
        assert!(
            receipts.find_and_process_events(
                ev0,
                user_id.into(),
                [
                    make_event(event_id!("$1")),
                    make_event(ev0),
                    make_event(event_id!("$2")),
                    make_event(event_id!("$3"))
                ]
                .iter()
                .rev(),
            )
        );
        assert_eq!(receipts.num_unread, 2);
        assert_eq!(receipts.num_notifications, 0);
        assert_eq!(receipts.num_mentions, 0);

        // Even if duplicates are present in the new events list, the count is
        // correct.
        let mut receipts = ReadReceipts {
            num_unread: 42,
            num_notifications: 13,
            num_mentions: 37,
            ..Default::default()
        };
        assert!(
            receipts.find_and_process_events(
                ev0,
                user_id.into(),
                [
                    make_event(ev0),
                    make_event(event_id!("$1")),
                    make_event(ev0),
                    make_event(event_id!("$2")),
                    make_event(event_id!("$3"))
                ]
                .iter()
                .rev(),
            )
        );
        assert_eq!(receipts.num_unread, 2);
        assert_eq!(receipts.num_notifications, 0);
        assert_eq!(receipts.num_mentions, 0);
    }

    #[test]
    fn test_compute_unread_counts_with_threading_enabled() {
        fn make_in_thread_event(
            user_id: User,
            room_id: TestRoom,
            thread_root: &EventId,
        ) -> TimelineEvent {
            EventFactory::new()
                .room(room_id)
                .text_msg("A")
                .sender(user_id)
                .event_id(event_id!("$ida"))
                .in_thread(thread_root, event_id!("$latest_event"))
                .into_event()
        }

        let mut receipts = ReadReceipts::default();

        let state_store = MemoryStore::new();
        let room_id = TestRoom::Default;
        let own_alice = User::Alice;
        let bob = User::Bob;

        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: true,
            threaded_edit_targets: &HashMap::new(),
            state_store: &state_store,
        };

        // Threaded messages from myself or other users shouldn't change the
        // unread counts.
        for event in [
            make_in_thread_event(own_alice, room_id, event_id!("$some_thread_root")),
            make_in_thread_event(own_alice, room_id, event_id!("$some_other_thread_root")),
            make_in_thread_event(bob, room_id, event_id!("$some_thread_root")),
            make_in_thread_event(bob, room_id, event_id!("$some_other_thread_root")),
        ]
        .into_iter()
        .filter(|event| event_filter.filter(event))
        {
            receipts.process_event(&event, own_alice.into());
        }

        assert_eq!(receipts.num_unread, 0);
        assert_eq!(receipts.num_mentions, 0);
        assert_eq!(receipts.num_notifications, 0);

        // Processing an unthreaded message should still count as unread.
        for event in [EventFactory::new()
            .room(room_id)
            .text_msg("A")
            .sender(bob)
            .event_id(event_id!("$ida"))
            .into_event()]
        .into_iter()
        .filter(|event| event_filter.filter(event))
        {
            receipts.process_event(&event, own_alice.into());
        }

        assert_eq!(receipts.num_unread, 1);
        assert_eq!(receipts.num_mentions, 0);
        assert_eq!(receipts.num_notifications, 0);
    }

    #[async_test]
    async fn test_edit_of_in_thread_event_does_not_count_in_main_timeline() {
        let room_id = TestRoom::Default;
        let own_alice = User::Alice;
        let bob = User::Bob;

        let f = EventFactory::new().room(room_id).sender(bob);

        let mention_actions =
            vec![Action::Notify, Action::SetTweak(Tweak::Highlight(HighlightTweakValue::Yes))];

        // A thread root M1, an in-thread reply T1, and an edit of T1 that
        // mentions the user.
        let m1_id = event_id!("$m1");
        let t1_id = event_id!("$t1");
        let m1 = f.text_msg("M1").event_id(m1_id).into_event();
        let t1 = f.text_msg("T1").event_id(t1_id).in_thread(m1_id, m1_id).into_event();
        let mut t1_edit = f
            .text_msg("* T1, hi alice")
            .edit(t1_id, MessageType::text_plain("T1, hi alice").into())
            .event_id(event_id!("$t1_edit"))
            .into_event();
        t1_edit.set_push_actions(mention_actions.clone());

        // A main-timeline message M2, and an edit of M2 that mentions the user.
        let m2_id = event_id!("$m2");
        let m2 = f.text_msg("M2").event_id(m2_id).into_event();
        let mut m2_edit = f
            .text_msg("* M2, hi alice")
            .edit(m2_id, MessageType::text_plain("M2, hi alice").into())
            .event_id(event_id!("$m2_edit"))
            .into_event();
        m2_edit.set_push_actions(mention_actions);

        let mut linked_chunk = EventLinkedChunk::new();
        linked_chunk.push_live_events(
            None,
            &[m1.clone(), t1.clone(), t1_edit.clone(), m2.clone(), m2_edit.clone()],
        );

        let mut targets = EditTargetCache::new();
        find_threaded_edit_targets(&linked_chunk, None, &mut targets, |_| async { None }).await;

        let state_store = MemoryStore::new();
        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: true,
            threaded_edit_targets: &targets,
            state_store: &state_store,
        };

        // The in-thread event and its edit belong to the thread, not to the
        // main timeline.
        assert!(event_filter.filter(&t1).not());
        assert!(event_filter.filter(&t1_edit).not());

        // Main-timeline events and their edits are unaffected.
        assert!(event_filter.filter(&m1));
        assert!(event_filter.filter(&m2));
        assert!(event_filter.filter(&m2_edit));

        // Only the main-timeline events are counted for the room: the mention
        // in the edit of T1 isn't, but the one in the edit of M2 is.
        let mut receipts = ReadReceipts::default();
        for (_, event) in linked_chunk.events() {
            if event_filter.filter(event) {
                receipts.process_event(event, own_alice.into());
            }
        }

        assert_eq!(receipts.num_unread, 2);
        assert_eq!(receipts.num_notifications, 1);
        assert_eq!(receipts.num_mentions, 1);
    }

    /// Follows the steps of the bug report: a thread root M1 and a reply T1
    /// are read by the user, then T1 is edited to mention the user, and the
    /// user reads the room and the thread again. All the counts must go back
    /// to zero.
    #[async_test]
    async fn test_threaded_edit_mentioning_user_is_cleared_by_room_and_thread_receipts() {
        let room_id = TestRoom::Default;
        let own_alice = User::Alice;
        let f = EventFactory::new().room(room_id).sender(User::Bob);

        let m1_id = event_id!("$m1");
        let t1_id = event_id!("$t1");
        let t1_edit_id = event_id!("$t1_edit");

        let m1 = f.text_msg("M1").event_id(m1_id).into_event();
        let t1 = f.text_msg("T1").event_id(t1_id).in_thread(m1_id, m1_id).into_event();
        let mut t1_edit = f
            .text_msg("* T1, hi alice")
            .edit(t1_id, MessageType::text_plain("T1, hi alice").into())
            .event_id(t1_edit_id)
            .into_event();
        t1_edit.set_push_actions(vec![
            Action::Notify,
            Action::SetTweak(Tweak::Highlight(HighlightTweakValue::Yes)),
        ]);

        let room_receipt = f
            .read_receipts()
            .add(m1_id, own_alice, ReceiptType::Read, ReceiptThread::Unthreaded)
            .into_content();
        let thread_receipt_on_t1 = f
            .read_receipts()
            .add(t1_id, own_alice, ReceiptType::Read, ReceiptThread::Thread(m1_id.to_owned()))
            .into_content();
        let thread_receipt_on_edit = f
            .read_receipts()
            .add(t1_edit_id, own_alice, ReceiptType::Read, ReceiptThread::Thread(m1_id.to_owned()))
            .into_content();

        let counts = |receipts: &ReadReceipts| {
            [receipts.num_unread, receipts.num_notifications, receipts.num_mentions]
        };

        let state_store = MemoryStore::new();
        let thread_filter = ThreadReadReceiptEventFilter {
            room_id: room_id.into(),
            thread_id: m1_id,
            state_store: &state_store,
        };

        // The room contains all the events; the thread only the in-thread ones.
        let mut room_chunk = EventLinkedChunk::new();
        room_chunk.push_live_events(None, &[m1.clone(), t1.clone()]);
        let mut thread_chunk = EventLinkedChunk::new();
        thread_chunk.push_live_events(None, std::slice::from_ref(&t1));

        let mut room_receipts = ReadReceipts::default();
        let mut thread_receipts = ReadReceipts::default();

        // The user reads the room and the thread: nothing is unread.
        let mut targets = EditTargetCache::new();
        find_threaded_edit_targets(&room_chunk, None, &mut targets, |_| async { None }).await;
        compute_unread_counts(
            own_alice.into(),
            Some(&room_receipt),
            &room_chunk,
            &room_filter(&state_store, &targets),
            &mut room_receipts,
            None,
        )
        .await;
        compute_unread_counts(
            own_alice.into(),
            Some(&thread_receipt_on_t1),
            &thread_chunk,
            &thread_filter,
            &mut thread_receipts,
            None,
        )
        .await;
        assert_eq!(counts(&room_receipts), [0, 0, 0]);
        assert_eq!(counts(&thread_receipts), [0, 0, 0]);

        // The sender edits T1 to mention the user. The edit is received in the
        // room and in the thread.
        room_chunk.push_live_events(None, &[t1_edit.clone()]);
        thread_chunk.push_live_events(None, &[t1_edit.clone()]);

        // Without attributing the edit to the thread (the behaviour before the
        // fix), the edit is counted in the main timeline, where it can never be
        // read.
        let mut unfixed_room_receipts = room_receipts.clone();
        compute_unread_counts(
            own_alice.into(),
            None,
            &room_chunk,
            &room_filter(&state_store, &EditTargetCache::new()),
            &mut unfixed_room_receipts,
            None,
        )
        .await;
        assert_eq!(counts(&unfixed_room_receipts), [0, 1, 1]);

        // With the fix, the edit belongs to the thread only.
        find_threaded_edit_targets(&room_chunk, None, &mut targets, |_| async { None }).await;
        assert_eq!(targets.get(t1_id), Some(&true));
        compute_unread_counts(
            own_alice.into(),
            None,
            &room_chunk,
            &room_filter(&state_store, &targets),
            &mut room_receipts,
            None,
        )
        .await;
        compute_unread_counts(
            own_alice.into(),
            None,
            &thread_chunk,
            &thread_filter,
            &mut thread_receipts,
            None,
        )
        .await;
        assert_eq!(counts(&room_receipts), [0, 0, 0]);
        assert_eq!(counts(&thread_receipts), [0, 1, 1]);

        // The user opens the room and the thread: everything is read.
        compute_unread_counts(
            own_alice.into(),
            Some(&room_receipt),
            &room_chunk,
            &room_filter(&state_store, &targets),
            &mut room_receipts,
            None,
        )
        .await;
        compute_unread_counts(
            own_alice.into(),
            Some(&thread_receipt_on_edit),
            &thread_chunk,
            &thread_filter,
            &mut thread_receipts,
            None,
        )
        .await;
        assert_eq!(counts(&room_receipts), [0, 0, 0]);
        assert_eq!(counts(&thread_receipts), [0, 0, 0]);
    }

    /// Pins how an edit of an in-thread event counts in its own thread: it is
    /// not a new unread message, but its notification and its mention are
    /// counted for the thread, until the thread is read up to the edit.
    #[async_test]
    async fn test_threaded_edit_is_counted_in_its_thread_until_it_is_read() {
        let room_id = TestRoom::Default;
        let own_alice = User::Alice;
        let f = EventFactory::new().room(room_id).sender(User::Bob);

        let m1_id = event_id!("$m1");
        let t1_id = event_id!("$t1");
        let t1_edit_id = event_id!("$t1_edit");

        let m1 = f.text_msg("M1").event_id(m1_id).into_event();
        let t1 = f.text_msg("T1").event_id(t1_id).in_thread(m1_id, m1_id).into_event();
        let mut t1_edit = f
            .text_msg("* T1, hi alice")
            .edit(t1_id, MessageType::text_plain("T1, hi alice").into())
            .event_id(t1_edit_id)
            .into_event();
        t1_edit.set_push_actions(vec![
            Action::Notify,
            Action::SetTweak(Tweak::Highlight(HighlightTweakValue::Yes)),
        ]);

        let room_receipt = f
            .read_receipts()
            .add(m1_id, own_alice, ReceiptType::Read, ReceiptThread::Unthreaded)
            .into_content();
        let thread_receipt_on_t1 = f
            .read_receipts()
            .add(t1_id, own_alice, ReceiptType::Read, ReceiptThread::Thread(m1_id.to_owned()))
            .into_content();
        let thread_receipt_on_edit = f
            .read_receipts()
            .add(t1_edit_id, own_alice, ReceiptType::Read, ReceiptThread::Thread(m1_id.to_owned()))
            .into_content();

        let counts = |receipts: &ReadReceipts| {
            [receipts.num_unread, receipts.num_notifications, receipts.num_mentions]
        };

        let state_store = MemoryStore::new();
        let thread_filter = ThreadReadReceiptEventFilter {
            room_id: room_id.into(),
            thread_id: m1_id,
            state_store: &state_store,
        };

        // The room contains all the events; the thread only the in-thread ones.
        let mut room_chunk = EventLinkedChunk::new();
        room_chunk.push_live_events(None, &[m1.clone(), t1.clone(), t1_edit.clone()]);
        let mut thread_chunk = EventLinkedChunk::new();
        thread_chunk.push_live_events(None, &[t1.clone(), t1_edit.clone()]);

        let mut targets = EditTargetCache::new();
        find_threaded_edit_targets(&room_chunk, None, &mut targets, |_| async { None }).await;
        assert_eq!(targets.get(t1_id), Some(&true));

        // The edit isn't counted in the main timeline.
        let mut room_receipts = ReadReceipts::default();
        compute_unread_counts(
            own_alice.into(),
            Some(&room_receipt),
            &room_chunk,
            &room_filter(&state_store, &targets),
            &mut room_receipts,
            None,
        )
        .await;
        assert_eq!(counts(&room_receipts), [0, 0, 0]);

        // It is counted in its thread, as a notification and a mention but
        // not as an unread message, while the thread is only read up to T1.
        let mut thread_receipts = ReadReceipts::default();
        compute_unread_counts(
            own_alice.into(),
            Some(&thread_receipt_on_t1),
            &thread_chunk,
            &thread_filter,
            &mut thread_receipts,
            None,
        )
        .await;
        assert_eq!(counts(&thread_receipts), [0, 1, 1]);

        // Reading the thread up to the edit clears it.
        let mut thread_receipts = ReadReceipts::default();
        compute_unread_counts(
            own_alice.into(),
            Some(&thread_receipt_on_edit),
            &thread_chunk,
            &thread_filter,
            &mut thread_receipts,
            None,
        )
        .await;
        assert_eq!(counts(&thread_receipts), [0, 0, 0]);
    }

    /// An edit must be attributed to a thread even if the edited event isn't
    /// loaded in the room linked chunk, as long as it can be found elsewhere
    /// (e.g. in the event cache store).
    #[async_test]
    async fn test_edit_of_unloaded_in_thread_event_is_resolved_with_lookup() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Bob);

        let m1_id = event_id!("$m1");
        let t1_id = event_id!("$t1");
        let m2_id = event_id!("$m2");

        // An in-thread event, and a main-timeline event, with an edit each.
        let t1 = f.text_msg("T1").event_id(t1_id).in_thread(m1_id, m1_id).into_event();
        let t1_edit = f
            .text_msg("* T1, edited")
            .edit(t1_id, MessageType::text_plain("T1, edited").into())
            .event_id(event_id!("$t1_edit"))
            .into_event();
        let m2 = f.text_msg("M2").event_id(m2_id).into_event();
        let m2_edit = f
            .text_msg("* M2, edited")
            .edit(m2_id, MessageType::text_plain("M2, edited").into())
            .event_id(event_id!("$m2_edit"))
            .into_event();

        // Only the edits are loaded in the room linked chunk.
        let mut room_chunk = EventLinkedChunk::new();
        room_chunk.push_live_events(None, &[t1_edit.clone(), m2_edit.clone()]);

        let state_store = MemoryStore::new();

        // If the edited events can't be found anywhere, nothing is known about
        // the edits, and nothing is remembered.
        let mut targets = EditTargetCache::new();
        find_threaded_edit_targets(&room_chunk, None, &mut targets, |_| async { None }).await;
        assert!(targets.is_empty());
        assert!(room_filter(&state_store, &targets).filter(&t1_edit));

        // Both edited events are in the store.
        let mut store = HashMap::new();
        store.insert(t1_id.to_owned(), t1.clone());
        store.insert(m2_id.to_owned(), m2.clone());

        find_threaded_edit_targets(&room_chunk, None, &mut targets, |id| {
            let found = store.get(&id).cloned();
            async move { found }
        })
        .await;
        assert_eq!(targets.len(), 2);
        assert_eq!(targets.get(t1_id), Some(&true));
        assert_eq!(targets.get(m2_id), Some(&false));

        // The edit of the in-thread event is attributed to its thread, the edit
        // of the main-timeline event isn't.
        let filter = room_filter(&state_store, &targets);
        assert!(filter.filter(&t1_edit).not());
        assert!(filter.filter(&m2_edit));
    }

    /// A room without any edit among the events the count looks at triggers no
    /// lookup, and nothing is allocated to remember targets.
    #[async_test]
    async fn test_no_lookup_without_edits_among_visited_events() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Bob);

        let m1_id = event_id!("$m1");
        let m1 = f.text_msg("M1").event_id(m1_id).into_event();
        let m2 = f.text_msg("M2").event_id(event_id!("$m2")).into_event();

        // An edit of an event that isn't loaded.
        let old_edit = f
            .text_msg("* T0, edited")
            .edit(event_id!("$t0"), MessageType::text_plain("T0, edited").into())
            .event_id(event_id!("$old_edit"))
            .into_event();

        let lookups = Cell::new(0);
        let mut targets = EditTargetCache::new();

        // There is no edit at all.
        let mut room_chunk = EventLinkedChunk::new();
        room_chunk.push_live_events(None, &[m1.clone(), m2.clone()]);

        find_threaded_edit_targets(&room_chunk, None, &mut targets, |_| {
            lookups.set(lookups.get() + 1);
            async { None }
        })
        .await;
        assert_eq!(lookups.get(), 0);
        assert_eq!(targets.capacity(), 0);

        // The only edit is older than the latest active receipt, on M1: the
        // count never looks at it.
        let mut room_chunk = EventLinkedChunk::new();
        room_chunk.push_live_events(None, &[old_edit, m1, m2]);

        find_threaded_edit_targets(&room_chunk, Some(m1_id), &mut targets, |_| {
            lookups.set(lookups.get() + 1);
            async { None }
        })
        .await;
        assert_eq!(lookups.get(), 0);
        assert_eq!(targets.capacity(), 0);
    }

    /// A target that was looked up once isn't looked up again by the next
    /// computations, unless it couldn't be found.
    #[async_test]
    async fn test_target_looked_up_once_is_not_looked_up_again() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Bob);

        let m1_id = event_id!("$m1");
        let t1_id = event_id!("$t1");
        let t1 = f.text_msg("T1").event_id(t1_id).in_thread(m1_id, m1_id).into_event();
        let t1_edit = f
            .text_msg("* T1, edited")
            .edit(t1_id, MessageType::text_plain("T1, edited").into())
            .event_id(event_id!("$t1_edit"))
            .into_event();
        let lost_edit = f
            .text_msg("* L1, edited")
            .edit(event_id!("$l1"), MessageType::text_plain("L1, edited").into())
            .event_id(event_id!("$lost_edit"))
            .into_event();

        // Only T1 can be found in the store.
        let mut store = HashMap::new();
        store.insert(t1_id.to_owned(), t1);

        let lookups = Cell::new(0);
        let mut targets = EditTargetCache::new();

        // Only the edit of T1 is loaded, and T1 itself isn't.
        let mut room_chunk = EventLinkedChunk::new();
        room_chunk.push_live_events(None, &[t1_edit]);

        for _ in 0..2 {
            find_threaded_edit_targets(&room_chunk, None, &mut targets, |id| {
                lookups.set(lookups.get() + 1);
                let found = store.get(&id).cloned();
                async move { found }
            })
            .await;
        }
        assert_eq!(lookups.get(), 1);
        assert_eq!(targets.get(t1_id), Some(&true));

        // The target of the other edit can't be found: it isn't remembered,
        // since the edited event may arrive later, so it is looked up again.
        // T1 isn't.
        room_chunk.push_live_events(None, &[lost_edit]);

        for _ in 0..2 {
            find_threaded_edit_targets(&room_chunk, None, &mut targets, |id| {
                lookups.set(lookups.get() + 1);
                let found = store.get(&id).cloned();
                async move { found }
            })
            .await;
        }
        assert_eq!(lookups.get(), 3);
        assert_eq!(targets.len(), 1);
    }

    #[test]
    fn test_select_best_receipt_noop() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Alice);

        // Create a non-empty linked chunk, with no messages sent by the current
        // user.
        let mut linked_chunk = EventLinkedChunk::new();
        linked_chunk.push_events(vec![
            f.text_msg("Event 1").event_id(event_id!("$1")).into_event(),
            f.text_msg("Event 2").event_id(event_id!("$2")).into_event(),
            f.text_msg("Event 3").event_id(event_id!("$3")).into_event(),
        ]);

        let state_store = MemoryStore::new();
        let own_user_id = User::Default;

        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: false,
            threaded_edit_targets: &HashMap::new(),
            state_store: &state_store,
        };

        // When there are no pending receipts,
        let mut pending_receipts = RingBuffer::new(NonZeroUsize::new(16).unwrap());
        // And no new receipt,
        let new_receipt_event = None;
        // And no active receipt,
        let active_receipt = None;

        // Then there's no best receipt.
        let receipt = select_best_receipt(
            own_user_id.into(),
            &linked_chunk,
            &event_filter,
            &mut pending_receipts,
            new_receipt_event,
            active_receipt,
        );
        assert!(receipt.is_none());
        // And there are no pending receipts.
        assert!(pending_receipts.is_empty());
    }

    #[test]
    fn test_select_best_receipt_implicit() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Alice);
        let own_user_id = User::Default;

        // Create a non-empty linked chunk, with one message sent by the current
        // user, which will act as an implicit read receipt.
        let mut linked_chunk = EventLinkedChunk::new();
        linked_chunk.push_events(vec![
            f.text_msg("Event 1").event_id(event_id!("$1")).into_event(),
            f.text_msg("Event 2").event_id(event_id!("$2")).sender(own_user_id).into_event(),
            f.text_msg("Event 3").event_id(event_id!("$3")).into_event(),
        ]);

        // When there are no pending receipts,
        let mut pending_receipts = RingBuffer::new(NonZeroUsize::new(16).unwrap());
        // And no new receipt,
        let new_receipt_event = None;
        // And no active receipt,
        let active_receipt = None;

        let state_store = MemoryStore::new();
        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: false,
            threaded_edit_targets: &HashMap::new(),
            state_store: &state_store,
        };

        // Then there's a new best receipt, which is the implicit one.
        let receipt = select_best_receipt(
            own_user_id.into(),
            &linked_chunk,
            &event_filter,
            &mut pending_receipts,
            new_receipt_event,
            active_receipt,
        );
        assert_eq!(receipt.unwrap(), "$2");
        // And there are no pending receipts.
        assert!(pending_receipts.is_empty());
    }

    #[test]
    fn test_select_best_receipt_active_receipt() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Alice);

        // Create a non-empty linked chunk, with no messages sent by the current
        // user.
        let mut linked_chunk = EventLinkedChunk::new();
        linked_chunk.push_events(vec![
            f.text_msg("Event 1").event_id(event_id!("$1")).into_event(),
            f.text_msg("Event 2").event_id(event_id!("$2")).into_event(),
            f.text_msg("Event 3").event_id(event_id!("$3")).into_event(),
        ]);

        let own_user_id = User::Default;

        // When there are no pending receipts,
        let mut pending_receipts = RingBuffer::new(NonZeroUsize::new(16).unwrap());
        // And no new receipt,
        let new_receipt_event = None;
        // And an active receipt pointing at $2,
        let active_receipt = Some(event_id!("$2"));

        let state_store = MemoryStore::new();
        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: false,
            threaded_edit_targets: &HashMap::new(),
            state_store: &state_store,
        };

        // Then the best receipt is still $2.
        let receipt = select_best_receipt(
            own_user_id.into(),
            &linked_chunk,
            &event_filter,
            &mut pending_receipts,
            new_receipt_event,
            active_receipt,
        );
        assert_eq!(receipt.unwrap(), "$2");
        // And there are no pending receipts.
        assert!(pending_receipts.is_empty());
    }

    #[test]
    fn test_select_best_receipt_new_receipt_event() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Alice);
        let own_user_id = User::Default;

        // Create a non-empty linked chunk, with no messages sent by the current
        // user.
        let mut linked_chunk = EventLinkedChunk::new();
        linked_chunk.push_events(vec![
            f.text_msg("Event 1").event_id(event_id!("$1")).into_event(),
            f.text_msg("Event 2").event_id(event_id!("$2")).into_event(),
            f.text_msg("Event 3").event_id(event_id!("$3")).into_event(),
        ]);

        // When there are no pending receipts,
        let mut pending_receipts = RingBuffer::new(NonZeroUsize::new(16).unwrap());

        // And a new receipt event which points to $2,
        let new_receipt_event = Some(
            f.read_receipts()
                .add(event_id!("$2"), own_user_id, ReceiptType::Read, ReceiptThread::Unthreaded)
                .into_content(),
        );

        // And no active receipt,
        let active_receipt = None;

        let state_store = MemoryStore::new();
        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: false,
            threaded_edit_targets: &HashMap::new(),
            state_store: &state_store,
        };

        // Then there's a new best receipt, which is the explicit one from the
        // event
        let receipt = select_best_receipt(
            own_user_id.into(),
            &linked_chunk,
            &event_filter,
            &mut pending_receipts,
            new_receipt_event.as_ref(),
            active_receipt,
        );
        assert_eq!(receipt.unwrap(), "$2");
        // And there are no pending receipts.
        assert!(pending_receipts.is_empty());
    }

    #[test]
    fn test_select_best_receipt_stashes_pending_receipts() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Alice);
        let own_user_id = User::Default;

        // Create a non-empty linked chunk, with no messages sent by the current
        // user.
        let mut linked_chunk = EventLinkedChunk::new();
        linked_chunk.push_events(vec![
            f.text_msg("Event 1").event_id(event_id!("$1")).into_event(),
            f.text_msg("Event 2").event_id(event_id!("$2")).into_event(),
            f.text_msg("Event 3").event_id(event_id!("$3")).into_event(),
        ]);

        // When there are no pending receipts,
        let mut pending_receipts = RingBuffer::new(NonZeroUsize::new(16).unwrap());

        // And a new receipt event, for an event we don't know about,
        let new_receipt_event = Some(
            f.read_receipts()
                .add(event_id!("$4"), own_user_id, ReceiptType::Read, ReceiptThread::Unthreaded)
                .into_content(),
        );

        // And no active receipt,
        let active_receipt = None;

        let state_store = MemoryStore::new();
        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: false,
            threaded_edit_targets: &HashMap::new(),
            state_store: &state_store,
        };

        // Then there's no new best receipts.
        let receipt = select_best_receipt(
            own_user_id.into(),
            &linked_chunk,
            &event_filter,
            &mut pending_receipts,
            new_receipt_event.as_ref(),
            active_receipt,
        );

        assert!(receipt.is_none());
        // And there's a new pending receipt for $4.
        assert_eq!(pending_receipts.len(), 1);
        assert_eq!(pending_receipts.get(0).unwrap(), "$4");
    }

    #[test]
    fn test_select_best_receipt_matched_pending_receipt() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Alice);
        let own_user_id = User::Default;

        // Create a non-empty linked chunk, with no messages sent by the current
        // user.
        let mut linked_chunk = EventLinkedChunk::new();
        linked_chunk.push_events(vec![
            f.text_msg("Event 1").event_id(event_id!("$1")).into_event(),
            f.text_msg("Event 2").event_id(event_id!("$2")).into_event(),
            f.text_msg("Event 3").event_id(event_id!("$3")).into_event(),
        ]);

        // When there is a pending receipt for $2,
        let mut pending_receipts = RingBuffer::new(NonZeroUsize::new(16).unwrap());
        pending_receipts.push(owned_event_id!("$2"));

        // And no new receipt event,
        let new_receipt_event = None;

        // And no active receipt,
        let active_receipt = None;

        let state_store = MemoryStore::new();
        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: false,
            threaded_edit_targets: &HashMap::new(),
            state_store: &state_store,
        };

        // Then there's a new best receipt, which is the matched pending
        // receipt.
        let receipt = select_best_receipt(
            own_user_id.into(),
            &linked_chunk,
            &event_filter,
            &mut pending_receipts,
            new_receipt_event.as_ref(),
            active_receipt,
        );
        assert_eq!(receipt.unwrap(), "$2");
        // And there are no more pending receipts.
        assert!(pending_receipts.is_empty());
    }

    #[test]
    fn test_select_best_receipt_mixed() {
        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Alice);
        let own_user_id = User::Default;

        // Create a non-empty linked chunk, with one message sent by the current
        // user, which will act as an implicit read receipt.
        let mut linked_chunk = EventLinkedChunk::new();
        linked_chunk.push_events(vec![
            f.text_msg("Event 1").event_id(event_id!("$1")).into_event(),
            f.text_msg("Event 2").event_id(event_id!("$2")).into_event(),
            f.text_msg("Event 3").event_id(event_id!("$3")).sender(own_user_id).into_event(),
            f.text_msg("Event 4").event_id(event_id!("$4")).into_event(),
            f.text_msg("Event 5").event_id(event_id!("$5")).into_event(),
        ]);

        // When there is a pending receipt for $2, and $6,
        let mut pending_receipts = RingBuffer::new(NonZeroUsize::new(16).unwrap());
        pending_receipts.push(owned_event_id!("$2"));
        pending_receipts.push(owned_event_id!("$6"));

        // And a new receipt event pointing at $4 and $6,
        let new_receipt_event = Some(
            f.read_receipts()
                .add(event_id!("$4"), own_user_id, ReceiptType::Read, ReceiptThread::Unthreaded)
                .add(event_id!("$7"), own_user_id, ReceiptType::ReadPrivate, ReceiptThread::Main)
                .into_content(),
        );

        // And an active receipt point at $1,
        let active_receipt = Some(event_id!("$1"));

        let state_store = MemoryStore::new();
        let event_filter = RoomReadReceiptEventFilter {
            room_id: room_id.into(),
            with_threading_support: false,
            threaded_edit_targets: &HashMap::new(),
            state_store: &state_store,
        };

        // Then there's a new best receipt, which is the most advanced in the
        // linked chunk: $4.
        let receipt = select_best_receipt(
            own_user_id.into(),
            &linked_chunk,
            &event_filter,
            &mut pending_receipts,
            new_receipt_event.as_ref(),
            active_receipt,
        );
        assert_eq!(receipt.unwrap(), "$4");

        // Receipt 6 is still pending, and there's a new pending receipt for 7
        // too. ($2 has been cleaned because it has been seen).
        assert_eq!(pending_receipts.len(), 2);
        assert!(pending_receipts.iter().any(|ev| ev == event_id!("$6")));
        assert!(pending_receipts.iter().any(|ev| ev == event_id!("$7")));
    }

    #[test]
    fn test_maybe_receipt_event_content_from_empty_iterator() {
        let maybe: MaybeReceiptEventContent = std::iter::empty().collect();

        assert!(maybe.is_none());
    }

    #[test]
    fn test_maybe_receipt_event_content_from_iterator() {
        let maybe: MaybeReceiptEventContent = vec![(
            &event_id!("$ev").to_owned(),
            (
                &ReceiptType::Read,
                (User::Alice.into(), &Receipt::new(MilliSecondsSinceUnixEpoch::now())),
            ),
        )]
        .into_iter()
        .collect();

        assert!(maybe.is_some());

        let receipt_event_content = maybe.into_inner().unwrap();
        assert_eq!(receipt_event_content.len(), 1);
        assert!(receipt_event_content.contains_key(event_id!("$ev")));
    }
}
