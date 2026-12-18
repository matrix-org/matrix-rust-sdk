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

use std::collections::{BTreeMap, HashMap};

use matrix_sdk_base::{
    serde_helpers::{extract_redaction_target, extract_relation, extract_thread_root},
    sync::Timeline,
};
use ruma::{
    EventId, OwnedEventId, UserId,
    events::{AnySyncEphemeralRoomEvent, receipt::ReceiptThread, relation::RelationType},
    room_version_rules::RedactionRules,
    serde::Raw,
};

use super::{
    super::{Result, states::StateLockReadGuard},
    read_receipts::MaybeReceiptEventContent,
    room::RoomEventCacheState,
    thread::ThreadEventCacheState,
};

/// Result of the `aggregate_*` functions in this module.
pub struct Aggregation {
    pub timeline: Timeline,
    pub own_read_receipts: MaybeReceiptEventContent,
}

/// Aggregate the events and the read receipts per “thread” timeline, i.e. the
/// threads.
pub async fn aggregate_timeline_and_read_receipts_for_threads<'sync, 'state>(
    timeline: &'sync Timeline,
    own_read_receipts: BTreeMap<OwnedEventId, MaybeReceiptEventContent>,
    own_read_receipts_for_all: &MaybeReceiptEventContent,
    existing_threads: StateLockReadGuard<'state, HashMap<OwnedEventId, ThreadEventCacheState>>,
    maybe_room: Option<StateLockReadGuard<'state, RoomEventCacheState>>,
    redaction_rules: &'sync RedactionRules,
) -> Result<HashMap<OwnedEventId, Aggregation>> {
    let mut new_events_by_thread = HashMap::new();

    let default_entry = || Aggregation {
        timeline: Timeline {
            limited: timeline.limited,
            prev_batch: timeline.prev_batch.clone(),
            events: Vec::new(),
        },
        own_read_receipts: MaybeReceiptEventContent::none(),
    };

    async fn find_thread_id_for<'sync, 'state>(
        event_id: &'sync EventId,
        existing_threads: &'sync StateLockReadGuard<
            'state,
            HashMap<OwnedEventId, ThreadEventCacheState>,
        >,
        maybe_room: Option<&'sync StateLockReadGuard<'state, RoomEventCacheState>>,
    ) -> Result<Option<OwnedEventId>> {
        if match &maybe_room {
            Some(room) => room.find_event(event_id).await?.is_some(),
            None => false,
        } {
            // The redacted event exists (in the room, because it
            // contains _all_ the events) **but** the event has been
            // redacted (in the room). It's no more possible to extract
            // its thread root (because this information has been
            // removed).
            //
            // But we need to know if the event is part of a thread to
            // apply the redaction in the thread too. No other choice
            // than doing a full search…

            let mut associated_thread_root = None;

            for thread in existing_threads.values() {
                if thread.find_event(event_id).await?.is_some() {
                    associated_thread_root = Some(thread.thread_id.clone());
                    break;
                }
            }

            // We've found the thread owning the event being redacted!
            if let Some(thread_root) = associated_thread_root {
                return Ok(Some(thread_root));
            }

            // We haven't found the thread. We see a redaction for an
            // event we know about, but it doesn't seem to be part of a
            // thread.
            //
            // TODO/FIXME: actually, it can still be in a thread
            // that **IS NOT** loaded in-memory (it might not be in
            // `existing_threads`, but it can exist in the store).
        }

        Ok(None)
    }

    // Look for in-thread events, i.e. events that are part of threads.
    for (nth, event) in timeline.events.iter().enumerate() {
        match extract_relation(event.raw()) {
            // Ohh, this event relates to another event!
            Some((relation_type, related_event_id)) => match relation_type {
                // `related_event` represents a thread root.
                RelationType::Thread => {
                    new_events_by_thread
                        .entry(related_event_id)
                        .or_insert_with(default_entry)
                        .timeline
                        .events
                        .push(event.clone());
                }

                // `event` represents an annotation (e.g. reactions), a
                // replacement (an edit), a reference or something custom. Let's
                // see if the `related_event_id` is an in-thread event.
                RelationType::Annotation
                | RelationType::Replacement
                | RelationType::Reference
                | _ => {
                    // The related event may be the thread root itself. It may
                    // not be included in the sync results, so it must be
                    // matched against the known threads directly.
                    if existing_threads.contains_key(&related_event_id) {
                        new_events_by_thread
                            .entry(related_event_id)
                            .or_insert_with(default_entry)
                            .timeline
                            .events
                            .push(event.clone());
                    }
                    // Otherwise, look for the related event in `timeline`
                    // backwards.
                    else if let Some(thread_root) = match timeline.events[..nth]
                        .iter()
                        .rev()
                        .find(|event| event.event_id() == Some(&related_event_id))
                    {
                        // The related event has been found in the `timeline`!
                        // Extract its thread root.
                        Some(related_event) => extract_thread_root(related_event.raw()),

                        // Not in `timeline`, okay, look for the related event
                        // in the `room` as it knows about all the events, and
                        // then extract its thread root.
                        None => match &maybe_room {
                            Some(room) => room.find_event(&related_event_id).await?.and_then(
                                |(_location, related_event)| {
                                    extract_thread_root(related_event.raw())
                                },
                            ),
                            None => None,
                        },
                    } {
                        new_events_by_thread
                            .entry(thread_root)
                            .or_insert_with(default_entry)
                            .timeline
                            .events
                            .push(event.clone());
                    }
                }
            },

            // No explicit relation, okay, but it can still be related to a
            // thread!
            None => {
                // We previously found events that are part of a thread, but we
                // didn't see the thread root yet. And guess what? This might be
                // this event!
                if let Some(event_id) = event.event_id()
                    && existing_threads.contains_key(event_id)
                {
                    new_events_by_thread
                        .entry(event_id.to_owned())
                        .or_insert_with(default_entry)
                        .timeline
                        .events
                        .push(event.clone());
                }
                // Otherwise, this event might be a redaction that applies to a thread.
                else if let Some(redaction_target) =
                    extract_redaction_target(event.raw(), redaction_rules)
                    && let Some(thread_root) = find_thread_id_for(
                        &redaction_target,
                        &existing_threads,
                        maybe_room.as_ref(),
                    )
                    .await?
                {
                    new_events_by_thread
                        .entry(thread_root)
                        .or_insert_with(default_entry)
                        .timeline
                        .events
                        .push(event.clone());
                }
            }
        }
    }

    for (thread_root, own_read_receipts) in own_read_receipts {
        // Create an empty `Timeline` if it doesn't exist so that it triggers
        // the update for this thread in `Caches`. This is done by
        // `default_entry`.
        new_events_by_thread.entry(thread_root).or_insert_with(default_entry).own_read_receipts =
            own_read_receipts;
    }

    for (acknowledged_event_id, rest) in own_read_receipts_for_all.iter() {
        // We don't know the thread root. In that case, to know if the read
        // receipt targets a particular thread, we need to scan each thread
        // looking for the `acknowledged_event_id`.
        //
        // TODO: The `acknowledged_event_id` can be missing: in that case, the
        // thread will never receive the receipts (automatic back-pagination
        // could be required, but not here, it's not the correct place).
        let Some(thread_root) =
            find_thread_id_for(acknowledged_event_id, &existing_threads, maybe_room.as_ref())
                .await?
        else {
            continue;
        };

        // 1. Create an empty `Timeline` if it doesn't exist so that it triggers
        //    the update for this thread in `Caches`. This is done by
        //    `default_entry`.
        // 2. Accumulate the read receipt events.
        new_events_by_thread
            .entry(thread_root)
            .or_insert_with(default_entry)
            .own_read_receipts
            .extend(Some((acknowledged_event_id, rest)));
    }

    Ok(new_events_by_thread)
}

pub fn aggregate_timeline_for_pinned_events(
    timeline: &Timeline,
    pinned_event_ids: &[OwnedEventId],
    redaction_rules: &RedactionRules,
) -> Timeline {
    let mut new_timeline = Timeline {
        limited: timeline.limited,
        prev_batch: timeline.prev_batch.clone(),
        events: Vec::new(),
    };

    // No events are pinned? The `Timeline` must be empty.
    if pinned_event_ids.is_empty() {
        return new_timeline;
    }

    // Look for events that relate to pinned events. We already know the
    // pinned-events, we don't need to look for them. We are only interested by
    // related events.
    for event in &timeline.events {
        match extract_relation(event.raw()) {
            // Ohh, this event relates to another event!
            Some((relation_type, related_event_id)) => match relation_type {
                // `event` relates to a thread: not what we want.
                RelationType::Thread => {}

                // `event` represents an annotation (e.g. reactions), a
                // replacement (an edit), a reference or something custom. Let's
                // see if the `related_event_id` is a pinned-event.
                RelationType::Annotation
                | RelationType::Replacement
                | RelationType::Reference
                | _ => {
                    if pinned_event_ids.contains(&related_event_id) {
                        new_timeline.events.push(event.clone());
                    }
                }
            },

            // No explicit relation, but it can be a redaction of a
            // pinned-event!
            None => {
                if let Some(redaction_target) =
                    extract_redaction_target(event.raw(), redaction_rules)
                    && pinned_event_ids.contains(&redaction_target)
                {
                    new_timeline.events.push(event.clone());
                }
            }
        }
    }

    new_timeline
}

/// The ephemeral events of a sync response, as needed by the caches.
///
/// Read receipts are grouped by the room or the thread they belong to. Each
/// group exists twice:
///
/// - with the receipts of all users, to be broadcast to the subscribers,
/// - with the receipts of the own user only, to compute the unread counts.
///
/// See [`Self::from_sync`].
#[derive(Default)]
pub struct EphemeralEvents {
    /// Read receipts of all users for the room, i.e. the main timeline only.
    pub read_receipts_for_room: MaybeReceiptEventContent,

    /// Read receipts of the own user for the room.
    pub own_read_receipts_for_room: MaybeReceiptEventContent,

    /// Read receipts of all users for each thread, grouped by thread root.
    pub read_receipts_for_threads: BTreeMap<OwnedEventId, MaybeReceiptEventContent>,

    /// Read receipts of the own user for each thread, grouped by thread root.
    pub own_read_receipts_for_threads: BTreeMap<OwnedEventId, MaybeReceiptEventContent>,

    /// Read receipts of all users for the room and for all threads.
    pub read_receipts_for_all: MaybeReceiptEventContent,

    /// Read receipts of the own user for the room and for all threads.
    pub own_read_receipts_for_all: MaybeReceiptEventContent,
}

/// The room or thread a read receipt belongs to. This is a helper to be able to
/// categorize read receipts while using only references.
#[derive(Clone, Copy)]
enum ReadReceiptGroup<'a> {
    Room,
    Thread(&'a EventId),
    All,
}

impl<'a> ReadReceiptGroup<'a> {
    fn from(receipt_thread: &'a ReceiptThread) -> Option<Self> {
        match receipt_thread {
            ReceiptThread::Main => Some(Self::Room),
            ReceiptThread::Thread(thread_root) => Some(Self::Thread(thread_root)),
            ReceiptThread::Unthreaded => Some(Self::All),
            _ => None,
        }
    }
}

impl EphemeralEvents {
    /// Deserialize the ephemeral events of a sync response, and group their
    /// read receipts, in a single pass.
    ///
    /// Read receipts are moved out of the ephemeral events, not cloned. Only
    /// the receipts of the own user are cloned, since they live in two groups.
    pub fn from_sync(own_user_id: &UserId, ephemeral: Vec<Raw<AnySyncEphemeralRoomEvent>>) -> Self {
        let mut this = Self::default();

        for event in ephemeral {
            // Read receipts are the only ephemeral events the caches care
            // about.
            let Ok(AnySyncEphemeralRoomEvent::Receipt(receipt_event)) = event.deserialize() else {
                continue;
            };

            for (event_id, receipts) in receipt_event.content.0 {
                for (receipt_type, user_receipts) in receipts {
                    for (user_id, receipt) in user_receipts {
                        let Some(group) = ReadReceiptGroup::from(&receipt.thread) else {
                            continue;
                        };

                        // Keep own user' receipts apart, we need them twice: to
                        // compute the unread counts, and to be broadcast.
                        if user_id == own_user_id {
                            this.own_receipts_mut(group).extend(Some((
                                event_id.as_ref(),
                                (&receipt_type, (own_user_id, &receipt)),
                            )));
                        }

                        this.all_receipts_mut(group).extend(Some((
                            event_id.clone(),
                            (receipt_type.clone(), (user_id, receipt)),
                        )));
                    }
                }
            }
        }

        this
    }

    /// Get the receipts of all users for a group, creating it if needed.
    fn all_receipts_mut(&mut self, group: ReadReceiptGroup<'_>) -> &mut MaybeReceiptEventContent {
        match group {
            ReadReceiptGroup::Room => &mut self.read_receipts_for_room,
            ReadReceiptGroup::Thread(thread_root) => {
                self.read_receipts_for_threads.entry(thread_root.to_owned()).or_default()
            }
            ReadReceiptGroup::All => &mut self.read_receipts_for_all,
        }
    }

    /// Get the receipts of the own user for a group, creating it if needed.
    fn own_receipts_mut(&mut self, group: ReadReceiptGroup<'_>) -> &mut MaybeReceiptEventContent {
        match group {
            ReadReceiptGroup::Room => &mut self.own_read_receipts_for_room,
            ReadReceiptGroup::Thread(thread_root) => {
                self.own_read_receipts_for_threads.entry(thread_root.to_owned()).or_default()
            }
            ReadReceiptGroup::All => &mut self.own_read_receipts_for_all,
        }
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk_test::User;
    use ruma::{
        EventId, UserId, event_id,
        events::receipt::{ReceiptEventContent, ReceiptType},
        serde::Raw,
    };
    use serde_json::json;

    use super::EphemeralEvents;

    fn receipt_event(content: serde_json::Value) -> Raw<super::AnySyncEphemeralRoomEvent> {
        Raw::new(&json!({ "type": "m.receipt", "content": content })).unwrap().cast_unchecked()
    }

    #[test]
    fn test_ephemeral_events_group_read_receipts() {
        use ReceiptType::*;
        let own = User::Default;
        let alice = User::Alice;
        let bob = User::Bob;
        let thread_root = event_id!("$thread_root");

        let ev0 = event_id!("$ev0");
        let ev1 = event_id!("$ev1");

        let ephemeral = vec![
            // Not a read receipt: ignored.
            Raw::new(&json!({ "type": "m.typing", "content": { "user_ids": [] } }))
                .unwrap()
                .cast_unchecked(),
            receipt_event(json!({
                // Receipts in different groups (split path).
                ev0: {
                    "m.read": {
                        alice: { "ts": 1, "thread_id": thread_root },
                        own: { "ts": 2 },
                        bob: { "ts": 5 },
                    },
                    "m.read.private": {
                        own: { "ts": 3, "thread_id": thread_root },
                        alice: { "ts": 6, "thread_id": "main" },
                    },
                },
                // Receipts all in the same group (fast path).
                ev1: {
                    "m.read": {
                        bob: { "ts": 4, "thread_id": thread_root },
                        alice: { "ts": 7 },
                    },
                },
            })),
            // Another receipt for `$other`, to be merged.
            receipt_event(json!({
                ev1: {
                    "m.read": { own: { "ts": 8, "thread_id": "main" } },
                },
            })),
        ];

        let EphemeralEvents {
            read_receipts_for_room,
            own_read_receipts_for_room,
            mut read_receipts_for_threads,
            mut own_read_receipts_for_threads,
            read_receipts_for_all,
            own_read_receipts_for_all,
        } = EphemeralEvents::from_sync(own.into(), ephemeral);

        fn assert(
            receipt: &ReceiptEventContent,
            ev: &EventId,
            ty: ReceiptType,
            expect: &[&UserId],
        ) {
            assert_eq!(receipt[ev][&ty].keys().collect::<Vec<_>>(), expect);
        }

        {
            let for_room = read_receipts_for_room.into_inner().unwrap();
            assert_eq!(for_room.len(), 2);

            assert(&for_room, ev0, ReadPrivate, &[alice.into()]);
            assert(&for_room, ev1, Read, &[own.into()]);
        }

        {
            let own_for_room = own_read_receipts_for_room.into_inner().unwrap();
            assert_eq!(own_for_room.len(), 1);

            assert(&own_for_room, ev1, Read, &[own.into()]);
        }

        {
            assert_eq!(read_receipts_for_threads.len(), 1);
            let for_threads =
                read_receipts_for_threads.remove(thread_root).unwrap().into_inner().unwrap();

            assert(&for_threads, ev0, Read, &[alice.into()]);
            assert(&for_threads, ev0, ReadPrivate, &[own.into()]);
            assert(&for_threads, ev1, Read, &[bob.into()]);
        }

        {
            assert_eq!(own_read_receipts_for_threads.len(), 1);
            let own_for_thread =
                own_read_receipts_for_threads.remove(thread_root).unwrap().into_inner().unwrap();

            assert(&own_for_thread, ev0, ReadPrivate, &[own.into()]);
        }

        {
            let for_all = read_receipts_for_all.into_inner().unwrap();
            assert_eq!(for_all.len(), 2);

            assert(&for_all, ev0, Read, &[bob.into(), own.into()]);
            assert(&for_all, ev1, Read, &[alice.into()]);
        }

        {
            let own_for_all = own_read_receipts_for_all.into_inner().unwrap();
            assert_eq!(own_for_all.len(), 1);

            assert(&own_for_all, ev0, Read, &[own.into()]);
        }
    }

    #[test]
    fn test_ephemeral_events_without_own_read_receipts() {
        let own = User::Default;
        let ephemeral = vec![receipt_event(json!({
            "$ev": { "m.read": { User::Alice: { "ts": 1 } } },
        }))];

        let events = EphemeralEvents::from_sync(own.into(), ephemeral);

        assert!(events.read_receipts_for_room.is_none());
        assert!(events.own_read_receipts_for_room.is_none());
        assert!(events.read_receipts_for_threads.is_empty());
        assert!(events.own_read_receipts_for_threads.is_empty());
        assert!(events.read_receipts_for_all.is_some());
        assert!(events.own_read_receipts_for_all.is_none());
    }
}
