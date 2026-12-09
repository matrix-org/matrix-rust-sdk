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

//! Sweeps every joined room, back-paginating message history to populate the
//! search index (and the event cache) with a few months of history.
//!
//! Requests go on the shared [`BackPaginationQueue`] at the lowest priority, so
//! reactive work (latest event, read receipts) always takes precedence.

use std::{collections::HashSet, ops::ControlFlow, time::Duration};

use matrix_sdk_base::sleep::sleep;
use ruma::{MilliSecondsSinceUnixEpoch, OwnedRoomId, time::Instant};
use tracing::{debug, info, trace, warn};

use super::{
    EventCache,
    back_pagination_queue::{
        BATCH_SIZE, BackPaginationLimit, BackPaginationQueue, BackPaginationRequest,
        BackPaginationStopReason, Priority,
    },
    caches::pagination::BackPaginationOutcome,
};
use crate::Client;

/// A week.
const WEEK: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How far back a search backfill goes: ~3 months, one week at a time.
const MAX_BACKFILL_WEEKS: u32 = 13;

/// How many rooms are enqueued and drained together before the next batch is
/// taken, within a week of the search backfill sweep.
const ROOM_BATCH: usize = 100;

/// Number of network paginations allowed per room, per week, in a search
/// backfill.
///
/// Bounds how long a single very active room can occupy a concurrency slot: a
/// room that doesn't reach the week's floor within this many batches is retried
/// on the next sweep, rather than blocking higher-priority work indefinitely
/// (there's no preemption, so requests must be self-limiting).
const SEARCH_MAX_BATCHES_PER_ROOM: usize = 10;

/// How aggressively a search backfill runs.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SearchBackfillStrategy {
    /// The app is in the foreground: pause between paginations so this doesn't
    /// compete with interactive traffic.
    Foreground,
    /// A time-boxed background task (e.g. iOS `BGAppRefreshTask`) where there's
    /// no interactive traffic to protect.
    Background,
}

impl SearchBackfillStrategy {
    /// How long to wait between introducing successive rooms into a search
    /// sweep (not between a single room's own pagination batches).
    fn enqueue_delay(self) -> Option<Duration> {
        match self {
            Self::Foreground => Some(Duration::from_secs(1)),
            Self::Background => None,
        }
    }
}

impl EventCache {
    /// Sweep every room, back-paginating message history down to a 3 months
    /// floor (`MAX_BACKFILL_WEEKS`) to populate the search index (and the event
    /// cache).
    ///
    /// Coverage is front-loaded by recency: the last week is filled for all
    /// rooms first, then the previous week, and so on, in batches of rooms.
    ///
    /// `strategy` paces how fast new rooms are introduced into the sweep:
    /// [`SearchBackfillStrategy::Foreground`] spaces them out so this doesn't
    /// compete with interactive traffic. [`SearchBackfillStrategy::Background`]
    /// introduces them as fast as the concurrency cap allows.
    ///
    /// Before that, the events already saved in the event cache store are
    /// indexed, once.
    ///
    /// No-ops if automatic back-pagination is disabled.
    pub async fn run_search_backfill(&self, strategy: SearchBackfillStrategy) {
        let Some(queue) = self.back_pagination_queue() else {
            return;
        };
        let Ok(client) = self.inner.client() else {
            return;
        };

        #[cfg(feature = "experimental-search")]
        self.reindex_stored_events(&client).await;

        let enqueue_delay = strategy.enqueue_delay();
        let started = Instant::now();

        let mut rooms = rooms_by_relevancy(&client);
        let total_rooms = rooms.len();
        let target_age = MAX_BACKFILL_WEEKS * WEEK;
        info!(
            ?strategy,
            total_rooms,
            weeks = MAX_BACKFILL_WEEKS,
            ?target_age,
            "search backfill started"
        );

        // Rooms that reached the start of their timeline.
        let mut drained: HashSet<OwnedRoomId> = HashSet::new();

        for week in 1..=MAX_BACKFILL_WEEKS {
            let max_age = week * WEEK;

            rooms.retain(|room_id| !drained.contains(room_id));
            debug!(
                week,
                of = MAX_BACKFILL_WEEKS,
                ?max_age,
                number_of_rooms_to_process = rooms.len(),
                "search backfill week"
            );

            for chunk in rooms.chunks(ROOM_BATCH) {
                // Enqueue the batch then wait for it to drain before moving to
                // the next batch / deeper week. The queue bounds actual
                // concurrency.
                let mut handles = Vec::new();
                for room_id in chunk {
                    if !handles.is_empty()
                        && let Some(delay) = enqueue_delay
                    {
                        sleep(delay).await;
                    }
                    debug!(%room_id, "started search backfill");
                    match enqueue(&queue, room_id.clone(), max_age) {
                        Ok(handle) => handles.push((room_id.clone(), handle)),
                        Err(err) => {
                            warn!(%room_id, "couldn't enqueue a search backfill request: {err}")
                        }
                    }
                }

                for (room_id, handle) in handles {
                    let reason = handle.join().await.reason;
                    trace!(
                        %room_id,
                        week,
                        of = MAX_BACKFILL_WEEKS,
                        ?reason,
                        "finished search backpagination request"
                    );
                    // Skipped rooms won't change on the next week, so don't
                    // retry them.
                    if matches!(
                        reason,
                        BackPaginationStopReason::ReachedTimelineStart
                            | BackPaginationStopReason::Skipped
                    ) {
                        drained.insert(room_id);
                    }
                }
            }
        }

        info!(
            total_rooms,
            rooms_drained = drained.len(),
            reached_age = ?target_age,
            elapsed = ?started.elapsed(),
            "search backfill finished"
        );
    }
}

impl EventCache {
    /// Index the events saved in the event cache store, once: the search index
    /// may have missed some, or have been recreated.
    #[cfg(feature = "experimental-search")]
    async fn reindex_stored_events(&self, client: &Client) {
        use crate::search_index::REINDEX_MARKER;

        let dir = client.search_index().directory();
        if dir.is_some_and(|dir| dir.join(REINDEX_MARKER).exists()) {
            return;
        }

        let started = Instant::now();
        let rooms = client.joined_rooms();
        info!(total_rooms = rooms.len(), "reindexing stored events");

        for room in rooms {
            let room_id = room.room_id();

            let loaded = async {
                let caches = self.inner.all_caches_for_room(room_id).await?;
                Ok::<_, super::EventCacheError>((
                    caches.room().clone(),
                    caches.stored_events().await?,
                ))
            };
            let Ok((room_cache, events)) = loaded.await.inspect_err(|err| {
                warn!(%room_id, "couldn't load the room's stored events: {err}");
            }) else {
                continue;
            };

            let redaction_rules = room.clone_info().room_version_rules_or_default().redaction;
            if let Err(err) = client
                .search_index()
                .bulk_handle_timeline_event(
                    events.into_iter(),
                    &room_cache,
                    room_id,
                    &redaction_rules,
                )
                .await
            {
                warn!(%room_id, "couldn't index the room's stored events: {err}");
            }
        }

        // Only now, so an interrupted reindex starts over next time.
        if let Some(dir) = dir
            && let Err(err) = std::fs::create_dir_all(dir)
                .and_then(|()| std::fs::write(dir.join(REINDEX_MARKER), b""))
        {
            warn!("couldn't write the reindex marker: {err}");
        }

        info!(elapsed = ?started.elapsed(), "reindexed stored events");
    }
}

/// Joined room ids, most-recently-active first.
fn rooms_by_relevancy(client: &Client) -> Vec<OwnedRoomId> {
    let mut rooms = client.joined_rooms();
    rooms.sort_by_key(|room| std::cmp::Reverse(room.recency_stamp()));
    rooms.into_iter().map(|room| room.room_id().to_owned()).collect()
}

/// Enqueue one room's search back-pagination: lowest priority, stopping once a
/// batch is `max_age` old, capped so a very active room is retried on the next
/// sweep rather than left to run indefinitely.
fn enqueue(
    queue: &BackPaginationQueue,
    room_id: OwnedRoomId,
    max_age: Duration,
) -> Result<
    super::back_pagination_queue::BackPaginationHandle,
    super::back_pagination_queue::BackPaginationQueueError,
> {
    queue.enqueue(BackPaginationRequest {
        room_id,
        priority: Priority::Low,
        stop: Box::new(stop_when_older_than(max_age)),
        batch_size: BATCH_SIZE,
        // Every run reloads the room's stored history: counting that would
        // keep a room with enough of it from ever reaching the network.
        limit: Some(BackPaginationLimit::NetworkOnly(SEARCH_MAX_BATCHES_PER_ROOM)),
    })
}

/// A stop predicate that fires once a batch's oldest event is at least
/// `max_age` old.
fn stop_when_older_than(
    max_age: Duration,
) -> impl FnMut(&BackPaginationOutcome) -> ControlFlow<()> + Send + 'static {
    move |outcome| {
        let old_enough =
            oldest_event_timestamp(outcome).and_then(age_of).is_some_and(|age| age >= max_age);

        if old_enough { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    }
}

/// The oldest event timestamp in a batch, if any.
///
/// The batch is in reverse topological order, so the oldest event comes last.
fn oldest_event_timestamp(outcome: &BackPaginationOutcome) -> Option<MilliSecondsSinceUnixEpoch> {
    outcome.events.iter().rev().find_map(|event| event.timestamp())
}

/// How long ago an event's timestamp was. `None` when it's in the future or out
/// of range, i.e. clock skew between the sending server and this device; such
/// an event never satisfies an age-based stop condition.
fn age_of(ts: MilliSecondsSinceUnixEpoch) -> Option<Duration> {
    ts.to_system_time()?.elapsed().ok()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::time::Duration;

    use assert_matches::assert_matches;
    use eyeball_im::VectorDiff;
    use matrix_sdk_test::{
        JoinedRoomBuilder, TestRoom, User, async_test, event_factory::EventFactory,
    };
    use ruma::{MilliSecondsSinceUnixEpoch, event_id, time::SystemTime};
    use tokio::task::yield_now;

    use super::{SearchBackfillStrategy, WEEK, stop_when_older_than};
    use crate::{
        assert_let_timeout,
        event_cache::{BackPaginationOutcome, EventsOrigin, RoomEventCacheUpdate},
        test_utils::mocks::{MatrixMockServer, RoomMessagesResponseTemplate},
    };

    /// A timestamp `age` in the past.
    fn ts_ago(age: Duration) -> MilliSecondsSinceUnixEpoch {
        MilliSecondsSinceUnixEpoch::from_system_time(SystemTime::now() - age).unwrap()
    }

    /// The age predicate breaks once the oldest event in a batch is at least
    /// that old.
    #[test]
    fn test_stop_when_older_than() {
        let f = EventFactory::new().default_room().sender(User::Bob);
        let outcome = BackPaginationOutcome {
            reached_start: false,
            events: vec![
                f.text_msg("recent").server_ts(ts_ago(Duration::from_secs(60))).into_event(),
                f.text_msg("older").server_ts(ts_ago(WEEK)).into_event(),
            ],
            from_network: false,
        };

        // Oldest event is a week old, under the two-week bound → keep going.
        assert!(stop_when_older_than(2 * WEEK)(&outcome).is_continue());
        // At/over the bound → stop.
        assert!(stop_when_older_than(WEEK)(&outcome).is_break());
        assert!(stop_when_older_than(Duration::from_secs(3600))(&outcome).is_break());
    }

    /// A search backfill sweeps the rooms, back-paginating each until it
    /// reaches the start of the timeline.
    #[async_test]
    async fn test_search_backfill_drains_room() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;

        let event_cache = client.event_cache().unwrap();

        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Bob);

        server.sync_joined_room(&client, room_id).await;

        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();
        let (room_events, mut room_cache_updates) = room_event_cache.subscribe().await.unwrap();
        assert!(room_events.is_empty());

        server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id)
                    .set_timeline_limited()
                    .set_timeline_prev_batch("prev_batch"),
            )
            .await;

        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(update)) = room_cache_updates.recv()
        );
        assert_matches!(update.diffs[0], VectorDiff::Clear);

        // `/messages` returns two events and no end token → start of timeline
        // reached.
        server
            .mock_room_messages()
            .match_from("prev_batch")
            .ok(RoomMessagesResponseTemplate::default().events(vec![
                f.text_msg("comté").event_id(event_id!("$2")),
                f.text_msg("beaufort").event_id(event_id!("$1")),
            ]))
            .mock_once()
            .mount()
            .await;

        // The single room drains on the first week and is skipped afterwards,
        // so only one `/messages` call happens (guaranteed by `mock_once`).
        event_cache.run_search_backfill(SearchBackfillStrategy::Foreground).await;

        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(update)) = room_cache_updates.recv()
        );
        assert_matches!(update.origin, EventsOrigin::Pagination);

        let mut room_events = room_events.into();
        for diff in update.diffs {
            diff.apply(&mut room_events);
        }
        assert_eq!(room_events.len(), 2);
        assert_eq!(room_events[0].event_id().unwrap(), event_id!("$1"));
        assert_eq!(room_events[1].event_id().unwrap(), event_id!("$2"));
    }

    /// A search backfill first indexes the events saved in the store, once.
    #[cfg(feature = "experimental-search")]
    #[async_test]
    async fn test_search_backfill_reindexes_stored_events_once() {
        use futures_util::TryStreamExt as _;
        use matrix_sdk_base::cross_process_lock::MappedCrossProcessLockState;

        use crate::search_index::SearchIndexStoreKind;

        let index_dir = tempfile::tempdir().unwrap();
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| {
                builder.with_enable_automatic_back_pagination(true).search_index_store(
                    SearchIndexStoreKind::UnencryptedDirectory(index_dir.path().to_path_buf()),
                )
            })
            .build()
            .await;

        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Bob);
        server.sync_joined_room(&client, room_id).await;

        // Save events straight into the store: the indexer never sees them.
        let save = async |body: &str, event_id| {
            let store = match client.event_cache_store().lock().await.unwrap() {
                MappedCrossProcessLockState::Clean(store)
                | MappedCrossProcessLockState::Dirty(store) => store,
            };
            store
                .save_event(room_id.into(), f.text_msg(body).event_id(event_id).into())
                .await
                .unwrap();
        };
        let search = async |query: &str| -> usize {
            let results: Vec<_> =
                client.search_messages(query.to_owned()).build().try_concat().await.unwrap();
            results.len()
        };

        save("comté", event_id!("$1")).await;
        assert_eq!(search("comté").await, 0);

        client.event_cache().unwrap().run_search_backfill(SearchBackfillStrategy::Background).await;
        assert_eq!(search("comté").await, 1);

        // The reindex ran already: it doesn't run again.
        save("beaufort", event_id!("$2")).await;
        client.event_cache().unwrap().run_search_backfill(SearchBackfillStrategy::Background).await;
        assert_eq!(search("beaufort").await, 0);
    }

    /// A search backfill doesn't leave the history it loaded in memory: a room
    /// nobody is subscribed to is shrunk back to its last chunk, so the next
    /// subscriber (e.g. a timeline) doesn't receive the whole history at once.
    #[async_test]
    async fn test_search_backfill_shrinks_rooms_without_subscribers() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;

        let event_cache = client.event_cache().unwrap();

        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Bob);

        // Receive a single event as the first chunk
        server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id)
                    .add_timeline_event(f.text_msg("emmental").event_id(event_id!("$3")))
                    .set_timeline_limited()
                    .set_timeline_prev_batch("prev_batch"),
            )
            .await;

        // Back paginate and load a couple more events in a different chunk
        server
            .mock_room_messages()
            .match_from("prev_batch")
            .ok(RoomMessagesResponseTemplate::default().events(vec![
                f.text_msg("comté").event_id(event_id!("$2")),
                f.text_msg("beaufort").event_id(event_id!("$1")),
            ]))
            .mock_once()
            .mount()
            .await;

        event_cache.run_search_backfill(SearchBackfillStrategy::Background).await;

        // Give some time for the auto-shrinking to run after the back
        // pagination
        yield_now().await;

        // Check the cache only contains a single chunk, so it was properly
        // shrunk
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();
        let (room_events, _room_cache_updates) = room_event_cache.subscribe().await.unwrap();
        assert_eq!(room_events.len(), 1, "the backfilled history stayed in memory");
        assert_eq!(room_events[0].event_id().unwrap(), event_id!("$3"));
    }

    /// A search backfill running while a room is open, and while the user
    /// back-paginates it, doesn't shrink that room's timeline.
    #[async_test]
    async fn test_search_backfill_doesnt_shrink_rooms_with_subscribers() {
        let server = MatrixMockServer::new().await;
        let client = server
            .client_builder()
            .on_builder(|builder| builder.with_enable_automatic_back_pagination(true))
            .build()
            .await;

        let event_cache = client.event_cache().unwrap();

        let room_id = TestRoom::Default;
        let f = EventFactory::new().room(room_id).sender(User::Bob);

        // Back paginating loads a couple more events in a different chunk.
        // Mounted before the sync, as the sync already starts a read-receipt
        // back-pagination.
        server
            .mock_room_messages()
            .match_from("prev_batch")
            .ok(RoomMessagesResponseTemplate::default().events(vec![
                f.text_msg("comté").event_id(event_id!("$2")),
                f.text_msg("beaufort").event_id(event_id!("$1")),
            ]))
            .mock_once()
            .mount()
            .await;

        // Receive a single event as the first chunk
        server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id)
                    .add_timeline_event(f.text_msg("emmental").event_id(event_id!("$3")))
                    .set_timeline_limited()
                    .set_timeline_prev_batch("prev_batch"),
            )
            .await;

        // The user opens the room
        let (room_event_cache, _drop_handles) = event_cache.room(room_id.into()).await.unwrap();
        let (room_events, _room_cache_updates) = room_event_cache.subscribe().await.unwrap();
        assert_eq!(room_events.len(), 1);

        // The user back-paginates while the search backfill runs
        let pagination = room_event_cache.pagination();
        let (outcome, ()) = futures_util::future::join(
            pagination.run_backwards_once(20),
            event_cache.run_search_backfill(SearchBackfillStrategy::Background),
        )
        .await;
        outcome.unwrap();

        // Give some time for a (wrong) auto-shrinking to run
        yield_now().await;

        // The open room kept everything it loaded
        let room_events = room_event_cache.events().await.unwrap();
        assert_eq!(room_events.len(), 3, "the open room was shrunk");
    }
}
