use std::{ops::Not, sync::Arc, time::Duration};

use assert_matches::assert_matches;
use eyeball_im::VectorDiff;
use futures_util::FutureExt;
use imbl::Vector;
use matrix_sdk::{
    assert_let_timeout, assert_next_matches_with_timeout,
    deserialized_responses::TimelineEvent,
    event_cache::{
        BackPaginationOutcome, PaginationStatus, RoomEventCacheUpdate, TimelineVectorDiffs,
    },
    linked_chunk::{
        ChunkContent, ChunkIdentifier, LinkedChunkId, Position, Update,
        lazy_loader::from_all_chunks,
    },
    store::StoreConfig,
    test_utils::{
        assert_event_matches_msg,
        mocks::{MatrixMockServer, RoomMessagesResponseTemplate},
    },
};
use matrix_sdk_base::event_cache::{
    Gap,
    store::{EventCacheStore, MemoryStore},
};
use matrix_sdk_common::cross_process_lock::CrossProcessLockConfig;
use matrix_sdk_test::{JoinedRoomBuilder, User, async_test, event_factory::EventFactory};
use ruma::{
    EventId, OwnedEventId, event_id,
    events::{
        AnySyncMessageLikeEvent, AnySyncTimelineEvent, AnyTimelineEvent, TimelineEventType,
        room::message::{RoomMessageEventContent, RoomMessageEventContentWithoutRelation},
    },
    room_id,
    room_version_rules::RedactionRules,
    serde::Raw,
    user_id,
};
use strass::assert_let;
use tokio::{spawn, sync::broadcast, task::yield_now, time::sleep};

mod read_receipts;
mod threads;

macro_rules! assert_event_id {
    ($timeline_event:expr, $event_id:literal) => {
        assert_eq!($timeline_event.event_id().unwrap().as_str(), $event_id);
    };
}

#[async_test]
async fn test_event_cache_receives_events() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    // If I sync and get informed I've joined The Room, but with no events,
    let room_id = room_id!("!omelette:fromage.fr");

    server.sync_joined_room(&client, room_id).await;

    // If I create a room event subscriber,
    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (events, mut subscriber) = room_event_cache.subscribe().await.unwrap();

    // Then at first it's empty, and the subscriber doesn't yield anything.
    assert!(events.is_empty());
    assert!(subscriber.is_empty());

    let f = EventFactory::new().sender(user_id!("@dexter:lab.org"));

    // And after a sync, yielding updates to two rooms,
    server
        .mock_sync()
        .ok_and_run(&client, |sync_builder| {
            sync_builder.add_joined_room(
                JoinedRoomBuilder::new(room_id).add_timeline_event(f.text_msg("bonjour monde")),
            );
            sync_builder.add_joined_room(
                JoinedRoomBuilder::new(room_id!("!parallel:universe.uk"))
                    .add_timeline_event(f.text_msg("hi i'm learning French")),
            );
        })
        .await;

    // It does receive one update,
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );
    assert_eq!(diffs.len(), 1);
    assert_let!(VectorDiff::Append { values: events } = &diffs[0]);

    // Which contains the event that was sent beforehand.
    assert_eq!(events.len(), 1);
    assert_event_matches_msg(&events[0], "bonjour monde");

    // That's all, folks!
    assert!(subscriber.is_empty());
}

#[async_test]
async fn test_ignored_unignored() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");
    let other_room_id = room_id!("!galette:saucisse.bzh");

    let dexter = user_id!("@dexter:lab.org");
    let ivan = user_id!("@ivan:lab.ch");
    let f = EventFactory::new();

    // Given two known rooms with initial items,
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![
                f.text_msg("hey there").sender(dexter).into_raw_sync(),
                f.text_msg("hoy!").sender(ivan).into_raw_sync(),
            ]),
        )
        .await;

    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(other_room_id)
                .add_timeline_bulk(vec![f.text_msg("demat!").sender(ivan).into_raw_sync()]),
        )
        .await;

    // And subscribe to the room,
    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    // Then at first it contains the two initial events.
    assert_eq!(events.len(), 2);
    assert_event_matches_msg(&events[0], "hey there");
    assert_event_matches_msg(&events[1], "hoy!");

    // `dexter` is ignored.
    server
        .mock_sync()
        .ok_and_run(&client, |sync_builder| {
            sync_builder.add_global_account_data(f.ignored_user_list([dexter.to_owned()]));
        })
        .await;

    // Receiving new events still works.
    server
        .mock_sync()
        .ok_and_run(&client, |sync_builder| {
            sync_builder.add_joined_room(
                JoinedRoomBuilder::new(room_id)
                    .add_timeline_event(f.text_msg("i don't like this dexter").sender(ivan)),
            );
        })
        .await;

    // We do receive a clear.
    {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                room_stream.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_let!(VectorDiff::Clear = &diffs[0]);
    }

    // We do receive the new event.
    {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                room_stream.recv()
        );
        assert_eq!(diffs.len(), 1);

        assert_let!(VectorDiff::Append { values: events } = &diffs[0]);
        assert_eq!(events.len(), 1);
        assert_event_matches_msg(&events[0], "i don't like this dexter");
    }

    // The other room has been cleared too.
    {
        let (room_event_cache, _drop_handles) =
            client.event_cache().unwrap().room(other_room_id).await.unwrap();
        let events = room_event_cache.events().await.unwrap();
        assert!(events.is_empty());
    }

    // That's all, folks!
    assert!(room_stream.is_empty());
}

/// Small helper for backpagination tests, to wait for things to stabilize.
async fn wait_for_initial_events(
    events: Vec<TimelineEvent>,
    room_stream: &mut broadcast::Receiver<RoomEventCacheUpdate>,
) {
    if events.is_empty() {
        // Wait for a first update.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
                room_stream.recv()
        );

        // Read as much updates immediately available as possible.
        while let Some(Ok(_)) = room_stream.recv().now_or_never() {}
    } else {
        assert_eq!(events.len(), 1);
    }
}

#[async_test]
async fn test_backpaginate_once() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");
    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // If I sync and get informed I've joined The Room, and get a previous batch
    // token,
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                // Note to self: a timeline must have at least single event to
                // be properly serialized.
                .add_timeline_event(f.text_msg("heyo").event_id(event_id!("$1")))
                .set_timeline_prev_batch("prev_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    // This is racy: either the initial message has been processed by the event
    // cache (and no room updates will happen in this case), or it hasn't, and
    // the stream will return the next message soon.
    wait_for_initial_events(events, &mut room_stream).await;

    let outcome = {
        // Note: events must be presented in reversed order, since this is
        // back-pagination.
        server
            .mock_room_messages()
            .match_from("prev_batch")
            .ok(RoomMessagesResponseTemplate::default().events(vec![
                f.text_msg("world").event_id(event_id!("$2")),
                f.text_msg("hello").event_id(event_id!("$3")),
            ]))
            .mock_once()
            .mount()
            .await;

        // Then if I backpaginate,
        room_event_cache.pagination().run_backwards_once(20).await.unwrap()
    };

    // I'll get all the previous events, in "reverse" order (same as the
    // response).
    let BackPaginationOutcome { events, reached_start } = outcome;

    // The event cache figures this is the last chunk of events in the room,
    // because there's no prior gap this time.
    assert!(reached_start);

    assert_eq!(events.len(), 2);
    assert_event_matches_msg(&events[0], "world");
    assert_event_matches_msg(&events[1], "hello");

    // And we get update as diffs.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );

    assert_eq!(diffs.len(), 2);
    assert_matches!(&diffs[0], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 0);
        assert_event_matches_msg(event, "hello");
    });
    assert_matches!(&diffs[1], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 1);
        assert_event_matches_msg(event, "world");
    });

    assert!(room_stream.is_empty());

    // Another back-pagination doesn't return any new information.
    let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
    assert!(outcome.events.is_empty());
    assert!(outcome.reached_start);
}

#[async_test]
async fn test_backpaginate_many_times_with_many_iterations() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    // If I sync and get informed I've joined The Room, and get a previous batch
    // token,
    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                // Note to self: a timeline must have at least single event to
                // be properly serialized.
                .add_timeline_event(f.text_msg("heyo"))
                .set_timeline_prev_batch("prev_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    // This is racy: either the initial message has been processed by the event
    // cache (and no room updates will happen in this case), or it hasn't, and
    // the stream will return the next message soon.
    wait_for_initial_events(events, &mut room_stream).await;

    let mut num_iterations = 0;
    let mut global_events = Vec::new();

    // The first back-pagination will return these two.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default().end_token("prev_batch2").events(vec![
            f.text_msg("world").event_id(event_id!("$2")),
            f.text_msg("hello").event_id(event_id!("$3")),
        ]))
        .mock_once()
        .mount()
        .await;

    // The second round of back-pagination will return this one.
    server
        .mock_room_messages()
        .match_from("prev_batch2")
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("oh well").event_id(event_id!("$4"))]))
        .mock_once()
        .mount()
        .await;

    // Then if I backpaginate in a loop,
    let pagination = room_event_cache.pagination();
    loop {
        let outcome = pagination.run_backwards_once(20).await.unwrap();
        global_events.extend(outcome.events);
        num_iterations += 1;
        if outcome.reached_start {
            break;
        }
    }

    // I'll get all the previous events, in two iterations, one for each
    // back-pagination.
    assert_eq!(num_iterations, 2);

    assert_event_matches_msg(&global_events[0], "world");
    assert_event_matches_msg(&global_events[1], "hello");
    assert_event_matches_msg(&global_events[2], "oh well");
    assert_eq!(global_events.len(), 3);

    // First iteration.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );

    assert_eq!(diffs.len(), 2);
    assert_matches!(&diffs[0], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 0);
        assert_event_matches_msg(event, "hello");
    });
    assert_matches!(&diffs[1], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 1);
        assert_event_matches_msg(event, "world");
    });

    // Second iteration.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );

    assert_eq!(diffs.len(), 1);
    assert_matches!(&diffs[0], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 0);
        assert_event_matches_msg(event, "oh well");
    });

    assert!(room_stream.is_empty());

    // And next time I'll open the room, I'll get the events in the right order.
    let (events, room_stream) = room_event_cache.subscribe().await.unwrap();

    assert_event_matches_msg(&events[0], "oh well");
    assert_event_matches_msg(&events[1], "hello");
    assert_event_matches_msg(&events[2], "world");
    assert_event_matches_msg(&events[3], "heyo");
    assert_eq!(events.len(), 4);

    assert!(room_stream.is_empty());
}

#[async_test]
async fn test_backpaginate_many_times_with_one_iteration() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    // If I sync and get informed I've joined The Room, and get a previous batch
    // token,
    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                // Note to self: a timeline must have at least single event to
                // be properly serialized.
                .add_timeline_event(f.text_msg("heyo"))
                .set_timeline_prev_batch("prev_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    // This is racy: either the initial message has been processed by the event
    // cache (and no room updates will happen in this case), or it hasn't, and
    // the stream will return the next message soon.
    wait_for_initial_events(events, &mut room_stream).await;

    let mut num_iterations = 0;
    let mut global_events = Vec::new();

    // The first back-pagination will return these two.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default().end_token("prev_batch2").events(vec![
            f.text_msg("world").event_id(event_id!("$2")),
            f.text_msg("hello").event_id(event_id!("$3")),
        ]))
        .mock_once()
        .mount()
        .await;

    // The second round of back-pagination will return this one.
    server
        .mock_room_messages()
        .match_from("prev_batch2")
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("oh well").event_id(event_id!("$4"))]))
        .mock_once()
        .mount()
        .await;

    // Then if I backpaginate in a loop,
    let pagination = room_event_cache.pagination();
    loop {
        let outcome = pagination.run_backwards_until(20).await.unwrap();
        global_events.extend(outcome.events);
        num_iterations += 1;
        if outcome.reached_start {
            break;
        }
    }

    // I'll get all the previous events,
    assert_eq!(num_iterations, 1); // in one iteration

    assert_event_matches_msg(&global_events[0], "world");
    assert_event_matches_msg(&global_events[1], "hello");
    assert_event_matches_msg(&global_events[2], "oh well");
    assert_eq!(global_events.len(), 3);

    // First pagination.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );

    assert_eq!(diffs.len(), 2);
    assert_matches!(&diffs[0], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 0);
        assert_event_matches_msg(event, "hello");
    });
    assert_matches!(&diffs[1], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 1);
        assert_event_matches_msg(event, "world");
    });

    // Second pagination.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );

    assert_eq!(diffs.len(), 1);
    assert_matches!(&diffs[0], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 0);
        assert_event_matches_msg(event, "oh well");
    });

    // And next time I'll open the room, I'll get the events in the right order.
    let (events, room_stream) = room_event_cache.subscribe().await.unwrap();

    assert_event_matches_msg(&events[0], "oh well");
    assert_event_matches_msg(&events[1], "hello");
    assert_event_matches_msg(&events[2], "world");
    assert_event_matches_msg(&events[3], "heyo");
    assert_eq!(events.len(), 4);

    assert!(room_stream.is_empty());
}

#[async_test]
async fn test_reset_while_backpaginating() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    // If I sync and get informed I've joined The Room, and get a previous batch
    // token,
    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                // Note to self: a timeline must have at least single event to
                // be properly serialized.
                .add_timeline_event(f.text_msg("heyo").into_raw_sync())
                .set_timeline_prev_batch("first_backpagination".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    wait_for_initial_events(events, &mut room_stream).await;

    // We're going to cause a small race:
    //
    // - a pagination request to sync will be sent,
    // - a backpagination will be sent concurrently.
    //
    // So events have to happen in this order:
    //
    // - the backpagination request is sent, with a prev-batch A
    // - the sync endpoint returns _after_ the backpagination started, before
    //   the
    // backpagination ends
    // - the backpagination ends, with a prev-batch token that's now stale.
    //
    // The backpagination should result in an unknown-token-error.

    // Mock the first back-pagination request, with a delay.
    server
        .mock_room_messages()
        .match_from("first_backpagination")
        .with_delay(Duration::from_millis(500))
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("lalala").into_raw_timeline()]))
        .mock_once()
        .mount()
        .await;

    // Mock the second back-pagination request, that will be hit after the reset
    // caused by the sync.
    server
        .mock_room_messages()
        .match_from("second_backpagination")
        .ok(RoomMessagesResponseTemplate::default()
            .end_token("third_backpagination")
            .events(vec![f.text_msg("finally!").into_raw_timeline()]))
        .mock_once()
        .mount()
        .await;

    // Run the pagination!
    let backpagination = spawn({
        let pagination = room_event_cache.pagination();
        async move { pagination.run_backwards_once(20).await }
    });

    // Receive the sync response (which clears the timeline).
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                // Note to self: a timeline must have at least single event to
                // be properly serialized.
                .add_timeline_event(f.text_msg("heyo").into_raw_sync())
                .set_timeline_prev_batch("second_backpagination".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let outcome = backpagination.await.expect("join failed").unwrap();

    // Backpagination will automatically restart, so eventually we get the
    // events.
    let BackPaginationOutcome { events, .. } = outcome;
    assert!(!events.is_empty());

    // Assert the updates as diffs.
    {
        // The room shrinks the linked chunk to the last event chunk, so it
        // clears and re-adds the latest event.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                room_stream.recv()
        );
        assert_eq!(diffs.len(), 2);
        assert_matches!(&diffs[0], VectorDiff::Clear);
        assert_matches!(&diffs[1], VectorDiff::Append { values } => {
            assert_eq!(values.len(), 1);
            assert_event_matches_msg(&values[0], "heyo");
        });
    }

    {
        // Then we receive the event from the restarted back-pagination with
        // `second_backpagination`.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                room_stream.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_matches!(&diffs[0], VectorDiff::Insert { index, value: event } => {
            assert_eq!(*index, 0);
            assert_event_matches_msg(event, "finally!");
        });
    }

    assert!(room_stream.is_empty());
}

#[async_test]
async fn test_backpaginating_without_token() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    // If I sync and get informed I've joined The Room, without a previous batch
    // token,
    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));
    server.sync_joined_room(&client, room_id).await;
    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    assert!(events.is_empty());
    assert!(room_stream.is_empty());

    server
        .mock_room_messages()
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("hi").event_id(event_id!("$2")).into_raw_timeline()]))
        .mock_once()
        .mount()
        .await;

    // We don't have a token.
    let pagination = room_event_cache.pagination();

    // If we try to back-paginate with a token, it will hit the end of the
    // timeline and give us the resulting event.
    let BackPaginationOutcome { events, reached_start } =
        pagination.run_backwards_once(20).await.unwrap();

    assert!(reached_start);

    // And we get notified about the new event.
    assert_eq!(events.len(), 1);
    assert_event_matches_msg(&events[0], "hi");

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );
    assert_eq!(diffs.len(), 1);
    assert_matches!(&diffs[0], VectorDiff::Append { values: events } => {
        assert_eq!(events.len(), 1);
        assert_event_matches_msg(&events[0], "hi");
    });

    assert!(room_stream.is_empty());
}

#[async_test]
async fn test_limited_timeline_resets_pagination() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    // If I sync and get informed I've joined The Room, without a previous batch
    // token,
    let room_id = room_id!("!omelette:fromage.fr");
    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));
    server.sync_joined_room(&client, room_id).await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    assert!(events.is_empty());
    assert!(room_stream.is_empty());

    server
        .mock_room_messages()
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("hi").event_id(event_id!("$2")).into_raw_timeline()]))
        .mock_once()
        .mount()
        .await;

    // At the beginning, the paginator is in the idle state.
    let pagination = room_event_cache.pagination();
    let mut pagination_status = pagination.status();
    assert_eq!(pagination_status.get(), PaginationStatus::Idle { hit_timeline_start: false });

    // If we try to back-paginate with a token, it will hit the end of the
    // timeline and give us the resulting event.
    let BackPaginationOutcome { events, reached_start } =
        pagination.run_backwards_once(20).await.unwrap();

    assert_eq!(events.len(), 1);
    assert!(reached_start);

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );
    assert_eq!(diffs.len(), 1);
    assert_matches!(&diffs[0], VectorDiff::Append { values: events } => {
        assert_eq!(events.len(), 1);
        assert_event_matches_msg(&events[0], "hi");
    });

    // And the paginator state delivers this as an update, and is internally
    // consistent with it:
    assert_next_matches_with_timeout!(
        pagination_status,
        PaginationStatus::Idle { hit_timeline_start: true }
    );

    // When a limited sync comes back from the server,
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .set_timeline_limited()
                .set_timeline_prev_batch("prev-batch".to_owned()),
        )
        .await;

    // We have a limited sync, which triggers a shrink to the latest chunk: a
    // gap.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );
    assert_eq!(diffs.len(), 1);
    assert_matches!(&diffs[0], VectorDiff::Clear);

    // The paginator state is reset: status set to Idle, hasn't hit the timeline
    // start.
    assert_next_matches_with_timeout!(
        pagination_status,
        PaginationStatus::Idle { hit_timeline_start: false }
    );

    assert!(room_stream.is_empty());
}

#[async_test]
async fn test_limited_timeline_with_storage() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!galette:saucisse.bzh");
    server.sync_joined_room(&client, room_id).await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let f = EventFactory::new().room(room_id).sender(user_id!("@ben:saucisse.bzh"));

    // First sync: get a message.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_event(f.text_msg("hey yo")),
        )
        .await;

    let (initial_events, mut subscriber) = room_event_cache.subscribe().await.unwrap();

    // This is racy: either the sync has been handled, or it hasn't yet.
    if initial_events.is_empty() {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                subscriber.recv()
        );
        assert_eq!(diffs.len(), 1);

        assert_let!(VectorDiff::Append { values: events } = &diffs[0]);
        assert_eq!(events.len(), 1);
        assert_event_matches_msg(&events[0], "hey yo");
    } else {
        assert_eq!(initial_events.len(), 1);
        assert_event_matches_msg(&initial_events[0], "hey yo");
    }

    assert!(subscriber.is_empty());

    // Second update: get a message but from a limited timeline.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("gappy!"))
                .set_timeline_limited(),
        )
        .await;

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );
    assert_eq!(diffs.len(), 1);

    assert_let!(VectorDiff::Append { values: events } = &diffs[0]);
    assert_eq!(events.len(), 1);
    assert_event_matches_msg(&events[0], "gappy!");

    // That's all, folks!
    assert!(subscriber.is_empty());
}

#[async_test]
async fn test_backpaginate_with_no_initial_events() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // Start with an empty room.
    server.sync_joined_room(&client, room_id).await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    // The first back-pagination will return these two events.
    //
    // Note: it's important to return the same event that came from sync: since
    // we will back-paginate without a prev-batch token first, we'll
    // back-paginate from the end of the timeline, which must include the event
    // we got from sync.

    // We need to trigger the following conditions:
    //
    // - a back-pagination starts,
    // - but then we get events from sync, before the back-pagination is done.
    //
    // The following things will happen:
    //
    // - We don't have a prev-batch token to start with, so the first
    //   back-pagination doesn't start before DEFAULT_WAIT_FOR_TOKEN_DURATION
    //   seconds.
    // - While the back-pagination is actually running, we need a sync adding
    //   events to happen (after DEFAULT_WAIT_FOR_TOKEN_DURATION + 500
    //   milliseconds).
    // - The back-pagination finishes after this sync (after
    //   DEFAULT_WAIT_FOR_TOKEN_DURATION + 1 seconds).

    let wait_time = Duration::from_millis(500);
    server
        .mock_room_messages()
        .with_delay(2 * wait_time)
        .ok(RoomMessagesResponseTemplate::default().end_token("prev_batch").events(vec![
            f.text_msg("world").event_id(event_id!("$3")).into_raw_timeline(),
            f.text_msg("hello").event_id(event_id!("$2")).into_raw_timeline(),
        ]))
        .mock_once()
        .mount()
        .await;

    // The second round of back-pagination will return this one.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("oh well").event_id(event_id!("$1"))]))
        .mock_once()
        .mount()
        .await;

    let pagination = room_event_cache.pagination();

    // Run pagination: since there's no token, we'll wait a bit for a sync to
    // return one, and since there's none, we'll end up starting from the end of
    // the timeline.
    let pagination_clone = pagination.clone();

    let first_pagination = spawn(async move { pagination_clone.run_backwards_once(20).await });

    // Make sure we've waited for the initial token long enough (3 seconds, as
    // of 2024-12-16).
    sleep(Duration::from_millis(3000) + wait_time).await;
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("world").event_id(event_id!("$3"))),
        )
        .await;

    first_pagination.await.expect("joining must work").expect("first backpagination must work");

    // Second pagination will be instant.
    pagination.run_backwards_once(20).await.unwrap();

    // The linked chunk should contain the events in the correct order.
    let events = room_event_cache.events().await.unwrap();

    assert_eq!(events.len(), 3, "{events:?}");
    assert_event_matches_msg(&events[0], "oh well");
    assert_event_matches_msg(&events[1], "hello");
    assert_event_matches_msg(&events[2], "world");
}

#[async_test]
async fn test_backpaginate_replace_empty_gap() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // Start with a room with an event, limited timeline and prev-batch token.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("world").event_id(event_id!("$2")))
                .set_timeline_limited()
                .set_timeline_prev_batch("prev_batch".to_owned()),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut stream) = room_event_cache.subscribe().await.unwrap();
    wait_for_initial_events(events, &mut stream).await;

    // The first back-pagination will return a previous-batch token, but no
    // events.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default().end_token("prev_batch"))
        .mock_once()
        .mount()
        .await;

    // The second round of back-pagination will return this one.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("hello").event_id(event_id!("$1"))]))
        .mock_once()
        .mount()
        .await;

    let pagination = room_event_cache.pagination();

    // Run pagination twice.
    pagination.run_backwards_once(20).await.unwrap();
    pagination.run_backwards_once(20).await.unwrap();

    // The linked chunk should contain the events in the correct order.
    let events = room_event_cache.events().await.unwrap();

    assert_event_matches_msg(&events[0], "hello");
    assert_event_matches_msg(&events[1], "world");
    assert_eq!(events.len(), 2);
}

#[async_test]
async fn test_no_gap_stored_after_deduplicated_sync() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    let initial_events = vec![
        f.text_msg("hello").event_id(event_id!("$1")).into_raw_sync(),
        f.text_msg("world").event_id(event_id!("$2")).into_raw_sync(),
        f.text_msg("sup").event_id(event_id!("$3")).into_raw_sync(),
    ];

    // Start with a room with a few events, limited timeline and prev-batch
    // token.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_bulk(initial_events.clone())
                .set_timeline_limited()
                .set_timeline_prev_batch("prev-batch".to_owned()),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut stream) = room_event_cache.subscribe().await.unwrap();

    if events.is_empty() {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
                stream.recv()
        );
    }

    drop(events);

    let pagination = room_event_cache.pagination();

    // Backpagination will return nothing.
    server
        .mock_room_messages()
        .ok(RoomMessagesResponseTemplate::default())
        .mock_once()
        .mount()
        .await;

    // The first sync was limited, so we have unloaded the full linked chunk,
    // and it only contains the events returned by the sync.
    //
    // The first back-pagination will hit the network, and let us know we've
    // reached the end of the room.

    let outcome = pagination.run_backwards_once(20).await.unwrap();
    assert!(outcome.reached_start);
    assert!(outcome.events.is_empty());

    // Now simulate that the sync returns the same events (which can happen with
    // simplified sliding sync), also as a limited sync.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_bulk(initial_events)
                .set_timeline_limited()
                .set_timeline_prev_batch("prev-batch".to_owned()),
        )
        .await;

    assert!(stream.is_empty());

    {
        let events = room_event_cache.events().await.unwrap();
        assert_event_matches_msg(&events[0], "hello");
        assert_event_matches_msg(&events[1], "world");
        assert_event_matches_msg(&events[2], "sup");
        assert_eq!(events.len(), 3);
    }

    // If any of the following back-paginations fail with a network error,
    // that's because we've stored a gap that's useless. All back-paginations
    // must be loading from the store.
    //
    // The sync was limited, which unloaded the linked chunk, and reloaded only
    // the final events chunk.

    let outcome = pagination.run_backwards_once(20).await.unwrap();
    assert!(outcome.events.is_empty());
    assert!(outcome.reached_start);

    {
        let events = room_event_cache.events().await.unwrap();
        assert_event_matches_msg(&events[0], "hello");
        assert_event_matches_msg(&events[1], "world");
        assert_event_matches_msg(&events[2], "sup");
        assert_eq!(events.len(), 3);
    }
}

#[async_test]
async fn test_no_gap_stored_after_deduplicated_backpagination() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // Start with a room with a single event, limited timeline and prev-batch
    // token.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("sup").event_id(event_id!("$3")).into_raw_sync())
                .set_timeline_limited()
                .set_timeline_prev_batch("prev-batch".to_owned()),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut stream) = room_event_cache.subscribe().await.unwrap();

    if events.is_empty() {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
                stream.recv()
        );
    }

    drop(events);

    // Now, simulate that we expanded the timeline window with sliding sync, by
    // returning more items.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_bulk(vec![
                    f.text_msg("hello").event_id(event_id!("$1")).into_raw_sync(),
                    f.text_msg("world").event_id(event_id!("$2")).into_raw_sync(),
                    f.text_msg("sup").event_id(event_id!("$3")).into_raw_sync(),
                ])
                .set_timeline_limited()
                .set_timeline_prev_batch("prev-batch2".to_owned()),
        )
        .await;

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            stream.recv()
    );
    assert_eq!(diffs.len(), 2);

    assert_matches!(&diffs[0], VectorDiff::Clear);

    // Then the latest event chunk is reloaded. `$ev1`, `$ev2` and `$ev3` are
    // added.
    assert_matches!(&diffs[1], VectorDiff::Append { values: events } => {
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].event_id().unwrap().as_str(), "$1");
        assert_eq!(events[1].event_id().unwrap().as_str(), "$2");
        assert_eq!(events[2].event_id().unwrap().as_str(), "$3");
    });

    assert!(stream.is_empty());

    // For prev-batch2, the back-pagination returns nothing.
    server
        .mock_room_messages()
        .match_from("prev-batch2")
        .ok(RoomMessagesResponseTemplate::default())
        .mock_once()
        .mount()
        .await;

    // Run pagination once: it will consume prev-batch2 first, which is the most
    // recent token, which returns an empty batch, thus indicating the start of
    // the room; but we still have a chunk in storage, so it appears like it's
    // not the start _yet_.
    let pagination = room_event_cache.pagination();

    let outcome = pagination.run_backwards_once(20).await.unwrap();
    assert!(outcome.reached_start.not());
    assert!(outcome.events.is_empty());
    assert!(stream.is_empty());

    // For prev-batch, the back-pagination returns two events we already know,
    // and a previous batch token.
    server
        .mock_room_messages()
        .match_from("prev-batch")
        .ok(RoomMessagesResponseTemplate::default().end_token("prev-batch3").events(vec![
            // Items in reverse order, since this is back-pagination.
            f.text_msg("world").event_id(event_id!("$2")).into_raw_timeline(),
            f.text_msg("hello").event_id(event_id!("$1")).into_raw_timeline(),
        ]))
        .mock_once()
        .mount()
        .await;

    // Run pagination a second time: it will consume prev-batch, which is the
    // least recent token.
    let outcome = pagination.run_backwards_once(20).await.unwrap();
    assert!(outcome.reached_start);
    assert!(outcome.events.is_empty());
    assert!(stream.is_empty());

    // If this back-pagination fails, that's because it's trying to hit network.
    // In that case, it means we stored the gap with the prev-batch3 token,
    // while we shouldn't have to, since it is useless; all events were
    // deduplicated from the previous pagination.

    let (events, stream) = room_event_cache.subscribe().await.unwrap();
    assert_event_matches_msg(&events[0], "hello");
    assert_event_matches_msg(&events[1], "world");
    assert_event_matches_msg(&events[2], "sup");
    assert_eq!(events.len(), 3);

    assert!(stream.is_empty());
}

#[async_test]
async fn test_dont_delete_gap_that_wasnt_inserted() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // Start with a room with a single event, limited timeline and prev-batch
    // token.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("sup").event_id(event_id!("$3")).into_raw_sync())
                .set_timeline_limited()
                .set_timeline_prev_batch("prev-batch".to_owned()),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut stream) = room_event_cache.subscribe().await.unwrap();
    if events.is_empty() {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
                stream.recv()
        );
    }
    drop(events);

    // Back-paginate to consume the existing gap. Say the back-pagination
    // doesn't return anything.
    server
        .mock_room_messages()
        .match_from("prev-batch")
        .ok(RoomMessagesResponseTemplate::default())
        .mock_once()
        .mount()
        .await;
    room_event_cache.pagination().run_backwards_once(20).await.unwrap();

    // This doesn't cause an update, because nothing changed.
    assert!(stream.is_empty());

    // After a restart, a sync with the same sliding sync window may return the
    // same events, but no prev-batch token this time.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![
                f.text_msg("sup").event_id(event_id!("$3")).into_raw_sync(),
            ]),
        )
        .await;

    // This doesn't cause an update, because nothing changed.
    assert!(stream.is_empty());
}

#[async_test]
async fn test_apply_redaction_when_redaction_comes_later() {
    let server = MatrixMockServer::new().await;

    // Create a manual event cache store, so we can reuse it across multiple
    // clients.
    let state_memory_store = matrix_sdk_base::store::MemoryStore::new();
    let event_cache_store = Arc::new(MemoryStore::new());
    let store_config = StoreConfig::new(CrossProcessLockConfig::multi_process("hodlor"))
        .state_store(state_memory_store)
        .event_cache_store(event_cache_store);
    let client = server
        .client_builder()
        .on_builder(|builder| builder.store_config(store_config.clone()))
        .build()
        .await;

    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // Start with a room with one event.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_event(
                f.text_msg("inapprops").event_id(event_id!("$1")).into_raw_sync(),
            ),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    // Wait for the event.
    let (events, mut subscriber) = room_event_cache.subscribe().await.unwrap();
    if events.is_empty() {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
                subscriber.recv()
        );
    }

    // Sync a redaction for the event $1.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.redaction(event_id!("$1")).into_raw_sync()),
        )
        .await;

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );

    assert_eq!(diffs.len(), 2);

    // First, the redaction event itself.
    {
        assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
        assert_eq!(new_events.len(), 1);
        let ev = new_events[0].raw().deserialize().unwrap();
        assert_let!(
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(ev)) = ev
        );
        assert_eq!(ev.redacts(&RedactionRules::V1).unwrap(), "$1");
    }

    // Then, we have an update for the redacted event.
    {
        assert_let!(VectorDiff::Set { index: 0, value: redacted_event } = &diffs[1]);
        let ev = redacted_event.raw().deserialize().unwrap();
        assert_let!(
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(ev)) = ev
        );
        // The event has been redacted!
        assert_matches!(ev.as_original(), None);
    }

    // And done for now.
    assert!(subscriber.is_empty());

    // If another client is created with the same store, then the stored event
    // is already redacted.
    drop(client);

    let client = server
        .client_builder()
        .on_builder(|builder| builder.store_config(store_config))
        .build()
        .await;
    let (cache, _drop_handles) = client.event_cache().unwrap().room(room_id).await.unwrap();

    let events = cache.events().await.unwrap();

    // We have two events:
    assert_eq!(events.len(), 2);

    // The initial event (that's been redacted),
    let ev = events[0].raw().cast_ref_unchecked::<AnySyncMessageLikeEvent>().deserialize().unwrap();
    assert!(ev.is_redacted());

    // And the redacted event.
    assert_eq!(
        events[1].raw().deserialize().unwrap().event_type(),
        TimelineEventType::RoomRedaction
    );
}

#[async_test]
async fn test_apply_redaction_on_an_in_store_event() {
    let room_id = room_id!("!foo:bar.baz");
    let event_factory = EventFactory::new().room(room_id).sender(User::Alice);

    // Set up the event cache store.
    let event_cache_store = MemoryStore::new();

    // The event cache contains 2 chunks as such (from older to newewst):
    //
    // 1. a chunk of 1 item, the one we are going to redact!
    // 2. a chunk of 1 item, the chunk that is going to be loaded.
    event_cache_store
        .handle_linked_chunk_updates(
            LinkedChunkId::Room(room_id),
            vec![
                // chunk #1
                Update::NewItemsChunk { previous: None, new: ChunkIdentifier::new(0), next: None },
                // … and its item
                Update::PushItems {
                    at: Position::new(ChunkIdentifier::new(0), 0),
                    items: vec![
                        event_factory.text_msg("foo").event_id(event_id!("$ev0")).into_event(),
                    ],
                },
                // chunk #2
                Update::NewItemsChunk {
                    previous: Some(ChunkIdentifier::new(0)),
                    new: ChunkIdentifier::new(1),
                    next: None,
                },
                // … and its item
                Update::PushItems {
                    at: Position::new(ChunkIdentifier::new(1), 0),
                    items: vec![
                        event_factory.text_msg("foo").event_id(event_id!("$ev1")).into_event(),
                    ],
                },
            ],
        )
        .await
        .unwrap();

    let server = MatrixMockServer::new().await;
    let client = server
        .client_builder()
        .on_builder(move |builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                    holder_name: "foo".to_owned(),
                })
                .event_cache_store(event_cache_store),
            )
        })
        .build()
        .await;

    server.sync_joined_room(&client, room_id).await;
    let (room_event_cache, _room_event_cache_drop_handle) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (initial_updates, mut updates_stream) = room_event_cache.subscribe().await.unwrap();

    // Initial events!
    //
    // Only 1 events is loaded, as expected, from the last chunk.
    {
        assert_eq!(initial_updates.len(), 1);
        assert_event_id!(initial_updates[0], "$ev1");

        // The stream of updates is waiting, patiently.
        assert!(updates_stream.is_empty());
    }

    // Sync a redaction for `$ev0`.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_event(
                event_factory
                    .redaction(event_id!("$ev0"))
                    .event_id(event_id!("$ev2"))
                    .into_raw_sync(),
            ),
        )
        .await;

    // Let's check the stream.
    let update = updates_stream.recv().await.unwrap();

    assert_matches!(update, RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
        // 1 diff for the `m.room.redaction`. The event being redacted is not
        // in-memory yet, it's only in the store, so no update for it.
        assert_eq!(diffs.len(), 1);

        assert_matches!(&diffs[0], VectorDiff::Append { values: events } => {
            assert_eq!(events.len(), 1);
            assert_event_id!(&events[0], "$ev2");
        });
    });

    assert!(updates_stream.is_empty());

    // To see if `$ev0` has been redacted in the store, let's paginate!
    let outcome = room_event_cache.pagination().run_backwards_until(1).await.unwrap();

    // 1 event, no surprise.
    assert_eq!(outcome.events.len(), 1);
    assert_event_id!(outcome.events[0], "$ev0");
    assert_matches!(
        outcome.events[0].raw().deserialize().unwrap(),
        AnySyncTimelineEvent::MessageLike(event) => {
            // The event has been redacted!
            assert!(event.is_redacted());
        }
    );

    // Let's check the stream. It should reflect what the `pagination_outcome`
    // provides.
    let update = updates_stream.recv().await.unwrap();

    assert_matches!(update, RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
        assert_eq!(diffs.len(), 1);

        assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value: event } => {
            assert_event_id!(event, "$ev0");
            assert_matches!(
                event.raw().deserialize().unwrap(),
                AnySyncTimelineEvent::MessageLike(event) => {
                    // The event has been redacted!
                    assert!(event.is_redacted());
                }
            );
        });
    });

    assert!(updates_stream.is_empty());
}

#[async_test]
async fn test_apply_redaction_when_redacted_and_redaction_are_in_same_sync() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");
    server.sync_joined_room(&client, room_id).await;
    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (_events, mut subscriber) = room_event_cache.subscribe().await.unwrap();

    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // Now include a sync with both the original event *and* the redacted one.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("bleh").event_id(event_id!("$2")).into_raw_sync())
                .add_timeline_event(f.redaction(event_id!("$2")).into_raw_sync()),
        )
        .await;

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );

    assert_eq!(diffs.len(), 2);

    // First, we get an update with all the new events.
    {
        assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
        assert_eq!(new_events.len(), 2);

        // The original event.
        let ev = new_events[0].raw().deserialize().unwrap();
        assert_let!(
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(ev)) = ev
        );
        assert_eq!(ev.as_original().unwrap().content.body(), "bleh");

        // The redaction.
        let ev = new_events[1].raw().deserialize().unwrap();
        assert_let!(
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(ev)) = ev
        );
        assert_eq!(ev.redacts(&RedactionRules::V1).unwrap(), "$2");
    }

    // Then the redaction of the event happens separately.
    {
        assert_let!(VectorDiff::Set { index: 0, value: redacted_event } = &diffs[1]);
        let ev = redacted_event.raw().deserialize().unwrap();
        assert_let!(
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(ev)) = ev
        );
        // The event has been redacted!
        assert_matches!(ev.as_original(), None);
    }

    // That's all, folks!
    assert!(subscriber.is_empty());
}

#[async_test]
async fn test_lazy_loading() {
    let room_id = room_id!("!foo:bar.baz");
    let event_factory = EventFactory::new().room(room_id).sender(User::Alice);

    // Set up the event cache store.
    let event_cache_store = MemoryStore::new();

    // The event cache contains 4 chunks as such (from newest to older):
    // 4. a chunk of 7 items
    // 3. a chunk of 5 items
    // 2. a chunk of a gap
    //
    // 1. a chunk of 6 items
    event_cache_store
        .handle_linked_chunk_updates(
            LinkedChunkId::Room(room_id),
            vec![
                // chunk #1
                Update::NewItemsChunk { previous: None, new: ChunkIdentifier::new(0), next: None },
                // … and its 6 items
                Update::PushItems {
                    at: Position::new(ChunkIdentifier::new(0), 0),
                    items: (0..6)
                        .map(|nth| {
                            event_factory
                                .text_msg("foo")
                                .event_id(EventId::parse(format!("$ev0_{nth}")).unwrap())
                                .into_event()
                        })
                        .collect::<Vec<_>>(),
                },
                // chunk #2
                Update::NewGapChunk {
                    previous: Some(ChunkIdentifier::new(0)),
                    new: ChunkIdentifier::new(1),
                    next: None,
                    gap: Gap { token: "raclette".to_owned() },
                },
                // chunk #3
                Update::NewItemsChunk {
                    previous: Some(ChunkIdentifier::new(1)),
                    new: ChunkIdentifier::new(2),
                    next: None,
                },
                // … and its 5 items
                Update::PushItems {
                    at: Position::new(ChunkIdentifier::new(2), 0),
                    items: (0..5)
                        .map(|nth| {
                            event_factory
                                .text_msg("foo")
                                .event_id(EventId::parse(format!("$ev2_{nth}")).unwrap())
                                .into_event()
                        })
                        .collect::<Vec<_>>(),
                },
                // chunk #4
                Update::NewItemsChunk {
                    previous: Some(ChunkIdentifier::new(2)),
                    new: ChunkIdentifier::new(3),
                    next: None,
                },
                // … and its 7 items
                Update::PushItems {
                    at: Position::new(ChunkIdentifier::new(3), 0),
                    items: (0..7)
                        .map(|nth| {
                            event_factory
                                .text_msg("foo")
                                .event_id(EventId::parse(format!("$ev3_{nth}")).unwrap())
                                .into_event()
                        })
                        .collect::<Vec<_>>(),
                },
            ],
        )
        .await
        .unwrap();

    let server = MatrixMockServer::new().await;
    let client = server
        .client_builder()
        .on_builder(move |builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                    holder_name: "foo".to_owned(),
                })
                .event_cache_store(event_cache_store),
            )
        })
        .build()
        .await;

    server.sync_joined_room(&client, room_id).await;
    let (room_event_cache, _room_event_cache_drop_handle) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (initial_updates, mut updates_stream) = room_event_cache.subscribe().await.unwrap();

    // Initial events!
    //
    // Only 7 events are loaded! They are from the last chunk.
    {
        assert_eq!(initial_updates.len(), 7);

        // Yummy, exactly what we expect!
        assert_event_id!(initial_updates[0], "$ev3_0");
        assert_event_id!(initial_updates[1], "$ev3_1");
        assert_event_id!(initial_updates[2], "$ev3_2");
        assert_event_id!(initial_updates[3], "$ev3_3");
        assert_event_id!(initial_updates[4], "$ev3_4");
        assert_event_id!(initial_updates[5], "$ev3_5");
        assert_event_id!(initial_updates[6], "$ev3_6");

        // The stream of updates is waiting, patiently.
        assert!(updates_stream.is_empty());
    }

    // Let's paginate to load more!
    //
    // One more chunk will be loaded from the store. This new chunk contains 5
    // items. No need to reach the network.
    {
        let outcome = room_event_cache.pagination().run_backwards_until(1).await.unwrap();

        // Oh! 5 events! How classy.
        assert_eq!(outcome.events.len(), 5);

        // Hello you. Well… Uoy olleh! Remember, this is a backwards pagination,
        // so events are returned in reverse order.
        assert_event_id!(outcome.events[0], "$ev2_4");
        assert_event_id!(outcome.events[1], "$ev2_3");
        assert_event_id!(outcome.events[2], "$ev2_2");
        assert_event_id!(outcome.events[3], "$ev2_1");
        assert_event_id!(outcome.events[4], "$ev2_0");

        // And there is more, but this, kids, is for later.
        assert!(outcome.reached_start.not());

        // Let's check the stream. It should reflect what the
        // `pagination_outcome` provides.
        let update = updates_stream.recv().await.unwrap();

        assert_matches!(update, RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
            // 5 diffs?! *feigns surprise*
            assert_eq!(diffs.len(), 5);

            // Hello you. Again. This time in the expected order because it
            // reflects the order in the linked chunk.
            assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value: event } => {
                assert_event_id!(event, "$ev2_0");
            });
            assert_matches!(&diffs[1], VectorDiff::Insert { index: 1, value: event } => {
                assert_event_id!(event, "$ev2_1");
            });
            assert_matches!(&diffs[2], VectorDiff::Insert { index: 2, value: event } => {
                assert_event_id!(event, "$ev2_2");
            });
            assert_matches!(&diffs[3], VectorDiff::Insert { index: 3, value: event } => {
                assert_event_id!(event, "$ev2_3");
            });
            assert_matches!(&diffs[4], VectorDiff::Insert { index: 4, value: event } => {
                assert_event_id!(event, "$ev2_4");
            });
        });

        assert!(updates_stream.is_empty());
    }

    // This is a funny game. We are having fun, don't we? Let's paginate to load
    // moaare!
    //
    // One more chunk will be loaded from the store. This new chunk contains a
    // gap. Network will be reached. 4 events will be received, and inserted in
    // the event cache store, forever 🫶.
    {
        let _network_pagination = server
            .mock_room_messages()
            .match_from("raclette")
            .ok(RoomMessagesResponseTemplate::default().end_token("numerobis").events(
                (1..5) // Yes, the 0nth will be fetched with the next pagination.
                    // Backwards pagination implies events are in “reverse
                    // order”.
                    .rev()
                    .map(|nth| {
                        event_factory
                            .text_msg("foo")
                            .event_id(EventId::parse(format!("$ev1_{nth}")).unwrap())
                    })
                    .collect::<Vec<_>>(),
            ))
            .mock_once()
            .mount_as_scoped()
            .await;

        let outcome = room_event_cache.pagination().run_backwards_until(1).await.unwrap();

        // 🙈… 4 events! Of course. We've never doubt.
        assert_eq!(outcome.events.len(), 4);

        // Hello you, in reverse order because this is a backward pagination.
        assert_event_id!(outcome.events[0], "$ev1_4");
        assert_event_id!(outcome.events[1], "$ev1_3");
        assert_event_id!(outcome.events[2], "$ev1_2");
        assert_event_id!(outcome.events[3], "$ev1_1");

        // And there is more because we didn't reach the start of the timeline
        // yet.
        assert!(outcome.reached_start.not());

        // Let's check the stream. It should reflect what the
        // `pagination_outcome` provides.
        let update = updates_stream.recv().await.unwrap();

        assert_matches!(update, RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
            // 1, … 2, … 3, … 4 diffs! Quod Erat Demonstrandum.
            assert_eq!(diffs.len(), 4);

            // Hello you. Again. And again, in the expected order.
            assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value: event } => {
                assert_event_id!(event, "$ev1_1");
            });
            assert_matches!(&diffs[1], VectorDiff::Insert { index: 1, value: event } => {
                assert_event_id!(event, "$ev1_2");
            });
            assert_matches!(&diffs[2], VectorDiff::Insert { index: 2, value: event } => {
                assert_event_id!(event, "$ev1_3");
            });
            assert_matches!(&diffs[3], VectorDiff::Insert { index: 3, value: event } => {
                assert_event_id!(event, "$ev1_4");
            });
        });

        assert!(updates_stream.is_empty());
    }

    // More interesting now. Let's paginate again!
    //
    // A new chunk containing a gap has been inserted by the previous network
    // pagination, because it contained an `end` token. Let's see how the
    // `EventCache` will reconcile all that. A new chunk will not be loaded from
    // the store because the last chunk is a gap.
    //
    // The new network pagination will return 1 new event, and 1 event already
    // known. The complex part is: how to detect if an event is known if not all
    // events are loaded in memory? This is what we mostly test here.
    {
        let _network_pagination = server
            .mock_room_messages()
            .match_from("numerobis")
            .ok(RoomMessagesResponseTemplate::default().end_token("trois").events(vec![
                // Backwards pagination implies events are in “reverse order”.
                //
                // The new event.
                event_factory.text_msg("foo").event_id(event_id!("$ev1_0")),
                // And the event we already know in the event cache' store. It's
                // not yet in memory, but it is in the store for sure!
                event_factory.text_msg("foo").event_id(event_id!("$ev0_5")),
            ]))
            .mock_once()
            .mount_as_scoped()
            .await;

        let outcome = room_event_cache.pagination().run_backwards_until(1).await.unwrap();

        // 2 events; the already known is reinserted.
        assert_eq!(outcome.events.len(), 2);
        assert_event_id!(outcome.events[0], "$ev1_0");
        assert_event_id!(outcome.events[1], "$ev0_5");

        // Still not the start of the timeline.
        assert!(outcome.reached_start.not());

        // The stream is consistent with what we observed.
        let update = updates_stream.recv().await.unwrap();

        assert_matches!(update, RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
            // 2 diffs: one for inserting each event.
            //
            // We don't get a notification about the removal, because it
            // happened _in the store_, so it's not reflected in the vector that
            // materializes the lazy-loaded chunk.
            assert_eq!(diffs.len(), 2);

            assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value: event } => {
                assert_event_id!(event, "$ev0_5");
            });
            assert_matches!(&diffs[1], VectorDiff::Insert { index: 1, value: event } => {
                assert_event_id!(event, "$ev1_0");
            });
        });

        assert!(updates_stream.is_empty());
    }

    // Continue to paginate.
    //
    // A new chunk containing a gap has been inserted by the previous network
    // pagination, because (i) it contained an `end` token, and (ii) not all the
    // fetched events were duplicated. Let's paginate again!
    //
    // The new network pagination will return, let's say, 2 known events. They
    // will all be deduplicated, so zero events will be inserted. However, we do
    // paginate until there's at least one event. The first pagination will
    // return zero event, the gap chunk will be removed, a second pagination
    // will then run. This time, the store will be hit.
    {
        let _network_pagination = server
            .mock_room_messages()
            .match_from("trois")
            .ok(RoomMessagesResponseTemplate::default().end_token("quattuor").events(
                // Only events we already know about in the store.
                (4..6)
                    // Backwards pagination implies events are in “reverse order”.
                    .rev()
                    .map(|nth| {
                        event_factory
                            .text_msg("foo")
                            .event_id(EventId::parse(format!("$ev0_{nth}")).unwrap())
                    })
                    .collect::<Vec<_>>(),
            ))
            .mock_once() // once!
            .mount_as_scoped()
            .await;

        let outcome = room_event_cache.pagination().run_backwards_until(1).await.unwrap();

        // 🙊 … 5 events! Wait, what? Yes! The network has returned 2 known
        // events, they have all been deduplicated, resulting in the removal of
        // the gap chunk. We then re-ran the pagination, and this time the store
        // is reached, and it reflects the deduplicated $ev0_5 from a previous
        // back-pagination.
        assert_eq!(outcome.events.len(), 5);

        // Hello to all of you!
        assert_event_id!(outcome.events[0], "$ev0_4");
        assert_event_id!(outcome.events[1], "$ev0_3");
        assert_event_id!(outcome.events[2], "$ev0_2");
        assert_event_id!(outcome.events[3], "$ev0_1");
        assert_event_id!(outcome.events[4], "$ev0_0");

        // This was the start of the timeline \o/
        assert!(outcome.reached_start);

        // Let's check the stream for the last time.
        let update = updates_stream.recv().await.unwrap();

        assert_matches!(update, RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
            assert_eq!(diffs.len(), 5);

            assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value: event } => {
                assert_event_id!(event, "$ev0_0");
            });
            assert_matches!(&diffs[1], VectorDiff::Insert { index: 1, value: event } => {
                assert_event_id!(event, "$ev0_1");
            });
            assert_matches!(&diffs[2], VectorDiff::Insert { index: 2, value: event } => {
                assert_event_id!(event, "$ev0_2");
            });
            assert_matches!(&diffs[3], VectorDiff::Insert { index: 3, value: event } => {
                assert_event_id!(event, "$ev0_3");
            });
            assert_matches!(&diffs[4], VectorDiff::Insert { index: 4, value: event } => {
                assert_event_id!(event, "$ev0_4");
            });
        });
    }

    assert!(updates_stream.is_empty());
}

#[async_test]
async fn test_deduplication() {
    let room_id = room_id!("!foo:bar.baz");
    let event_factory = EventFactory::new().room(room_id).sender(User::Alice);

    // Set up the event cache store.
    let event_cache_store = MemoryStore::new();

    // The event cache contains 2 chunks as such (from newest to older):
    // 2. a chunk of 4 items
    // 1. a chunk of 3 items
    event_cache_store
        .handle_linked_chunk_updates(
            LinkedChunkId::Room(room_id),
            vec![
                // chunk #0
                Update::NewItemsChunk { previous: None, new: ChunkIdentifier::new(0), next: None },
                // … and its 4 items
                Update::PushItems {
                    at: Position::new(ChunkIdentifier::new(0), 0),
                    items: (0..4)
                        .map(|nth| {
                            event_factory
                                .text_msg("foo")
                                .event_id(EventId::parse(format!("$ev0_{nth}")).unwrap())
                                .into_event()
                        })
                        .collect::<Vec<_>>(),
                },
                // chunk #1
                Update::NewItemsChunk {
                    previous: Some(ChunkIdentifier::new(0)),
                    new: ChunkIdentifier::new(1),
                    next: None,
                },
                // … and its 3 items
                Update::PushItems {
                    at: Position::new(ChunkIdentifier::new(1), 0),
                    items: (0..3)
                        .map(|nth| {
                            event_factory
                                .text_msg("foo")
                                .event_id(EventId::parse(format!("$ev1_{nth}")).unwrap())
                                .into_event()
                        })
                        .collect::<Vec<_>>(),
                },
            ],
        )
        .await
        .unwrap();

    let mock_server = MatrixMockServer::new().await;
    let client = mock_server
        .client_builder()
        .on_builder(move |builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                    holder_name: "foo".to_owned(),
                })
                .event_cache_store(event_cache_store),
            )
        })
        .build()
        .await;

    mock_server.sync_joined_room(&client, room_id).await;
    let (room_event_cache, _room_event_cache_drop_handle) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (initial_updates, mut updates_stream) = room_event_cache.subscribe().await.unwrap();

    // One chunk has been loaded, so there are 3 events in memory.
    {
        assert_eq!(initial_updates.len(), 3);

        assert_event_id!(initial_updates[0], "$ev1_0");
        assert_event_id!(initial_updates[1], "$ev1_1");
        assert_event_id!(initial_updates[2], "$ev1_2");

        assert!(updates_stream.is_empty());
    }

    // Now let's imagine we have a sync. Do you know what's funny? This sync is
    // a bit weird. It's totally messy but our system is robust, so nothing will
    // fail.
    //
    // The sync contains 6 events:
    //
    // - 2 of them are duplicated with events in the loaded chunk #1,
    // - 2 of them are duplicated with events in the store (so not loaded yet),
    // - 2 events are unique.
    mock_server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                // The 2 events duplicated with the ones from the loaded chunk.
                .add_timeline_event(event_factory.text_msg("foo").event_id(event_id!("$ev1_0")))
                .add_timeline_event(event_factory.text_msg("foo").event_id(event_id!("$ev1_2")))
                // The 2 events duplicated with the ones from the not-loaded chunk.
                .add_timeline_event(event_factory.text_msg("foo").event_id(event_id!("$ev0_1")))
                .add_timeline_event(event_factory.text_msg("foo").event_id(event_id!("$ev0_2")))
                // The 2 unique events.
                .add_timeline_event(event_factory.text_msg("foo").event_id(event_id!("$ev3_0")))
                .add_timeline_event(event_factory.text_msg("foo").event_id(event_id!("$ev3_1"))),
        )
        .await;

    // What should we see?
    //
    // - On `updates_stream`: 2 events from the loaded chunk #1 must be removed,
    //   and 6 events must be added inserted (!); indeed, 4 are removed and
    //   re-inserted at the back, plus 2 events are newly inserted at the back,
    //   so 6 are inserted,
    // - On the store, 2 events must be removed from chunk #0
    //
    // First off, let's check `updates_stream`.
    {
        let update = updates_stream.recv().await.unwrap();

        assert_matches!(update, RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
            // 3 diffs, of course.
            assert_eq!(diffs.len(), 3);

            // Note that index 2 is removed before index 0!
            assert_matches!(&diffs[0], VectorDiff::Remove { index } => {
                assert_eq!(*index, 2);
            });
            assert_matches!(&diffs[1], VectorDiff::Remove { index } => {
                assert_eq!(*index, 0);
            });
            assert_matches!(&diffs[2], VectorDiff::Append { values: events } => {
                assert_eq!(events.len(), 6);

                assert_event_id!(&events[0], "$ev1_0");
                assert_event_id!(&events[1], "$ev1_2");
                assert_event_id!(&events[2], "$ev0_1");
                assert_event_id!(&events[3], "$ev0_2");
                assert_event_id!(&events[4], "$ev3_0");
                assert_event_id!(&events[5], "$ev3_1");
            });
        });
    }

    // Hands in the air, don't touch your keyboard, let's see the state of the
    // store by paginating backwards. `$ev0_1` and `$ev0_2` **MUST be absent**.
    {
        let outcome = room_event_cache.pagination().run_backwards_until(1).await.unwrap();

        // Alrighty, we should get 2 events since 2 of 4 should have been
        // removed.
        assert_eq!(outcome.events.len(), 2);

        // Hello, in reverse order because it's a backward pagination.
        assert_event_id!(outcome.events[0], "$ev0_3");
        assert_event_id!(outcome.events[1], "$ev0_0");

        // Let's check what the stream has to say.
        let update = updates_stream.recv().await.unwrap();

        assert_matches!(update, RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
            // 2 diffs, but who's counting?
            assert_eq!(diffs.len(), 2);

            assert_matches!(&diffs[0], VectorDiff::Insert { index: 0, value: event } => {
                assert_event_id!(event, "$ev0_0");
            });
            assert_matches!(&diffs[1], VectorDiff::Insert { index: 1, value: event } => {
                assert_event_id!(event, "$ev0_3");
            });
        });
    }
}

#[async_test]
async fn test_deduplication_after_event_without_event_type() {
    let room_id = room_id!("!foo:bar.baz");
    let event_factory = EventFactory::new().room(room_id).sender(User::Alice);

    let event_cache_store = Arc::new(MemoryStore::new());

    let mock_server = MatrixMockServer::new().await;
    let client = mock_server
        .client_builder()
        .on_builder({
            let event_cache_store = event_cache_store.clone();
            move |builder| {
                builder.store_config(
                    StoreConfig::new(CrossProcessLockConfig::MultiProcess {
                        holder_name: "foo".to_owned(),
                    })
                    .event_cache_store(event_cache_store),
                )
            }
        })
        .build()
        .await;

    mock_server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(event_factory.text_msg("c").event_id(event_id!("$c")))
                .set_timeline_prev_batch("prev_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _room_event_cache_drop_handle) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    // An event with an ID, but no event type. The stores never persist such an
    // event, so it must not reach the in-memory linked chunk either, otherwise
    // the in-memory positions and the in-store positions would diverge.
    //
    // Note: it's received via a back-pagination, since a sync containing it
    // would fail in the event handlers.
    let event_without_event_type = Raw::<AnyTimelineEvent>::from_json_string(
        r#"{
            "event_id": "$no_type",
            "room_id": "!foo:bar.baz",
            "sender": "@alice:example.org",
            "origin_server_ts": 0,
            "content": {}
        }"#
        .to_owned(),
    )
    .unwrap();

    // Note: events must be presented in reversed order, since this is
    // back-pagination.
    mock_server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default().events(vec![
            event_factory.text_msg("b").event_id(event_id!("$b")).into_raw_timeline(),
            event_without_event_type,
            event_factory.text_msg("a").event_id(event_id!("$a")).into_raw_timeline(),
        ]))
        .mock_once()
        .mount()
        .await;

    room_event_cache.pagination().run_backwards_once(20).await.unwrap();

    // The event without an event type has been dropped.
    let events = room_event_cache.events().await.unwrap();
    assert_eq!(events.len(), 3);
    assert_event_id!(events[0], "$a");
    assert_event_id!(events[1], "$b");
    assert_event_id!(events[2], "$c");

    let (_, mut updates_stream) = room_event_cache.subscribe().await.unwrap();

    // Receive `$b` again, along with a new event (otherwise the sync would be
    // ignored, since all its events would be duplicates): `$b` must be
    // deduplicated, i.e. the old `$b` is removed and the new one is pushed at
    // the back.
    mock_server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(event_factory.text_msg("b").event_id(event_id!("$b")))
                .add_timeline_event(event_factory.text_msg("d").event_id(event_id!("$d"))),
        )
        .await;

    assert_matches!(
        updates_stream.recv().await.unwrap(),
        RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) => {
            assert_eq!(diffs.len(), 2);
            assert_matches!(&diffs[0], VectorDiff::Remove { index: 1 });
            assert_matches!(&diffs[1], VectorDiff::Append { values: events } => {
                assert_eq!(events.len(), 2);
                assert_event_id!(&events[0], "$b");
                assert_event_id!(&events[1], "$d");
            });
        }
    );

    let events = room_event_cache.events().await.unwrap();
    assert_eq!(events.len(), 4);
    assert_event_id!(events[0], "$a");
    assert_event_id!(events[1], "$c");
    assert_event_id!(events[2], "$b");
    assert_event_id!(events[3], "$d");

    // The store must agree with the in-memory linked chunk.
    let stored_linked_chunk = from_all_chunks::<10, _, _>(
        event_cache_store.load_all_chunks(LinkedChunkId::Room(room_id)).await.unwrap(),
    )
    .unwrap()
    .unwrap();
    let stored_events = stored_linked_chunk.items().map(|(_, event)| event).collect::<Vec<_>>();
    assert_eq!(stored_events.len(), 4);
    assert_event_id!(stored_events[0], "$a");
    assert_event_id!(stored_events[1], "$c");
    assert_event_id!(stored_events[2], "$b");
    assert_event_id!(stored_events[3], "$d");
}

#[async_test]
async fn test_timeline_then_empty_timeline_then_deduplication_with_storage() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!galette:saucisse.bzh");
    server.sync_joined_room(&client, room_id).await;

    let f = EventFactory::new().room(room_id).sender(user_id!("@ben:saucisse.bzh"));

    // Previous batch of events which will be received via /messages, in
    // chronological order.
    let previous_events = [
        f.text_msg("previous1").event_id(event_id!("$prev1")).into_raw_timeline(),
        f.text_msg("previous2").event_id(event_id!("$prev2")).into_raw_timeline(),
        f.text_msg("previous3").event_id(event_id!("$prev3")).into_raw_timeline(),
    ];

    // Latest events which will be received via /sync, in chronological order.
    let latest_events = [
        f.text_msg("latest3").event_id(event_id!("$latest3")).into_raw_timeline(),
        f.text_msg("latest2").event_id(event_id!("$latest2")).into_raw_timeline(),
        f.text_msg("latest1").event_id(event_id!("$latest1")).into_raw_timeline(),
    ];

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (initial_events, mut subscriber) = room_event_cache.subscribe().await.unwrap();
    assert!(initial_events.is_empty());

    // Receive a sync with only the latest events.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .set_timeline_limited()
                .set_timeline_prev_batch("token-before-latest")
                .add_timeline_bulk(latest_events.clone().into_iter().map(Raw::cast)),
        )
        .await;

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );
    assert_eq!(diffs.len(), 2);
    assert_let!(VectorDiff::Clear = &diffs[0]);
    assert_let!(VectorDiff::Append { values } = &diffs[1]);

    assert_eq!(values.len(), 3);
    assert_event_matches_msg(&values[0], "latest3");
    assert_event_matches_msg(&values[1], "latest2");
    assert_event_matches_msg(&values[2], "latest1");

    // Receive a timeline without any items.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .set_timeline_limited()
                .set_timeline_prev_batch("token-after-latest"),
        )
        .await;

    // The timeline is limited, so the linked chunk is shrunk to the latest
    // chunk.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );
    assert_eq!(diffs.len(), 1);
    assert_let!(VectorDiff::Clear = &diffs[0]);

    assert!(subscriber.is_empty());

    // Back-paginate.
    let all_events = previous_events.into_iter().chain(latest_events).rev().collect::<Vec<_>>();

    server
        .mock_room_messages()
        // The prev_batch from the second sync.
        .match_from("token-after-latest")
        .ok(RoomMessagesResponseTemplate::default().end_token("messages-end-2").events(all_events))
        .named("messages-since-after-latest")
        .mount()
        .await;

    let outcome = room_event_cache.pagination().run_backwards_once(10).await.unwrap();
    assert!(outcome.reached_start.not());
    assert_eq!(outcome.events.len(), 6);

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );
    assert_eq!(diffs.len(), 1);

    // Yay.
    assert_let!(VectorDiff::Append { values } = &diffs[0]);
    assert_eq!(values.len(), 6);
    assert_event_matches_msg(&values[0], "previous1");
    assert_event_matches_msg(&values[1], "previous2");
    assert_event_matches_msg(&values[2], "previous3");
    assert_event_matches_msg(&values[3], "latest3");
    assert_event_matches_msg(&values[4], "latest2");
    assert_event_matches_msg(&values[5], "latest1");

    // That's all, folks!
    assert!(subscriber.is_empty());
}

#[async_test]
async fn test_dont_remove_only_gap() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!galette:saucisse.bzh");
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .set_timeline_limited()
                .set_timeline_prev_batch("brillat-savarin"),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    server
        .mock_room_messages()
        .match_from("brillat-savarin")
        .ok(RoomMessagesResponseTemplate::default())
        .named("room/messages")
        .mount()
        .await;

    // Back-paginate with the given token.
    let outcome = room_event_cache.pagination().run_backwards_once(16).await.unwrap();
    assert!(outcome.reached_start);
}

#[async_test]
async fn test_clear_all_rooms() {
    let sleeping_room_id = room_id!("!dodo:saucisse.bzh");
    let event_cache_store = Arc::new(MemoryStore::new());

    let f = EventFactory::new().room(sleeping_room_id);
    let ev0 = f.text_msg("hi").sender(User::Alice).event_id(event_id!("$ev0")).into_event();

    // Feed the cache with one room with one event, before the client is
    // created. This room will remain sleeping.
    {
        let cid = ChunkIdentifier::new(0);
        event_cache_store
            .handle_linked_chunk_updates(
                LinkedChunkId::Room(sleeping_room_id),
                vec![
                    Update::NewItemsChunk { previous: None, new: cid, next: None },
                    Update::PushItems { at: Position::new(cid, 0), items: vec![ev0] },
                ],
            )
            .await
            .unwrap();
    }

    let server = MatrixMockServer::new().await;
    let client = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("hodlor"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;

    // Another room gets a live event: it's loaded in the event cache now, while
    // sleeping_room_id is not.
    let room_id = room_id!("!galette:saucisse.bzh");
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_event(
                f.text_msg("bonchourhan").sender(User::Bob).event_id(event_id!("$ev1")),
            ),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (initial, mut room_updates) = room_event_cache.subscribe().await.unwrap();

    let mut initial = Vector::from(initial);
    // Wait for the ev1 event.
    if initial.is_empty() {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                room_updates.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_matches!(diffs[0], VectorDiff::Append { .. });
        diffs[0].clone().apply(&mut initial);
    }
    // The room state now contains one event.
    assert_eq!(initial.len(), 1);
    assert_event_id!(initial[0], "$ev1");

    // Now, clear all the rooms.
    client.event_cache().unwrap().clear_all_rooms().await.unwrap();

    // We should get an update for the live room.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_updates.recv()
    );
    assert_eq!(diffs.len(), 1);
    assert_let!(VectorDiff::Clear = &diffs[0]);

    // The sleeping room should have been cleared too.
    let (maybe_last_chunk, _chunk_id_gen) =
        event_cache_store.load_last_chunk(LinkedChunkId::Room(sleeping_room_id)).await.unwrap();
    assert!(maybe_last_chunk.is_none());
}

#[async_test]
async fn test_forget_room_keeps_other_rooms() {
    let event_cache_store = Arc::new(MemoryStore::new());

    let server = MatrixMockServer::new().await;
    let client = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("hodlor"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;

    // Two rooms, each with one live event, both loaded in the event cache.
    let forgotten_room_id = room_id!("!dodo:saucisse.bzh");
    let kept_room_id = room_id!("!galette:saucisse.bzh");
    let f = EventFactory::new().sender(User::Bob);

    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(forgotten_room_id).add_timeline_event(
                f.text_msg("bye").room(forgotten_room_id).event_id(event_id!("$ev0")),
            ),
        )
        .await;
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(kept_room_id).add_timeline_event(
                f.text_msg("bonchourhan").room(kept_room_id).event_id(event_id!("$ev1")),
            ),
        )
        .await;

    let event_cache = client.event_cache().unwrap();
    let (_forgotten_room_cache, _drop_handles) = event_cache.room(forgotten_room_id).await.unwrap();
    let (kept_room_cache, _drop_handles) = event_cache.room(kept_room_id).await.unwrap();

    let events = kept_room_cache.events().await.unwrap();
    assert_eq!(events.len(), 1);
    assert_event_id!(events[0], "$ev1");

    // Forget one room.
    event_cache.forget_room(forgotten_room_id).await.unwrap();

    // The forgotten room is gone from the store.
    let (maybe_last_chunk, _) =
        event_cache_store.load_last_chunk(LinkedChunkId::Room(forgotten_room_id)).await.unwrap();
    assert!(maybe_last_chunk.is_none());

    // The other room still has its event, in memory and in the store.
    let events = kept_room_cache.events().await.unwrap();
    assert_eq!(events.len(), 1, "the other room's events were cleared from memory");
    assert_event_id!(events[0], "$ev1");

    let (maybe_last_chunk, _) =
        event_cache_store.load_last_chunk(LinkedChunkId::Room(kept_room_id)).await.unwrap();
    assert!(maybe_last_chunk.is_some(), "the other room's events were cleared from the store");
}

/// Get the IDs of the events in a linked chunk, from the store.
async fn event_ids_in_store(
    store: &MemoryStore,
    linked_chunk_id: LinkedChunkId<'_>,
) -> Vec<OwnedEventId> {
    store
        .load_all_chunks(linked_chunk_id)
        .await
        .unwrap()
        .into_iter()
        .flat_map(|chunk| match chunk.content {
            ChunkContent::Items(events) => events,
            ChunkContent::Gap(_) => Vec::new(),
        })
        .map(|event| event.event_id().unwrap().to_owned())
        .collect()
}

#[async_test]
async fn test_remove_events() {
    let event_cache_store = Arc::new(MemoryStore::new());

    let server = MatrixMockServer::new().await;
    let client = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("hodlor"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;

    let room_id = room_id!("!galette:saucisse.bzh");
    let f = EventFactory::new().room(room_id).sender(User::Bob);

    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("hello").event_id(event_id!("$ev0")))
                .add_timeline_event(f.text_msg("world").event_id(event_id!("$ev1")))
                .add_timeline_event(f.text_msg("!").event_id(event_id!("$ev2"))),
        )
        .await;

    // An event saved out-of-band, like a pinned event.
    event_cache_store
        .save_event(room_id, f.text_msg("out-of-band").event_id(event_id!("$oob")).into_event())
        .await
        .unwrap();

    let event_cache = client.event_cache().unwrap();
    let (room_event_cache, _drop_handles) = event_cache.room(room_id).await.unwrap();
    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();
    assert_eq!(events.len(), 3);

    let removed_event_ids = vec![
        event_id!("$ev0").to_owned(),
        event_id!("$ev2").to_owned(),
        event_id!("$oob").to_owned(),
        event_id!("$unknown").to_owned(),
    ];
    event_cache.remove_events(room_id, removed_event_ids.clone()).await.unwrap();

    // The subscriber is notified of the removals.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );
    let mut events = Vector::from(events);
    for diff in diffs {
        diff.apply(&mut events);
    }
    assert_eq!(events.len(), 1);
    assert_event_id!(events[0], "$ev1");
    assert!(room_stream.is_empty());

    // The events are removed in memory…
    let events = room_event_cache.events().await.unwrap();
    assert_eq!(events.len(), 1);
    assert_event_id!(events[0], "$ev1");

    // … and in the store, including the out-of-band one.
    assert_eq!(
        event_ids_in_store(&event_cache_store, LinkedChunkId::Room(room_id)).await,
        vec![event_id!("$ev1").to_owned()]
    );
    for event_id in &removed_event_ids {
        assert!(event_cache_store.find_event(room_id, event_id).await.unwrap().is_none());
    }
}

/// Assert that an event has been redacted locally, by
/// `EventCache::remove_events`.
fn assert_locally_redacted(event: &TimelineEvent) {
    assert!(event.raw().deserialize().unwrap().is_redacted());
    assert_eq!(
        event.raw().get_field::<serde_json::Value>("content").unwrap().unwrap(),
        serde_json::json!({})
    );

    let unsigned = event.raw().get_field::<serde_json::Value>("unsigned").unwrap().unwrap();
    assert_eq!(
        unsigned["redacted_because"]["content"]["reason"],
        "Expired by the room's message retention policy"
    );
}

#[async_test]
async fn test_remove_events_redacts_thread_roots() {
    let event_cache_store = Arc::new(MemoryStore::new());

    let server = MatrixMockServer::new().await;
    let client = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("hodlor"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;

    let room_id = room_id!("!galette:saucisse.bzh");
    let thread_root_id = event_id!("$thread_root");
    let f = EventFactory::new().room(room_id).sender(User::Bob);

    // The thread root is known to be one thanks to its bundled thread summary,
    // whose latest reply is saved in the store.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(
                    f.text_msg("thread root").event_id(thread_root_id).with_bundled_thread_summary(
                        f.text_msg("reply")
                            .in_thread(thread_root_id, thread_root_id)
                            .event_id(event_id!("$reply"))
                            .into_raw(),
                        1,
                        false,
                    ),
                )
                .add_timeline_event(f.text_msg("hello").event_id(event_id!("$ev"))),
        )
        .await;

    let event_cache = client.event_cache().unwrap();
    let (room_event_cache, _drop_handles) = event_cache.room(room_id).await.unwrap();
    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();
    assert_eq!(events.len(), 2);

    event_cache
        .remove_events(room_id, vec![thread_root_id.to_owned(), event_id!("$ev").to_owned()])
        .await
        .unwrap();

    // The subscriber is notified that the event is removed, and that the thread
    // root is redacted.
    let mut events = Vector::from(events);
    while let Ok(update) = room_stream.try_recv() {
        if let RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) =
            update
        {
            for diff in diffs {
                diff.apply(&mut events);
            }
        }
    }
    assert_eq!(events.len(), 1);
    assert_event_id!(events[0], "$thread_root");
    assert_locally_redacted(&events[0]);

    // In memory too…
    let events = room_event_cache.events().await.unwrap();
    assert_eq!(events.len(), 1);
    assert_locally_redacted(&events[0]);

    // … and in the store.
    assert_eq!(
        event_ids_in_store(&event_cache_store, LinkedChunkId::Room(room_id)).await,
        vec![thread_root_id.to_owned()]
    );
    let thread_root = event_cache_store.find_event(room_id, thread_root_id).await.unwrap().unwrap();
    assert_locally_redacted(&thread_root);
    assert!(event_cache_store.find_event(room_id, event_id!("$ev")).await.unwrap().is_none());
}

#[async_test]
async fn test_remove_events_not_loaded_in_memory() {
    let room_id = room_id!("!galette:saucisse.bzh");
    let event_cache_store = Arc::new(MemoryStore::new());

    let thread_root_id = event_id!("$thread_root");
    let first_reply_id = event_id!("$first_reply");
    let second_reply_id = event_id!("$second_reply");

    let f = EventFactory::new().room(room_id).sender(User::Alice);
    let thread_root = f.text_msg("root").event_id(thread_root_id).server_ts(0).into_event();
    let first_reply = f
        .text_msg("first reply")
        .in_thread(thread_root_id, thread_root_id)
        .event_id(first_reply_id)
        .server_ts(1)
        .into_event();
    let second_reply = f
        .text_msg("second reply")
        .in_thread(thread_root_id, first_reply_id)
        .event_id(second_reply_id)
        .server_ts(2)
        .into_event();

    // Feed the store with a room and a thread, which won't be loaded in memory.
    let cid = ChunkIdentifier::new(0);
    for (linked_chunk_id, events) in [
        (
            LinkedChunkId::Room(room_id),
            vec![thread_root.clone(), first_reply.clone(), second_reply.clone()],
        ),
        (LinkedChunkId::Thread(room_id, thread_root_id), vec![first_reply, second_reply]),
    ] {
        event_cache_store
            .handle_linked_chunk_updates(
                linked_chunk_id,
                vec![
                    Update::NewItemsChunk { previous: None, new: cid, next: None },
                    Update::PushItems { at: Position::new(cid, 0), items: events },
                ],
            )
            .await
            .unwrap();
    }

    let mut thread_info =
        event_cache_store.load_thread_info(room_id, thread_root_id, true).await.unwrap().unwrap();
    thread_info.number_of_replies = 2;
    thread_info.latest_event = Some(second_reply_id.to_owned());
    event_cache_store.update_thread_info(room_id, thread_root_id, &thread_info).await.unwrap();

    let server = MatrixMockServer::new().await;
    let client = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("hodlor"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;

    let event_cache = client.event_cache().unwrap();
    event_cache
        .remove_events(room_id, vec![thread_root_id.to_owned(), second_reply_id.to_owned()])
        .await
        .unwrap();

    // The thread root has a thread info: it's kept, but redacted.
    let thread_root = event_cache_store.find_event(room_id, thread_root_id).await.unwrap().unwrap();
    assert_locally_redacted(&thread_root);

    // The reply is removed from the room and from the thread.
    assert_eq!(
        event_ids_in_store(&event_cache_store, LinkedChunkId::Room(room_id)).await,
        vec![thread_root_id.to_owned(), first_reply_id.to_owned()]
    );
    assert_eq!(
        event_ids_in_store(&event_cache_store, LinkedChunkId::Thread(room_id, thread_root_id))
            .await,
        vec![first_reply_id.to_owned()]
    );
    assert!(event_cache_store.find_event(room_id, second_reply_id).await.unwrap().is_none());

    // The thread info is updated.
    let thread_info = event_cache.thread_info(room_id, thread_root_id).await.unwrap().unwrap();
    assert_eq!(thread_info.number_of_replies, 1);
    assert_eq!(thread_info.latest_event.as_deref(), Some(first_reply_id));
}

#[async_test]
async fn test_recreate_room_cache_after_forget() {
    let event_cache_store = Arc::new(MemoryStore::new());

    let server = MatrixMockServer::new().await;
    let client = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("hodlor"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;

    let room_id = room_id!("!dodo:saucisse.bzh");
    let f = EventFactory::new().sender(User::Bob);

    // Sync a room with an event.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("hello").room(room_id).event_id(event_id!("$ev0"))),
        )
        .await;

    let event_cache = client.event_cache().unwrap();

    let (room_cache, _drop_handles) = event_cache.room(room_id).await.unwrap();

    // Verify that the cache contains the event.
    let events = room_cache.events().await.unwrap();
    assert_eq!(events.len(), 1);
    assert_event_id!(events[0], "$ev0");

    // Forget the room.
    event_cache.forget_room(room_id).await.unwrap();

    // The room's event cache should be recreatable.
    let (_room_cache, _drop_handles) = event_cache.room(room_id).await.unwrap();
}

#[async_test]
async fn test_sync_while_back_paginate() {
    let server = MatrixMockServer::new().await;

    let room_id = room_id!("!galette:saucisse.bzh");
    let f = EventFactory::new().room(room_id).sender(user_id!("@ben:saucisse.bzh"));

    // Previous batch of events which will be received via /messages, in reverse
    // chronological order.
    let prev_events = vec![
        f.text_msg("messages3").event_id(event_id!("$messages3")).into_raw_timeline(),
        f.text_msg("messages2").event_id(event_id!("$messages2")).into_raw_timeline(),
        f.text_msg("messages1").event_id(event_id!("$messages1")).into_raw_timeline(),
    ];

    // Batch of events which will be received via /sync, in chronological order.
    let sync_events = [
        f.text_msg("sync1").event_id(event_id!("$sync1")).into_raw_timeline(),
        f.text_msg("sync2").event_id(event_id!("$sync2")).into_raw_timeline(),
        f.text_msg("sync3").event_id(event_id!("$sync3")).into_raw_timeline(),
    ];

    let state_memory_store = matrix_sdk_base::store::MemoryStore::new();
    let store_config = StoreConfig::new(CrossProcessLockConfig::multi_process("le_store"))
        .event_cache_store(Arc::new(MemoryStore::new()))
        .state_store(state_memory_store);

    {
        // First, initialize the sync so the client is aware of the room, in the
        // state store.
        let client = server
            .client_builder()
            .on_builder(|builder| builder.store_config(store_config.clone()))
            .build()
            .await;
        server.sync_joined_room(&client, room_id).await;
    }

    // Then, use a new client that will restore the state from the state store,
    // and with an empty event cache store.
    let client = server
        .client_builder()
        .on_builder(|builder| builder.store_config(store_config))
        .build()
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (initial_events, mut subscriber) = room_event_cache.subscribe().await.unwrap();
    assert!(initial_events.is_empty());

    // Mock /messages in case we use the prev_batch token from sync.
    server
        .mock_room_messages()
        .match_from("token-before-sync-from-sync")
        .ok(RoomMessagesResponseTemplate::default()
            .end_token("token-before-messages")
            .events(prev_events))
        .named("messages")
        .mount()
        .await;
    // Mock /messages in case we use no token.
    server
        .mock_room_messages()
        .ok(RoomMessagesResponseTemplate::default()
            .end_token("token-before-sync-from-messages")
            .events(sync_events.clone().into_iter().rev().collect()))
        .named("messages")
        .mount()
        .await;

    // Spawn back pagination.
    let pagination = room_event_cache.pagination();
    let back_pagination_handle =
        spawn(async move { pagination.run_backwards_once(3).await.unwrap() });

    // Receive a non-limited sync while back pagination is happening.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .set_timeline_prev_batch("token-before-sync-from-sync")
                .add_timeline_bulk(sync_events.into_iter().map(Raw::cast)),
        )
        .await;

    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );
    assert_eq!(diffs.len(), 1);
    assert_let!(VectorDiff::Append { values } = &diffs[0]);

    assert_eq!(values.len(), 3);
    assert_event_matches_msg(&values[0], "sync1");
    assert_event_matches_msg(&values[1], "sync2");
    assert_event_matches_msg(&values[2], "sync3");

    // Back pagination should succeed, and we haven't reached the start.
    let outcome = back_pagination_handle.await.unwrap();
    assert!(outcome.reached_start.not());
    assert_eq!(outcome.events.len(), 3);

    // And the back-paginated events come down from the subscriber too.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            subscriber.recv()
    );
    assert_eq!(diffs.len(), 3);
    assert_let!(VectorDiff::Insert { index: 0, value: _ } = &diffs[0]);
    assert_let!(VectorDiff::Insert { index: 1, value: _ } = &diffs[1]);
    assert_let!(VectorDiff::Insert { index: 2, value: _ } = &diffs[2]);

    assert!(subscriber.is_empty());
}

#[async_test]
async fn test_relations_ordering() {
    let server = MatrixMockServer::new().await;

    let room_id = room_id!("!galette:saucisse.bzh");
    let f = EventFactory::new().room(room_id).sender(User::Alice);

    let target_event_id = event_id!("$1");

    // Start with a prefilled event cache store that includes the target event.
    let ev1 = f.text_msg("bonjour monde").event_id(target_event_id).into_event();

    let event_cache_store = Arc::new(MemoryStore::new());
    event_cache_store
        .handle_linked_chunk_updates(
            LinkedChunkId::Room(room_id),
            vec![
                // An empty items chunk.
                Update::NewItemsChunk { previous: None, new: ChunkIdentifier::new(0), next: None },
                Update::PushItems {
                    at: Position::new(ChunkIdentifier::new(0), 0),
                    items: vec![ev1.clone()],
                },
            ],
        )
        .await
        .unwrap();

    let client = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("hodlor"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;

    server.sync_joined_room(&client, room_id).await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (initial_events, mut listener) = room_event_cache.subscribe().await.unwrap();
    assert_eq!(initial_events.len(), 1);
    assert!(listener.recv().now_or_never().is_none());

    // Sanity check: there are no relations for the target event yet.
    let (_, relations) =
        room_event_cache.find_event_with_relations(target_event_id, None).await.unwrap().unwrap();
    assert!(relations.is_empty());

    let edit2 = event_id!("$edit2");
    let ev2 = f
        .text_msg("* hola mundo")
        .edit(target_event_id, RoomMessageEventContentWithoutRelation::text_plain("hola mundo"))
        .event_id(edit2)
        .into_raw();

    let edit3 = event_id!("$edit3");
    let ev3 = f
        .text_msg("* ciao mondo")
        .edit(target_event_id, RoomMessageEventContentWithoutRelation::text_plain("ciao mondo"))
        .event_id(edit3);

    let edit4 = event_id!("$edit4");
    let ev4 = f
        .text_msg("* hello world")
        .edit(target_event_id, RoomMessageEventContentWithoutRelation::text_plain("hello world"))
        .event_id(edit4);

    // We receive two edit events via sync, as well as a gap; this will shrink
    // the linked chunk.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(ev3)
                .add_timeline_event(ev4)
                .set_timeline_limited()
                .set_timeline_prev_batch("prev_batch"),
        )
        .await;

    // Wait for the listener to tell us we've received something.
    loop {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                listener.recv()
        );
        // We've received the shrink.
        if diffs.iter().any(|diff| matches!(diff, VectorDiff::Clear)) {
            break;
        }
    }

    // At this point, relations are known for the target event.
    let (_, relations) =
        room_event_cache.find_event_with_relations(target_event_id, None).await.unwrap().unwrap();
    assert_eq!(relations.len(), 2);
    // And the edit events are correctly ordered according to their position in
    // the linked chunk.
    assert_eq!(relations[0].event_id().unwrap(), edit3);
    assert_eq!(relations[1].event_id().unwrap(), edit4);

    // Now, we resolve the gap; this returns ev2, another edit.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default().events(vec![ev2.clone()]))
        .named("room/messages")
        .mock_once()
        .mount()
        .await;

    // Run the pagination.
    let outcome = room_event_cache.pagination().run_backwards_once(1).await.unwrap();
    assert!(outcome.reached_start.not());
    assert_eq!(outcome.events.len(), 1);

    {
        // Sanity check: we load the first chunk with the first event, from
        // disk, and reach the start of the timeline.
        let outcome = room_event_cache.pagination().run_backwards_once(1).await.unwrap();
        assert!(outcome.reached_start);
    }

    // Relations are returned accordingly.
    let (_, relations) =
        room_event_cache.find_event_with_relations(target_event_id, None).await.unwrap().unwrap();
    assert_eq!(relations.len(), 3);
    assert_eq!(relations[0].event_id().unwrap(), edit2);
    assert_eq!(relations[1].event_id().unwrap(), edit3);
    assert_eq!(relations[2].event_id().unwrap(), edit4);
}

#[async_test]
async fn test_concurrent_backpagination() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!concurrent:test.com");
    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // Limited sync with a room that has a prev_batch token.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("latest").event_id(event_id!("$1")))
                .set_timeline_prev_batch("prev_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();
    wait_for_initial_events(events, &mut room_stream).await;

    // Mock a single back-pagination response with a delay to allow testing
    // concurrency.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .with_delay(Duration::from_millis(200))
        .ok(RoomMessagesResponseTemplate::default().events(vec![
            f.text_msg("older2").event_id(event_id!("$2")),
            f.text_msg("older1").event_id(event_id!("$3")),
        ]))
        .mock_once() // Important: only mock once to ensure both calls share the same request
        .mount()
        .await;

    // Start two concurrent back-pagination requests.
    let room_pagination = room_event_cache.pagination();

    let (outcome1, outcome2) = tokio::join!(
        room_pagination.run_backwards_once(10),
        room_pagination.run_backwards_once(10),
    );

    // Both should succeed,
    let outcome1 = outcome1.unwrap();
    let outcome2 = outcome2.unwrap();

    // And with the same results.
    assert_eq!(outcome1.events.len(), 2);
    assert_eq!(outcome2.events.len(), 2);

    assert_eq!(outcome1.events[0].event_id().unwrap(), "$2");
    assert_eq!(outcome2.events[0].event_id().unwrap(), "$2");
    assert_eq!(outcome1.events[1].event_id().unwrap(), "$3");
    assert_eq!(outcome2.events[1].event_id().unwrap(), "$3");

    // Both should report we've reached the start of the timeline.
    assert!(outcome1.reached_start);
    assert!(outcome2.reached_start);

    // Wait for the timeline updates to propagate.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            room_stream.recv()
    );

    // Verify the events are only inserted once, though.
    assert_eq!(diffs.len(), 2);
    assert_matches!(&diffs[0], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 0);
        assert_event_matches_msg(event, "older1");
    });
    assert_matches!(&diffs[1], VectorDiff::Insert { index, value: event } => {
        assert_eq!(*index, 1);
        assert_event_matches_msg(event, "older2");
    });

    // Verify that the linked chunk now has all events in correct order.
    let (final_events, _) = room_event_cache.subscribe().await.unwrap();
    assert_eq!(final_events.len(), 3);
    assert_event_matches_msg(&final_events[0], "older1");
    assert_event_matches_msg(&final_events[1], "older2");
    assert_event_matches_msg(&final_events[2], "latest");
}

#[async_test]
async fn test_sequential_backpagination_after_concurrent() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!sequential:test.com");
    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("latest").event_id(event_id!("$1")))
                .set_timeline_prev_batch("first_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();
    wait_for_initial_events(events, &mut room_stream).await;

    // Mock the first back-pagination (concurrent)
    server
        .mock_room_messages()
        .match_from("first_batch")
        .with_delay(Duration::from_millis(100))
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("batch1").event_id(event_id!("$2"))])
            .end_token("second_batch"))
        .mock_once()
        .mount()
        .await;

    // Run concurrent back-pagination
    let pagination = room_event_cache.pagination();
    let (outcome1, outcome2) =
        tokio::join!(pagination.run_backwards_once(10), pagination.run_backwards_once(10),);

    // Both should succeed
    outcome1.unwrap();
    outcome2.unwrap();

    // Wait for the first batch update
    assert_let_timeout!(Ok(RoomEventCacheUpdate::UpdateTimelineEvents(_)) = room_stream.recv());

    // Mock the second back-pagination (sequential)
    server
        .mock_room_messages()
        .match_from("second_batch")
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("batch2").event_id(event_id!("$3"))]))
        .mock_once()
        .mount()
        .await;

    // Now run a sequential back-pagination - this should start a new pagination
    let outcome3 = pagination.run_backwards_once(10).await.unwrap();

    // This should have actual events since it's a new pagination
    assert_eq!(outcome3.events.len(), 1);
    assert_event_matches_msg(&outcome3.events[0], "batch2");

    // Wait for the second batch update
    assert_let_timeout!(Ok(RoomEventCacheUpdate::UpdateTimelineEvents(_)) = room_stream.recv());

    // Verify final timeline state
    let (final_events, _) = room_event_cache.subscribe().await.unwrap();
    assert_eq!(final_events.len(), 3);
    assert_event_matches_msg(&final_events[0], "batch2");
    assert_event_matches_msg(&final_events[1], "batch1");
    assert_event_matches_msg(&final_events[2], "latest");
}

#[async_test]
async fn test_send_queue_does_insert_event_in_the_event_cache() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");
    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    // Inject a first event via the sync so that the Event Cache is _not_ empty,
    // and the Send Queue can insert its event inside the Event Cache.
    let room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("hello").event_id(event_id!("$1"))),
        )
        .await;

    // Give time to the Event Cache to handle the sync.
    sleep(Duration::from_secs(1)).await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    assert_eq!(events.len(), 1);
    assert!(room_stream.is_empty());

    // Send an event in this room with the send queue.
    let event_id_2 = event_id!("$2");
    server.mock_room_state_encryption().plain().mount().await;
    server.mock_room_send().ok(event_id_2).mock_once().mount().await;
    room.send_queue()
        .send(RoomMessageEventContent::text_plain("Hello, World!").into())
        .await
        .unwrap();

    // Tadaaa, the event is inserted in the Event Cache, by-passing the sync.
    assert_matches!(
        room_stream.recv().await,
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) => {
            assert_eq!(diffs.len(), 1);
            // The event is received via the Send Queue!
            assert_let!(VectorDiff::Append { values } = &diffs[0]);
            assert_eq!(values.len(), 1);
            assert_eq!(values[0].event_id(), Some(event_id_2));
        }
    );

    assert!(room_stream.is_empty());
}

#[async_test]
async fn test_send_queue_does_not_insert_event_in_the_event_cache_if_room_is_empty() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");

    let room = server.sync_joined_room(&client, room_id).await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (events, room_stream) = room_event_cache.subscribe().await.unwrap();

    assert!(events.is_empty());
    assert!(room_stream.is_empty());

    // Send an event in this room with the send queue.
    server.mock_room_state_encryption().plain().mount().await;
    server.mock_room_send().ok(event_id!("$1")).mock_once().mount().await;
    room.send_queue()
        .send(RoomMessageEventContent::text_plain("Hello, World!").into())
        .await
        .unwrap();

    // Give time to the Send Queue to send the message.
    sleep(Duration::from_secs(1)).await;

    assert!(room_stream.is_empty());
}

#[async_test]
async fn test_backpaginate_on_a_single_event_inserted_via_send_queue_from_an_empty_room() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room_id = room_id!("!omelette:fromage.fr");
    let f = EventFactory::new().room(room_id).sender(user_id!("@a:b.c"));

    let room = server.sync_joined_room(&client, room_id).await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();
    let (events, room_stream) = room_event_cache.subscribe().await.unwrap();

    assert!(events.is_empty());
    assert!(room_stream.is_empty());

    // Send an event in this room with the send queue (so that it's saved in the
    // event cache store).
    server.mock_room_state_encryption().plain().mount().await;
    server.mock_room_send().ok(event_id!("$1")).mock_once().mount().await;
    room.send_queue()
        .send(RoomMessageEventContent::text_plain("Hello, World!").into())
        .await
        .unwrap();

    // Give time to the Send Queue to send the message.
    sleep(Duration::from_secs(1)).await;

    assert!(room_stream.is_empty());

    // The pagination will return one event.
    server
        .mock_room_messages()
        .ok(RoomMessagesResponseTemplate::default()
            .events(vec![f.text_msg("recette de l'omelette").event_id(event_id!("$2"))])
            .end_token("toktok"))
        .mock_once()
        .mount()
        .await;

    // Then if I backpaginate,
    let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
    let BackPaginationOutcome { reached_start, .. } = outcome;

    // The event cache can't know whether this is the start or not, and it
    // shouldn't assume so.
    assert!(reached_start.not());
}

/// Related issues:
///
/// - https://github.com/matrix-org/matrix-rust-sdk/issues/5896
/// - https://github.com/matrix-org/matrix-rust-sdk/issues/5416
#[async_test]
async fn test_order_tracker_is_reset_when_cross_process_is_dirty() {
    let server = MatrixMockServer::new().await;

    let room_id = room_id!("!r0");
    let event_factory = EventFactory::new().room(room_id).sender(User::Alice);

    let event_id_4 = event_id!("$ev4");
    let event_0 = event_factory.text_msg("foo").event_id(event_id!("$ev0")).into_raw_sync();
    let event_1 = event_factory.text_msg("bar").event_id(event_id!("$ev1")).into_raw_sync();
    let event_2 = event_factory.text_msg("baz").event_id(event_id!("$ev2")).into_raw_sync();
    let event_3 = event_factory.text_msg("qux").event_id(event_id!("$ev3")).into_raw_sync();
    let event_4 = event_factory.text_msg("wat").event_id(event_id_4).into_raw_sync();

    let event_cache_store = Arc::new(MemoryStore::new());

    // Setup two clients from two simulated “processes”.
    let client_a = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("process_a"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;
    let client_b = server
        .client_builder()
        .on_builder(|builder| {
            builder.store_config(
                StoreConfig::new(CrossProcessLockConfig::multi_process("process_b"))
                    .event_cache_store(event_cache_store.clone()),
            )
        })
        .build()
        .await;

    // Little dance to force `process_a` to be dirty:
    //
    // - process A syncs 2 events,
    // - process B syncs a gap + 1 event (to ensure process A won't be able to
    //   retrieve an event if something went wrong): it is dirty, it will
    //   reload, no problem,
    // - process B syncs a gap + 1 event again: it is not dirty, no problem.
    // - process A is syncs 3 events: it is dirty, it will reload, but if the
    //   `OrderTracker` is not reset correctly, it will panic.
    server
        .sync_room(
            &client_a,
            JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![event_0, event_1]),
        )
        .await;

    let (room_event_cache_a, _drop_handles_a) =
        client_a.event_cache().unwrap().room(room_id).await.unwrap();

    server
        .sync_room(
            &client_b,
            JoinedRoomBuilder::new(room_id)
                .set_timeline_limited()
                .set_timeline_prev_batch("prev-batch-token")
                .add_timeline_bulk(vec![event_2.clone()]),
        )
        .await;

    server
        .sync_room(
            &client_b,
            JoinedRoomBuilder::new(room_id)
                .set_timeline_limited()
                .set_timeline_prev_batch("prev-batch-token-2")
                .add_timeline_bulk(vec![event_3.clone()]),
        )
        .await;

    server
        .sync_room(
            &client_a,
            JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![event_2, event_3, event_4]),
        )
        .await;

    // Give time to the `RoomEventCache` to do its business.
    yield_now().await;

    // If the `OrderTracker` didn't panic, process A must be able to fetch
    // `event_4`.
    let events = room_event_cache_a.events().await.unwrap();

    assert!(events.iter().any(|ev| ev.event_id() == Some(event_id_4)));
}
