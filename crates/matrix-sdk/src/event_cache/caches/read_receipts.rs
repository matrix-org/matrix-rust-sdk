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
    collections::{BTreeMap, HashSet},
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
        receipt::{Receipt, ReceiptEventContent, ReceiptThread, ReceiptType},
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
        acknowledged_event_id: Option<&EventId>,
        user_id: &UserId,
        events: impl Iterator<Item = (&'a TimelineEvent, bool)>,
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
    /// event (so that only the events after the receipt are visited), along
    /// with a bool representing when the event is a candidate, i.e. it is not
    /// filtered by [`EventFilter::is_candidate`].
    #[instrument(skip_all)]
    fn find_and_process_events<'a>(
        &mut self,
        acknowledged_event_id: Option<&EventId>,
        user_id: &UserId,
        events: impl Iterator<Item = (&'a TimelineEvent, bool)>,
    ) -> bool {
        // Keep the previous counts, in case the receipt event isn't found.
        let (num_unread, num_notifications, num_mentions) =
            (self.num_unread, self.num_notifications, self.num_mentions);

        self.reset();

        for (event, is_candidate) in events {
            // Sliding sync sometimes sends the same event multiple times, so it
            // can be at the beginning and end of a batch, for instance. In that
            // case, only the events after the most recent occurrence of the
            // event matching the receipt must be counted: since we're iterating
            // backwards, it's the first one we see.

            let event_id = event.event_id();

            // The event is invalid: should be unreachable, but let's skip it.
            //
            // This test is needed to not collude with `acknowledged_event_id`
            // being `None`.
            if event_id.is_none() {
                continue;
            }

            if event_id == acknowledged_event_id {
                trace!("Found the event the receipt was referring to! Stopping the count.");
                return true;
            }

            if is_candidate {
                self.process_event(event, user_id);
            }
        }

        if acknowledged_event_id.is_some() {
            // The receipt event hasn't been found: restore the previous counts.
            self.num_unread = num_unread;
            self.num_notifications = num_notifications;
            self.num_mentions = num_mentions;

            return false;
        }

        true
    }
}

/// A trait to filter events from a [`LinkedChunk`] that will be consumed by
/// this module.
pub trait EventFilter {
    /// Room ID of the room containing all the events.
    fn room_id(&self) -> &RoomId;

    /// Decide whether an event is a candidate for a read receipt.
    fn is_candidate(&self, event: &TimelineEvent) -> bool;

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

    /// The state store to access stored receipt events.
    state_store: &'cache DynStateStore,
}

impl<'cache> RoomReadReceiptEventFilter<'cache> {
    /// Construct a new [`ReadReceiptsForRoom`].
    pub fn new(
        room_event_cache_state: &'cache super::room::RoomEventCacheState,
        state_store: &'cache DynStateStore,
    ) -> Self {
        Self {
            room_id: &room_event_cache_state.room_id,
            with_threading_support: room_event_cache_state.enabled_thread_support,
            state_store,
        }
    }
}

impl<'cache> EventFilter for RoomReadReceiptEventFilter<'cache> {
    fn room_id(&self) -> &RoomId {
        self.room_id
    }

    fn is_candidate(&self, event: &TimelineEvent) -> bool {
        // This type is built from a `RoomEventCacheState`. The room event cache
        // contains all events, including in-thread events. We need to filter
        // them!

        // If threads are disabled, we accept `event`.
        !self.with_threading_support
        // or, we accept `event` if and only if it doesn't have a thread root.
        || extract_thread_root(event.raw()).is_none()
    }

    fn receipt_thread_matches(&self, receipt_thread: &ReceiptThread) -> bool {
        matches!(receipt_thread, ReceiptThread::Unthreaded | ReceiptThread::Main)
    }

    async fn stored_receipt_event_for_user(
        &self,
        user_id: &UserId,
        receipt_type: ReceiptType,
    ) -> Option<(OwnedEventId, Receipt)> {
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

/// Type to filter in-thread events that are candidates for read receipts.
pub struct ThreadReadReceiptEventFilter<'cache> {
    /// The room ID.
    room_id: &'cache RoomId,

    /// The thread ID.
    thread_id: &'cache EventId,

    /// The state store to access stored receipt events.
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

    fn is_candidate(&self, _event: &TimelineEvent) -> bool {
        // This type is built from a `ThreadEventCacheState`. The thread event
        // cache contains all in-thread events for this particular thread. No
        // need to filter them.
        true
    }

    fn receipt_thread_matches(&self, receipt_thread: &ReceiptThread) -> bool {
        match receipt_thread {
            ReceiptThread::Unthreaded => true,
            ReceiptThread::Thread(thread_id) => self.thread_id == thread_id,
            _ => false,
        }
    }

    async fn stored_receipt_event_for_user(
        &self,
        user_id: &UserId,
        receipt_type: ReceiptType,
    ) -> Option<(OwnedEventId, Receipt)> {
        for receipt_thread in
            [ReceiptThread::Unthreaded, ReceiptThread::Thread(self.thread_id.to_owned())]
        {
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

    for (event, event_id) in
        // Scan **ALL** events to find the targeted event.
        linked_chunk.revents().filter_map(|(_pos, event)| Some((event, event.event_id()?)))
    {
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
            else if event.sender().as_deref() == Some(user_id) && event_filter.is_candidate(event)
            {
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

    if let Some(acknowledged_event_id) = better_receipt {
        // We've found the ID of an event to which the receipt attaches. The
        // associated event may either come from the new batch of events
        // associated to this sync, or it may live in the past timeline events
        // we know about.

        // First, save the acknowledged event id as the latest one that has a
        // read receipt.
        trace!(%acknowledged_event_id, "Saving a new active read receipt");
        read_receipts.latest_active =
            Some(LatestReadReceipt { event_id: acknowledged_event_id.clone() });

        // The event for the receipt is in the linked chunk, so we'll find it
        // and can count safely from here. Iterate backwards, so that only the
        // events after the receipt are visited, instead of the whole linked
        // chunk.
        read_receipts.find_and_process_events(
            Some(&acknowledged_event_id),
            user_id,
            linked_chunk.revents().map(|(_pos, event)| (event, event_filter.is_candidate(event))),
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
    read_receipts.find_and_process_events(
        None,
        user_id,
        linked_chunk.revents().map(|(_pos, event)| (event, event_filter.is_candidate(event))),
    );

    debug!(?read_receipts, "no better receipt");
}

/// Is the event worth marking a timeline as unread?
fn marks_as_unread(event: &Raw<AnySyncTimelineEvent>, user_id: &UserId) -> bool {
    // Parse the sender from the raw event.
    if event.get_field::<OwnedUserId>("sender").ok().flatten().as_deref() == Some(user_id) {
        trace!("not interesting because sent by the current user");
        return false;
    }

    let Some(event_type) = event.get_field::<MessageLikeEventType>("type").ok().flatten() else {
        trace!(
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
            trace!("not interesting because not an interesting message-like");
            return false;
        }
    }

    // Filter out edits.
    if let Some((RelationType::Replacement, _)) = extract_relation(event) {
        trace!("not interesting because edited");
        return false;
    }

    // Filter out redacted events.
    if is_redacted(event) {
        trace!("not interesting because redacted");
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
pub(super) type ReadReceiptTuple<'a> = (&'a EventId, (&'a ReceiptType, (&'a UserId, &'a Receipt)));

/// An inline read receipt, as a tuple, where all values are owned.
pub(super) type OwnedReadReceiptTuple = (OwnedEventId, (ReceiptType, (OwnedUserId, Receipt)));

/// A type representing `Option<ReceiptEventContent>`.
///
/// It is useful because it implements [`FromIterator`], similarly to
/// [`ReceiptEventContent`], except it produces `None` if source iterator is
/// empty instead of an empty `BTreeMap`.
#[derive(Debug)]
pub struct MaybeReceiptEventContent(Option<ReceiptEventContent>);

impl MaybeReceiptEventContent {
    pub fn none() -> Self {
        Self(None)
    }

    pub(in super::super) fn into_inner(self) -> Option<ReceiptEventContent> {
        self.0
    }

    pub(in super::super) fn iter(&self) -> impl Iterator<Item = ReadReceiptTuple<'_>> {
        self.0
            .iter()
            .flat_map(|receipt_event_content| receipt_event_content.iter())
            .flat_map(|(event_id, receipts)| {
                let event_id = event_id.as_ref();

                receipts.iter().map(move |(receipt_type, user_receipts)| {
                    (event_id, (receipt_type, user_receipts))
                })
            })
            .flat_map(|(event_id, (receipt_type, user_receipts))| {
                user_receipts.iter().map(move |(user_id, receipt)| {
                    (event_id, (receipt_type, (user_id.as_ref(), receipt)))
                })
            })
    }
}

impl Default for MaybeReceiptEventContent {
    fn default() -> Self {
        Self::none()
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
        default.extend(iterator);

        default
    }
}

impl<'a> Extend<ReadReceiptTuple<'a>> for MaybeReceiptEventContent {
    fn extend<I>(&mut self, iterator: I)
    where
        I: IntoIterator<Item = ReadReceiptTuple<'a>>,
    {
        self.extend(iterator.into_iter().map(|(event_id, (receipt_type, (user_id, receipt)))| {
            (event_id.to_owned(), (receipt_type.clone(), (user_id.to_owned(), receipt.clone())))
        }))
    }
}

impl Extend<OwnedReadReceiptTuple> for MaybeReceiptEventContent {
    fn extend<I>(&mut self, iterator: I)
    where
        I: IntoIterator<Item = OwnedReadReceiptTuple>,
    {
        let mut iterator = iterator.into_iter().peekable();

        if iterator.peek().is_none() {
            // `iterator` is empty.
            return;
        }

        // Now we can create the default value for `MaybeReceiptEventContent`.
        // Doing that before would create an empty receipt event content even if
        // the iterator is empty.

        let receipt_event_content =
            self.get_or_insert_with(|| ReceiptEventContent(BTreeMap::new()));

        for (event_id, (receipt_type, (user_id, receipt))) in iterator {
            receipt_event_content
                .entry(event_id)
                .or_default()
                .entry(receipt_type)
                .or_default()
                .insert(user_id, receipt);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{iter::empty, num::NonZeroUsize, ops::Not as _};

    use matrix_sdk_base::{read_receipts::ReadReceipts, store::MemoryStore};
    use matrix_sdk_common::{deserialized_responses::TimelineEvent, ring_buffer::RingBuffer};
    use matrix_sdk_test::{TestRoom, User, event_factory::EventFactory};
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
        EventFilter, MaybeReceiptEventContent, OwnedReadReceiptTuple, ReadReceiptsExt as _,
        RoomReadReceiptEventFilter, marks_as_unread, select_best_receipt, stop_on_event_ids,
    };
    use crate::event_cache::caches::{
        event_linked_chunk::EventLinkedChunk, pagination::BackPaginationOutcome,
    };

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
        assert!(receipts.find_and_process_events(Some(ev0), user_id.into(), empty()).not());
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
                    Some(ev0),
                    user_id.into(),
                    [(&make_event(event_id!("$1")), true)].into_iter()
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
            Some(ev0),
            user_id.into(),
            [(&make_event(ev0), true)].into_iter()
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
                    Some(ev0),
                    user_id.into(),
                    [
                        (&make_event(event_id!("$1")), true),
                        (&make_event(event_id!("$2")), true),
                        (&make_event(event_id!("$3")), true),
                    ]
                    .into_iter()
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
                Some(ev0),
                user_id.into(),
                [
                    (&make_event(event_id!("$1")), true),
                    (&make_event(ev0), true),
                    (&make_event(event_id!("$2")), true),
                    (&make_event(event_id!("$3")), true),
                ]
                .into_iter()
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
                Some(ev0),
                user_id.into(),
                [
                    (&make_event(ev0), true),
                    (&make_event(event_id!("$1")), true),
                    (&make_event(ev0), true),
                    (&make_event(event_id!("$2")), true),
                    (&make_event(event_id!("$3")), true),
                ]
                .into_iter()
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
        .filter(|event| event_filter.is_candidate(event))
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
        .filter(|event| event_filter.is_candidate(event))
        {
            receipts.process_event(&event, own_alice.into());
        }

        assert_eq!(receipts.num_unread, 1);
        assert_eq!(receipts.num_mentions, 0);
        assert_eq!(receipts.num_notifications, 0);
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
        let maybe: MaybeReceiptEventContent = empty().collect();

        assert!(maybe.is_none());
    }

    #[test]
    fn test_maybe_receipt_event_content_extend_from_empty_iterator() {
        let mut maybe = MaybeReceiptEventContent::none();
        assert!(maybe.is_none());

        maybe.extend(empty::<OwnedReadReceiptTuple>());
        assert!(maybe.is_none());
    }

    #[test]
    fn test_maybe_receipt_event_content_from_iterator() {
        let maybe: MaybeReceiptEventContent = vec![(
            event_id!("$ev"),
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
