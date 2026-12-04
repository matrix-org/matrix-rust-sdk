mod read_receipts;

use std::{ops::Not, time::Duration};

use eyeball_im::VectorDiff;
use imbl::Vector;
use matrix_sdk::{
    Client, ThreadingSupport, assert_let_timeout,
    deserialized_responses::TimelineEvent,
    event_cache::{RoomEventCacheUpdate, Subscriber, ThreadEventCacheUpdate, TimelineVectorDiffs},
    sleep::sleep,
    test_utils::{
        assert_event_matches_msg,
        mocks::{MatrixMockServer, RoomMessagesResponseTemplate, RoomRelationsResponseTemplate},
    },
};
use matrix_sdk_test::{JoinedRoomBuilder, User, async_test, event_factory::EventFactory};
use ruma::{
    OwnedEventId, OwnedRoomId, event_id,
    events::{
        AnySyncTimelineEvent, Mentions, relation::RelationType,
        room::message::RoomMessageEventContentWithoutRelation,
    },
    push::{ConditionalPushRule, Ruleset},
    room_id,
    serde::Raw,
    user_id,
};
use strass::assert_let;
use tokio::sync::broadcast;

/// Small helper for backpagination tests, to wait for initial events to
/// stabilize.
async fn wait_for_initial_events(
    mut events: Vec<TimelineEvent>,
    stream: &mut broadcast::Receiver<ThreadEventCacheUpdate>,
) -> Vec<TimelineEvent> {
    if events.is_empty() {
        // Wait for a first update.
        let mut vector = Vector::new();

        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                stream.recv()
        );

        for diff in diffs {
            diff.apply(&mut vector);
        }

        events.extend(vector);

        if stream.is_empty().not() {
            assert_let_timeout!(Ok(ThreadEventCacheUpdate::UpdateSummary(_)) = stream.recv());
        }

        events
    } else {
        events
    }
}

async fn client_with_threading_support(server: &MatrixMockServer) -> Client {
    server
        .client_builder()
        .on_builder(|builder| {
            builder.with_threading_support(ThreadingSupport::Enabled { with_subscriptions: false })
        })
        .build()
        .await
}

#[async_test]
async fn test_thread_contains_its_root_event() {
    let server = MatrixMockServer::new().await;
    let client = client_with_threading_support(&server).await;

    let room_id = room_id!("!galette:saucisse.bzh");

    let event_cache = client.event_cache().unwrap();

    let thread_root_id = event_id!("$thread_root");
    let thread_resp_id = event_id!("$thread_resp");

    // Receive an in-thread event.
    let f = EventFactory::new().room(room_id).sender(User::Alice);
    let _room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_event(
                f.text_msg("that's a good point")
                    .in_thread(thread_root_id, thread_root_id)
                    .event_id(thread_resp_id),
            ),
        )
        .await;

    let (thread_event_cache, _drop_handles) =
        event_cache.thread(room_id, thread_root_id).await.unwrap();
    let (thread_events, mut thread_stream) = thread_event_cache.subscribe().await.unwrap();

    // Sanity check: the event is added to the thread via the sync.
    let mut thread_events = wait_for_initial_events(thread_events, &mut thread_stream).await;
    assert_eq!(thread_events.len(), 1);
    assert_eq!(thread_events.remove(0).event_id(), Some(thread_resp_id));

    // Paginating the thread will return no more events.
    server
        .mock_room_relations()
        .match_target_event(thread_root_id.to_owned())
        .ok(RoomRelationsResponseTemplate::default())
        .mock_once()
        .mount()
        .await;

    // So, technically, since the thread root will be added to the thread
    // itself, the `/room/…/event` endpoint will be hit for the thread root
    // event.
    server
        .mock_room_event()
        .match_event_id()
        .ok(f.text_msg("Thread root").event_id(thread_root_id).into())
        .mock_once()
        .mount()
        .await;

    let outcome = thread_event_cache.pagination().run_backwards_once(42).await.unwrap();
    assert!(outcome.reached_start);

    assert_let_timeout!(
        Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
            thread_stream.recv()
    );
    assert_eq!(diffs.len(), 1);
    assert_let!(VectorDiff::Insert { index: 0, value } = &diffs[0]);
    assert_eq!(value.event_id(), Some(thread_root_id));

    assert!(thread_stream.is_empty());
}

#[async_test]
async fn test_ignored_user_empties_threads() {
    let server = MatrixMockServer::new().await;
    let client = client_with_threading_support(&server).await;

    let event_cache = client.event_cache().unwrap();

    let room_id = room_id!("!omelette:fromage.fr");

    let dexter = user_id!("@dexter:lab.org");
    let ivan = user_id!("@ivan:lab.ch");

    let f = EventFactory::new();

    let thread_root = event_id!("$thread_root");
    let first_reply_event_id = event_id!("$first_reply");
    let second_reply_event_id = event_id!("$second_reply");
    let third_reply_event_id = event_id!("$third_reply");

    // Given a room with a thread, that has two replies.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![
                f.text_msg("hey there")
                    .sender(dexter)
                    .in_thread(thread_root, thread_root)
                    .event_id(first_reply_event_id)
                    .into_raw_sync(),
                f.text_msg("hoy!")
                    .sender(ivan)
                    .in_thread(thread_root, first_reply_event_id)
                    .event_id(second_reply_event_id)
                    .into_raw_sync(),
            ]),
        )
        .await;

    // And we subscribe to the thread,
    let (thread_event_cache, _drop_handles) =
        event_cache.thread(room_id, thread_root).await.unwrap();
    let (events, mut thread_stream) = thread_event_cache.subscribe().await.unwrap();

    // Then, at first, the thread contains the two initial events.
    let events = wait_for_initial_events(events, &mut thread_stream).await;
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

    // We do receive a clear.
    {
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                thread_stream.recv()
        );
        assert_eq!(diffs.len(), 1);
        assert_let!(VectorDiff::Clear = &diffs[0]);

        // The thread summary is cleared too.
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateSummary(thread_summary)) = thread_stream.recv()
        );
        assert_eq!(thread_summary.num_replies, 0);
        assert!(thread_summary.latest_reply.is_none());
    }

    // Receiving new events still works.
    server
        .mock_sync()
        .ok_and_run(&client, |sync_builder| {
            sync_builder.add_joined_room(
                JoinedRoomBuilder::new(room_id).add_timeline_event(
                    f.text_msg("i don't like this dexter")
                        .in_thread(thread_root, second_reply_event_id)
                        .event_id(third_reply_event_id)
                        .sender(ivan),
                ),
            );
        })
        .await;

    // We do receive the new event.
    {
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                thread_stream.recv()
        );
        assert_eq!(diffs.len(), 1);

        assert_let!(VectorDiff::Append { values: events } = &diffs[0]);
        assert_eq!(events.len(), 1);
        assert_event_matches_msg(&events[0], "i don't like this dexter");

        // The thread summary is updated.
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateSummary(summary)) = thread_stream.recv()
        );
        assert_eq!(summary.latest_reply.as_deref(), Some(third_reply_event_id));
        assert_eq!(summary.num_replies, 1);
    }

    // That's all, folks!
    assert!(thread_stream.is_empty());
}

#[async_test]
async fn test_deduplication() {
    let server = MatrixMockServer::new().await;
    let client = client_with_threading_support(&server).await;

    let event_cache = client.event_cache().unwrap();

    let room_id = room_id!("!omelette:fromage.fr");

    let f = EventFactory::new().room(room_id).sender(User::Alice);

    let thread_root = event_id!("$thread_root");
    let first_reply_event_id = event_id!("$first_reply");
    let first_reply = f
        .text_msg("hey there")
        .in_thread(thread_root, thread_root)
        .event_id(first_reply_event_id)
        .into_raw_timeline();
    let second_reply_event_id = event_id!("$second_reply");
    let second_reply = f
        .text_msg("hoy!")
        .in_thread(thread_root, first_reply_event_id)
        .event_id(second_reply_event_id)
        .into_raw_timeline();

    // Given a room with a thread, that has two replies.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_bulk(vec![first_reply.clone().cast(), second_reply.clone().cast()]),
        )
        .await;

    // And we subscribe to the thread,
    let (thread_event_cache, _drop_handles) =
        event_cache.thread(room_id, thread_root).await.unwrap();
    let (events, mut thread_stream) = thread_event_cache.subscribe().await.unwrap();

    // Then, at first, the thread contains the two initial events.
    let events = wait_for_initial_events(events, &mut thread_stream).await;
    assert_eq!(events.len(), 2);
    assert_event_matches_msg(&events[0], "hey there");
    assert_event_matches_msg(&events[1], "hoy!");

    // No updates on the stream.
    assert!(thread_stream.is_empty());

    // We receive a sync with the same tail event.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_bulk(vec![second_reply.clone().cast()]),
        )
        .await;

    // The event has been deduplicated, but the thread summary has been
    // recomputed anyway. Let's check the update.
    assert_let_timeout!(Ok(ThreadEventCacheUpdate::UpdateSummary(summary)) = thread_stream.recv());
    assert_eq!(summary.num_replies, 2);
    assert_eq!(summary.latest_reply.as_deref(), Some(second_reply_event_id));

    // That's it.
    assert!(thread_stream.is_empty());

    // If I backpaginate in that thread, and the pagination only returns events
    // I already knew about, the stream is still empty.
    server
        .mock_room_relations()
        .match_target_event(thread_root.to_owned())
        .ok(RoomRelationsResponseTemplate::default()
            .events(vec![first_reply, second_reply])
            .next_batch("next_batch"))
        .mock_once()
        .mount()
        .await;

    thread_event_cache.pagination().run_backwards_once(42).await.unwrap();

    // The events were already known, so the stream is still empty.
    assert!(thread_stream.is_empty());
}

struct ThreadSubscriptionTestSetup {
    server: MatrixMockServer,
    client: Client,
    factory: EventFactory,
    room_id: OwnedRoomId,
    subscriber: Subscriber<RoomEventCacheUpdate>,
    /// 3 events: 1 non-mention, 1 mention, and another non-mention.
    events: Vec<Raw<AnySyncTimelineEvent>>,
    mention_event_id: OwnedEventId,
    thread_root: OwnedEventId,
}

/// Create a new setup for a thread subscription test, with enough data so that
/// a push context can be created.
///
/// The setup uses custom push rules, to trigger notifications only on mentions.
///
/// The setup includes 3 events (1 non-mention, 1 mention, and another
/// non-mention) in the same thread, for easy testing of automated
/// subscriptions.
///
/// Note that no events are synced yet. The thread root event is not returned,
/// only its ID.
async fn thread_subscription_test_setup() -> ThreadSubscriptionTestSetup {
    let server = MatrixMockServer::new().await;

    // Make sure to advertise support for thread subscriptions.
    server.mock_versions().with_thread_subscriptions().ok().mount().await;

    let thread_root = event_id!("$thread_root");

    // Assuming a client that's interested in thread subscriptions,
    let client = server
        .client_builder()
        .no_server_versions()
        .on_builder(|builder| {
            builder.with_threading_support(ThreadingSupport::Enabled { with_subscriptions: true })
        })
        .build()
        .await;

    let room_id = room_id!("!omelette:fromage.fr");

    server.sync_joined_room(&client, room_id).await;

    let (room_event_cache, _drop_handles) =
        client.event_cache().unwrap().room(room_id).await.unwrap();

    let (initial_events, mut subscriber) = room_event_cache.subscribe().await.unwrap();
    assert!(initial_events.is_empty());
    assert!(subscriber.is_empty());

    // Provide a dummy sync with the room's member profile of the current user,
    // so the push context can be created.
    let own_user_id = client.user_id().unwrap();
    let f = EventFactory::new().room(room_id).sender(User::Alice);
    let member = f.member(own_user_id).sender(own_user_id);

    // Override push rules so that only an intentional mention causes a
    // notification.
    let mut push_rules = Ruleset::default();
    push_rules.override_.insert(ConditionalPushRule::is_user_mention(own_user_id));

    server
        .mock_sync()
        .ok_and_run(&client, |sync_builder| {
            sync_builder.add_joined_room(JoinedRoomBuilder::new(room_id).add_state_event(member));
            sync_builder.add_global_account_data(f.push_rules(push_rules));
        })
        .await;

    // Wait for the initial sync processing to complete; it will trigger a
    // member update, at the very least.
    assert_let_timeout!(Ok(RoomEventCacheUpdate::UpdateMembers { .. }) = subscriber.recv());

    let first_reply_event_id = event_id!("$first_reply");
    let first_reply = f
        .text_msg("hey there")
        .in_thread(thread_root, thread_root)
        .event_id(first_reply_event_id)
        .into();

    let second_reply_event_id = event_id!("$second_reply");
    let second_reply = f
        .text_msg("hoy test user!")
        .mentions(Mentions::with_user_ids([own_user_id.to_owned()]))
        .in_thread(thread_root, first_reply_event_id)
        .event_id(second_reply_event_id)
        .into();

    let third_reply_event_id = event_id!("$third_reply");
    let third_reply = f
        .text_msg("ciao!")
        .in_thread(thread_root, second_reply_event_id)
        .event_id(third_reply_event_id)
        .into();

    ThreadSubscriptionTestSetup {
        server,
        client,
        factory: f,
        subscriber,
        events: vec![first_reply, second_reply, third_reply],
        mention_event_id: second_reply_event_id.to_owned(),
        thread_root: thread_root.to_owned(),
        room_id: room_id.to_owned(),
    }
}

#[async_test]
async fn test_auto_subscribe_thread_via_sync() {
    let mut s = thread_subscription_test_setup().await;

    // (The endpoint will be called for the current thread, and with an
    // automatic subscription up to the given event ID.)
    s.server
        .mock_room_put_thread_subscription()
        .match_automatic_event_id(&s.mention_event_id)
        .match_thread_id(s.thread_root.to_owned())
        .ok()
        .mock_once()
        .mount()
        .await;

    let mut thread_subscriber_updates =
        s.client.event_cache().unwrap().subscribe_thread_subscriber_updates();

    // When I receive 3 events (1 non mention, 1 mention, then 1 non mention
    // again), from sync, I'll get subscribed to the thread because of the
    // second event.
    s.server
        .sync_room(&s.client, JoinedRoomBuilder::new(&s.room_id).add_timeline_bulk(s.events))
        .await;

    // Let the event cache process the update.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
            s.subscriber.recv()
    );
    assert_let_timeout!(Ok(()) = thread_subscriber_updates.recv());

    // The actual check is the `mock_once` call above!
}

#[async_test]
async fn test_dont_auto_subscribe_on_already_subscribed_thread() {
    let mut s = thread_subscription_test_setup().await;

    // Given a thread I'm already subscribed to,
    s.server
        .mock_room_get_thread_subscription()
        .match_thread_id(s.thread_root.to_owned())
        .ok(false)
        .mock_once()
        .mount()
        .await;

    // The PUT endpoint (to subscribe to the thread) shouldn't be called…
    s.server.mock_room_put_thread_subscription().ok().expect(0).mount().await;

    // …when I receive a new in-thread mention for this thread.
    s.server
        .sync_room(&s.client, JoinedRoomBuilder::new(&s.room_id).add_timeline_bulk(s.events))
        .await;

    // Let the event cache process the update.
    assert_let_timeout!(
        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
            s.subscriber.recv()
    );

    // Let a bit of time for the background thread subscriber task to process
    // the update.
    sleep(Duration::from_millis(200)).await;

    // The actual check is the `expect` call above!
}

#[async_test]
async fn test_auto_subscribe_on_thread_paginate() {
    // In this scenario, we're back-paginating a thread and making sure that the
    // back-paginated events do cause a subscription.

    let s = thread_subscription_test_setup().await;

    let event_cache = s.client.event_cache().unwrap();

    let mut thread_subscriber_updates = event_cache.subscribe_thread_subscriber_updates();

    let thread_root_id = &s.thread_root;
    let thread_resp_id = event_id!("$thread_resp");

    // Receive an in-thread event.
    s.server
        .sync_room(
            &s.client,
            JoinedRoomBuilder::new(&s.room_id).add_timeline_event(
                s.factory
                    .text_msg("that's a good point")
                    .in_thread(thread_root_id, thread_root_id)
                    .event_id(thread_resp_id),
            ),
        )
        .await;

    let (thread_event_cache, _drop_handles) =
        event_cache.thread(&s.room_id, thread_root_id).await.unwrap();

    let (thread_events, mut thread_stream) = thread_event_cache.subscribe().await.unwrap();

    // Sanity check: the sync event is added to the thread.
    let mut thread_events = wait_for_initial_events(thread_events, &mut thread_stream).await;
    assert_eq!(thread_events.len(), 1);
    assert_eq!(thread_events.remove(0).event_id(), Some(thread_resp_id));

    assert!(thread_subscriber_updates.is_empty());

    // It's possible to paginate the thread, and this will push the thread root
    // because there's no prev-batch token.
    let reversed_events = s.events.into_iter().rev().map(Raw::cast_unchecked).collect();
    s.server
        .mock_room_relations()
        .match_target_event(thread_root_id.to_owned())
        .ok(RoomRelationsResponseTemplate::default().events(reversed_events))
        .mock_once()
        .mount()
        .await;

    s.server
        .mock_room_event()
        .match_event_id()
        .ok(s.factory.text_msg("Thread root").event_id(thread_root_id).into())
        .mock_once()
        .mount()
        .await;

    // (The endpoint will be called for the current thread, and with an
    // automatic subscription up to the given event ID.)
    s.server
        .mock_room_put_thread_subscription()
        .match_automatic_event_id(&s.mention_event_id)
        .match_thread_id(s.thread_root.to_owned())
        .ok()
        .mock_once()
        .mount()
        .await;

    let outcome = thread_event_cache.pagination().run_backwards_once(42).await.unwrap();
    assert!(outcome.reached_start);

    // Let the event cache process the update.
    assert_let_timeout!(
        Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
            thread_stream.recv()
    );
    assert_let_timeout!(Ok(()) = thread_subscriber_updates.recv());
    assert!(thread_subscriber_updates.is_empty());
}

#[async_test]
async fn test_auto_subscribe_on_thread_paginate_root_event() {
    // In this scenario, the root of a thread is the event that would cause the
    // subscription.

    let s = thread_subscription_test_setup().await;

    let event_cache = s.client.event_cache().unwrap();

    let mut thread_subscriber_updates = event_cache.subscribe_thread_subscriber_updates();

    let thread_root_id = &s.thread_root;
    let thread_resp_id = event_id!("$thread_resp");

    // Receive an in-thread event.
    s.server
        .sync_room(
            &s.client,
            JoinedRoomBuilder::new(&s.room_id).add_timeline_event(
                s.factory
                    .text_msg("that's a good point")
                    .in_thread(thread_root_id, thread_root_id)
                    .event_id(thread_resp_id),
            ),
        )
        .await;

    let (thread_event_cache, _drop_handles) =
        event_cache.thread(&s.room_id, thread_root_id).await.unwrap();

    let (thread_events, mut thread_stream) = thread_event_cache.subscribe().await.unwrap();

    // Sanity check: the sync event is added to the thread.
    let mut thread_events = wait_for_initial_events(thread_events, &mut thread_stream).await;
    assert_eq!(thread_events.len(), 1);
    assert_eq!(thread_events.remove(0).event_id(), Some(thread_resp_id));

    assert!(thread_subscriber_updates.is_empty());

    // It's possible to paginate the thread, and this will push the thread root
    // because there's no prev-batch token.
    s.server
        .mock_room_relations()
        .match_target_event(thread_root_id.to_owned())
        .ok(RoomRelationsResponseTemplate::default())
        .mock_once()
        .mount()
        .await;

    s.server
        .mock_room_event()
        .match_event_id()
        .ok(s
            .factory
            .text_msg("da r00t")
            .event_id(thread_root_id)
            .mentions(Mentions::with_user_ids(s.client.user_id().map(ToOwned::to_owned)))
            .into())
        .mock_once()
        .mount()
        .await;

    // (The endpoint will be called for the current thread, and with an
    // automatic subscription up to the given event ID.)
    s.server
        .mock_room_put_thread_subscription()
        .match_automatic_event_id(thread_root_id)
        .match_thread_id(thread_root_id.to_owned())
        .ok()
        .mock_once()
        .mount()
        .await;

    let outcome = thread_event_cache.pagination().run_backwards_once(42).await.unwrap();
    assert!(outcome.reached_start);

    // Let the event cache process the update.
    assert_let_timeout!(
        Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
            thread_stream.recv()
    );
    assert_let_timeout!(Ok(()) = thread_subscriber_updates.recv());
}

#[async_test]
async fn test_redact_touches_threads() {
    // We start with a thread with some replies, then receive redactions for
    // those replies over sync. We observe that the thread linked chunks are
    // correctly updated, as well as the thread summary on the thread root
    // event.

    let s = thread_subscription_test_setup().await;
    let f = s.factory;

    let event_cache = s.client.event_cache().unwrap();

    let thread_root_id = s.thread_root;
    let thread_resp1 = s.events[0].get_field::<OwnedEventId>("event_id").unwrap().unwrap();
    let thread_resp2 = s.events[1].get_field::<OwnedEventId>("event_id").unwrap().unwrap();

    s.server.sync_joined_room(&s.client, &s.room_id).await;

    let (room_event_cache, _drop_handles) = event_cache.room(&s.room_id).await.unwrap();
    let (thread_event_cache, _drop_handles) =
        event_cache.thread(&s.room_id, &thread_root_id).await.unwrap();

    let (room_events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    let (thread_events, mut thread_stream) = thread_event_cache.subscribe().await.unwrap();

    assert!(room_events.is_empty());
    assert!(thread_events.is_empty());

    // Receive a thread root, and a threaded reply.
    s.server
        .sync_room(
            &s.client,
            JoinedRoomBuilder::new(&s.room_id)
                .add_timeline_event(f.text_msg("da r00t").event_id(&thread_root_id))
                .add_timeline_event(s.events[0].clone())
                .add_timeline_event(s.events[1].clone()),
        )
        .await;

    // Sanity check: both events are present in the thread, and the thread
    // summary is correct.
    {
        // Events are present in the thread.
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                thread_stream.recv()
        );
        assert_eq!(diffs.len(), 1);

        assert_let!(VectorDiff::Append { values: thread_events } = &diffs[0]);
        assert_eq!(thread_events.len(), 3);
        assert_eq!(thread_events[0].event_id(), Some(thread_root_id.as_ref()));
        assert_eq!(thread_events[1].event_id(), Some(thread_resp1.as_ref()));
        assert_eq!(thread_events[2].event_id(), Some(thread_resp2.as_ref()));

        // Update about the thread summary inside the thread.
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateSummary(summary)) = thread_stream.recv()
        );
        assert_eq!(summary.latest_reply.as_ref(), Some(&thread_resp2));
        assert_eq!(summary.num_replies, 2);

        // Events are present in the room.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                room_stream.recv()
        );
        assert_eq!(diffs.len(), 1);

        assert_let!(VectorDiff::Append { values: room_events } = &diffs[0]);
        assert_eq!(room_events.len(), 3);
        assert_eq!(room_events[0].event_id(), Some(thread_root_id.as_ref()));
        assert_eq!(room_events[1].event_id(), Some(thread_resp1.as_ref()));
        assert_eq!(room_events[2].event_id(), Some(thread_resp2.as_ref()));

        // Update about the thread summary inside the room.
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateThreadSummary { thread_root, thread_summary }) =
                room_stream.recv()
        );
        assert_eq!(thread_root, thread_root_id);
        assert_eq!(thread_summary.latest_reply.as_ref(), Some(&thread_resp2));
        assert_eq!(thread_summary.num_replies, 2);

        // That's it.
        assert!(thread_stream.is_empty());
        assert!(room_stream.is_empty());
    }

    // A redaction for the first reply comes through sync.
    let thread_resp1_redaction = event_id!("$redact_thread_resp1");
    s.server
        .sync_room(
            &s.client,
            JoinedRoomBuilder::new(&s.room_id)
                .add_timeline_event(f.redaction(&thread_resp1).event_id(thread_resp1_redaction)),
        )
        .await;

    // The redaction affects the thread cache:
    //
    // - the redaction event is added to the “timeline”,
    // - the redaction's target is, well, redacted.
    {
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                thread_stream.recv()
        );
        assert_eq!(diffs.len(), 2);

        // The redaction event is appended to the thread cache.
        assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
        assert_eq!(new_events.len(), 1);
        assert_eq!(new_events[0].event_id(), Some(thread_resp1_redaction));

        // The thread event is redacted.
        assert_let!(VectorDiff::Set { index: 1, value: new_event } = &diffs[1]);
        assert_eq!(new_event.event_id(), Some(thread_resp1.as_ref()));
        let deserialized = new_event.raw().deserialize().unwrap();
        assert!(deserialized.is_redacted());

        // Update about the thread summary inside the thread.
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateSummary(summary)) = thread_stream.recv()
        );
        // Unchanged.
        assert_eq!(summary.latest_reply.as_ref(), Some(&thread_resp2));
        // One less reply!
        assert_eq!(summary.num_replies, 1);

        // That's it!
        assert!(thread_stream.is_empty());
    }

    // The redaction affects the room cache too:
    //
    // - the redaction event is added to the “timeline”,
    // - the redaction's target is, well, redacted,
    // - the thread summary is updated correctly.
    {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                room_stream.recv()
        );
        assert_eq!(diffs.len(), 2);

        // The redaction event is appended to the room cache.
        {
            assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
            assert_eq!(new_events.len(), 1);
            assert_eq!(new_events[0].event_id(), Some(thread_resp1_redaction));
        }

        // The room event is redacted.
        {
            assert_let!(VectorDiff::Set { index: 1, value: new_event } = &diffs[1]);
            assert_eq!(new_event.event_id(), Some(thread_resp1.as_ref()));
            let deserialized = new_event.raw().deserialize().unwrap();
            assert!(deserialized.is_redacted());
        }

        // The thread summary is updated inside the room.
        {
            assert_let_timeout!(
                Ok(RoomEventCacheUpdate::UpdateThreadSummary { thread_root, thread_summary }) =
                    room_stream.recv()
            );
            assert_eq!(thread_root, thread_root_id);
            assert_eq!(thread_summary.latest_reply.as_ref(), Some(&thread_resp2));
            assert_eq!(thread_summary.num_replies, 1);
        }

        assert!(room_stream.is_empty());
    }

    // A redaction for the second (and last) reply comes through sync.
    let thread_resp2_redaction = event_id!("$redact_thread_resp2");
    s.server
        .sync_room(
            &s.client,
            JoinedRoomBuilder::new(&s.room_id)
                .add_timeline_event(f.redaction(&thread_resp2).event_id(thread_resp2_redaction)),
        )
        .await;

    // The redaction affects the thread cache:
    //
    // - the redaction event is added to the “timeline”,
    // - the redaction's target is, well, redacted.
    {
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                thread_stream.recv()
        );
        assert_eq!(diffs.len(), 2);

        // The redaction event is appended to the thread cache.
        assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
        assert_eq!(new_events.len(), 1);
        assert_eq!(new_events[0].event_id(), Some(thread_resp2_redaction));

        // The thread event is redacted.
        assert_let!(VectorDiff::Set { index: 2, value: new_event } = &diffs[1]);
        assert_eq!(new_event.event_id(), Some(thread_resp2.as_ref()));
        let deserialized = new_event.raw().deserialize().unwrap();
        assert!(deserialized.is_redacted());

        // Update about the thread summary inside the thread.
        // No more replies, so it's an empty summary!
        assert_let_timeout!(
            Ok(ThreadEventCacheUpdate::UpdateSummary(thread_summary)) = thread_stream.recv()
        );
        assert_eq!(thread_summary.num_replies, 0);
        assert!(thread_summary.latest_reply.is_none());

        // That's it!
        assert!(thread_stream.is_empty());
    }

    // The redaction affects the room cache too:
    //
    // - the redaction event is added to the “timeline”,
    // - the redaction's target is, well, redacted,
    // - the thread summary is removed from the thread root.
    {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                room_stream.recv()
        );
        assert_eq!(diffs.len(), 2);

        // The redaction event is appended to the room cache.
        {
            assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
            assert_eq!(new_events.len(), 1);
            assert_eq!(new_events[0].event_id(), Some(thread_resp2_redaction));
        }

        // The room event is redacted.
        {
            assert_let!(VectorDiff::Set { index: 2, value: new_event } = &diffs[1]);
            assert_eq!(new_event.event_id(), Some(thread_resp2.as_ref()));
            let deserialized = new_event.raw().deserialize().unwrap();
            assert!(deserialized.is_redacted());
        }

        // The thread summary is removed inside the room.
        {
            assert_let_timeout!(
                Ok(RoomEventCacheUpdate::UpdateThreadSummary { thread_root, thread_summary }) =
                    room_stream.recv()
            );
            assert_eq!(thread_root, thread_root_id);
            assert_eq!(thread_summary.num_replies, 0);
            assert!(thread_summary.latest_reply.is_none());
        }

        assert!(room_stream.is_empty());
    }
}

#[async_test]
async fn test_edits_touches_threads() {
    // We start with a thread with some replies, then receive an edit and an
    // invalid edit for the replies over sync. We observe that valid edits
    // update the thread linked chunks as well as the thread summary on the
    // thread root event. Invalid ones don't update the state.

    let s = thread_subscription_test_setup().await;
    let f = s.factory;

    let event_cache = s.client.event_cache().unwrap();

    let thread_root_id = s.thread_root;

    s.server.sync_joined_room(&s.client, &s.room_id).await;

    let (room_event_cache, _drop_handles) = event_cache.room(&s.room_id).await.unwrap();
    let (thread_event_cache, _drop_handles) =
        event_cache.thread(&s.room_id, &thread_root_id).await.unwrap();

    let (thread_events, mut thread_stream) = thread_event_cache.subscribe().await.unwrap();

    // Receive a thread root, and a threaded reply.
    s.server
        .sync_room(
            &s.client,
            JoinedRoomBuilder::new(&s.room_id)
                .add_timeline_event(f.text_msg("Talking to myself.").event_id(&thread_root_id))
                .add_timeline_event(s.events[0].clone())
                .add_timeline_event(s.events[1].clone()),
        )
        .await;

    wait_for_initial_events(thread_events, &mut thread_stream).await;

    let (room_events, mut room_stream) = room_event_cache.subscribe().await.unwrap();

    assert!(room_stream.is_empty());

    // The last event in the thread is edited.
    let first_edit = event_id!("$foo");
    s.server
        .sync_room(
            &s.client,
            JoinedRoomBuilder::new(&s.room_id).add_timeline_event(
                f.text_msg("Nobody speaks English anymore.").event_id(first_edit).edit(
                    room_events[2].event_id().unwrap(),
                    RoomMessageEventContentWithoutRelation::text_plain("edited text"),
                ),
            ),
        )
        .await;

    // Check the room updates.
    {
        // First update.
        {
            assert_let_timeout!(
                Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                    room_stream.recv()
            );
            assert_eq!(diffs.len(), 1);

            // Oh, an edit event.
            assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
            assert_eq!(new_events.len(), 1);
            assert_eq!(new_events[0].event_id(), Some(first_edit));
        }

        // Second update: the thread summary in `ThreadInfo` is updated.
        {
            assert_let_timeout!(
                Ok(RoomEventCacheUpdate::UpdateThreadSummary { thread_root, thread_summary }) =
                    room_stream.recv()
            );

            assert_eq!(thread_root, thread_root_id);
            assert_eq!(thread_summary.latest_reply.as_deref(), Some(first_edit));
            assert_eq!(thread_summary.num_replies, 2);
        }

        // That's it.
        assert!(room_stream.is_empty());
    }

    // Check the thread updates.
    {
        // First update.
        {
            assert_let_timeout!(
                Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                    diffs,
                    ..
                })) = thread_stream.recv()
            );
            assert_eq!(diffs.len(), 1);

            // Oh, an edit event.
            assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
            assert_eq!(new_events.len(), 1);
            assert_eq!(new_events[0].event_id(), Some(first_edit));

            // The thread summary is updated too.
            assert_let_timeout!(
                Ok(ThreadEventCacheUpdate::UpdateSummary(summary)) = thread_stream.recv()
            );
            assert_eq!(summary.latest_reply.as_deref(), Some(first_edit));
            assert_eq!(summary.num_replies, 2);
        }

        // That's it.
        assert!(thread_stream.is_empty());
    }

    // The event before the last event is edited.
    let second_edit = event_id!("$bar");
    s.server
        .sync_room(
            &s.client,
            JoinedRoomBuilder::new(&s.room_id).add_timeline_event(
                f.text_msg("Nobody speaks english anymore.").event_id(second_edit).edit(
                    room_events[1].event_id().unwrap(),
                    RoomMessageEventContentWithoutRelation::text_plain("edited text"),
                ),
            ),
        )
        .await;

    // Check the room updates.
    {
        // First update.
        {
            assert_let_timeout!(
                Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. })) =
                    room_stream.recv()
            );
            assert_eq!(diffs.len(), 1);

            // Oh, an edit event.
            assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
            assert_eq!(new_events.len(), 1);
            assert_eq!(new_events[0].event_id(), Some(second_edit));
        }

        // Second update: the thread summary in `ThreadInfo` is updated.
        {
            assert_let_timeout!(
                Ok(RoomEventCacheUpdate::UpdateThreadSummary { thread_root, thread_summary }) =
                    room_stream.recv()
            );

            // The thread summary is updated but… to the same value! It is
            // always updated as soon as an update happens in the cache.
            assert_eq!(thread_root, thread_root_id);
            assert_eq!(thread_summary.latest_reply.as_deref(), Some(first_edit));
            assert_eq!(thread_summary.num_replies, 2);
        }

        // That's it.
        assert!(room_stream.is_empty());
    }

    // Check the thread updates.
    {
        // First update.
        {
            assert_let_timeout!(
                Ok(ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs {
                    diffs,
                    ..
                })) = thread_stream.recv()
            );
            assert_eq!(diffs.len(), 1);

            // Oh, an edit event.
            assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
            assert_eq!(new_events.len(), 1);
            assert_eq!(new_events[0].event_id(), Some(second_edit));

            // The thread summary is updated too… to the same value.
            assert_let_timeout!(
                Ok(ThreadEventCacheUpdate::UpdateSummary(summary)) = thread_stream.recv()
            );
            assert_eq!(summary.latest_reply.as_deref(), Some(first_edit));
            assert_eq!(summary.num_replies, 2);
        }

        // That's it.
        assert!(thread_stream.is_empty());
    }

    let thread_info = event_cache.thread_info(&s.room_id, &thread_root_id).await.unwrap().unwrap();

    // The latest reply should still be our first edit, not the second one.
    assert_eq!(thread_info.latest_event.as_deref(), Some(first_edit));
}

#[async_test]
async fn test_reaction_on_thread_root_reaches_thread_timeline() {
    // A reaction to the thread root received over sync must reach the thread,
    // so a thread timeline displays it, like the room timeline does.

    let server = MatrixMockServer::new().await;
    let client = client_with_threading_support(&server).await;

    let room_id = room_id!("!galette:saucisse.bzh");
    let thread_root_id = event_id!("$thread_root");
    let thread_resp_id = event_id!("$thread_resp");
    let reaction_id = event_id!("$reaction");

    let event_cache = client.event_cache().unwrap();
    server.sync_joined_room(&client, room_id).await;

    let (thread_event_cache, _drop_handles) =
        event_cache.thread(room_id, thread_root_id).await.unwrap();
    let (thread_events, mut thread_stream) = thread_event_cache.subscribe().await.unwrap();

    // Receive the thread root and a threaded reply.
    let f = EventFactory::new().room(room_id).sender(User::Alice);
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("Thread root").event_id(thread_root_id))
                .add_timeline_event(
                    f.text_msg("Thread reply")
                        .in_thread(thread_root_id, thread_root_id)
                        .event_id(thread_resp_id),
                ),
        )
        .await;

    let thread_events = wait_for_initial_events(thread_events, &mut thread_stream).await;
    assert_eq!(thread_events.len(), 2);

    // Someone reacts to the thread root.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_timeline_event(
                f.reaction(thread_root_id, "🦀").sender(User::Bob).event_id(reaction_id),
            ),
        )
        .await;

    // The thread receives the reaction.
    assert_let_timeout!(Duration::from_millis(100), Ok(update) = thread_stream.recv());
    let ThreadEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { diffs, .. }) = update
    else {
        panic!("the reaction on the thread root didn't reach the thread");
    };
    assert_eq!(diffs.len(), 1);
    assert_let!(VectorDiff::Append { values: new_events } = &diffs[0]);
    assert_eq!(new_events.len(), 1);
    assert_eq!(new_events[0].event_id(), Some(reaction_id));
}

#[async_test]
async fn test_thread_summary_counts_replies_loaded_by_room_pagination() {
    // A sync with a gap brings only the latest reply of a thread. The older
    // replies, and the thread root, are loaded later by paginating the room
    // backwards. The number of replies must then include them.

    let server = MatrixMockServer::new().await;
    let client = client_with_threading_support(&server).await;

    let room_id = room_id!("!galette:saucisse.bzh");
    let thread_root_id = event_id!("$thread_root");
    let thread_resp1_id = event_id!("$thread_resp1");
    let thread_resp2_id = event_id!("$thread_resp2");
    let thread_resp3_id = event_id!("$thread_resp3");

    let event_cache = client.event_cache().unwrap();
    server.sync_joined_room(&client, room_id).await;

    let (room_event_cache, _drop_handles) = event_cache.room(room_id).await.unwrap();
    let (room_events, mut room_stream) = room_event_cache.subscribe().await.unwrap();
    assert!(room_events.is_empty());

    // Receive the third reply only: the previous events are behind a gap.
    let f = EventFactory::new().room(room_id).sender(User::Alice);
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(
                    f.text_msg("Third reply")
                        .in_thread(thread_root_id, thread_resp2_id)
                        .event_id(thread_resp3_id),
                )
                .set_timeline_prev_batch("prev_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    // Sanity check: a single reply is known so far.
    {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
                room_stream.recv()
        );
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateThreadSummary { thread_root, thread_summary }) =
                room_stream.recv()
        );
        assert_eq!(thread_root, thread_root_id);
        assert_eq!(thread_summary.latest_reply.as_deref(), Some(thread_resp3_id));
        assert_eq!(thread_summary.num_replies, 1);
    }

    // Paginate the room backwards: the gap is filled with the two other
    // replies and the thread root.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default().events(vec![
            f.text_msg("Second reply")
                .in_thread(thread_root_id, thread_resp1_id)
                .event_id(thread_resp2_id),
            f.text_msg("First reply")
                .in_thread(thread_root_id, thread_root_id)
                .event_id(thread_resp1_id),
            f.text_msg("Thread root").event_id(thread_root_id),
        ]))
        .mock_once()
        .mount()
        .await;

    let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
    assert_eq!(outcome.events.len(), 3);

    // The room cache broadcasts the events, then the updated summary.
    {
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(TimelineVectorDiffs { .. })) =
                room_stream.recv()
        );
        assert_let_timeout!(
            Ok(RoomEventCacheUpdate::UpdateThreadSummary { thread_root, thread_summary }) =
                room_stream.recv()
        );
        assert_eq!(thread_root, thread_root_id);
        assert_eq!(thread_summary.latest_reply.as_deref(), Some(thread_resp3_id));
        assert_eq!(thread_summary.num_replies, 3);
    }

    // The three replies are known now.
    let (_thread_root, replies) = room_event_cache
        .find_event_with_relations(thread_root_id, Some(vec![RelationType::Thread]))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replies.len(), 3);

    // So the thread has three replies, and the latest one is unchanged.
    let thread_info = event_cache.thread_info(room_id, thread_root_id).await.unwrap().unwrap();
    assert_eq!(thread_info.latest_event.as_deref(), Some(thread_resp3_id));
    assert_eq!(thread_info.number_of_replies, 3);
}

#[async_test]
async fn test_room_pagination_does_not_count_replies_of_an_unknown_thread() {
    // A back-pagination of the room loads a reply of a thread the event cache
    // has never seen. It must not start counting the replies: the summary
    // bundled with the thread root knows more than this single reply.

    let server = MatrixMockServer::new().await;
    let client = client_with_threading_support(&server).await;

    let room_id = room_id!("!galette:saucisse.bzh");
    let thread_root_id = event_id!("$thread_root");
    let thread_resp_id = event_id!("$thread_resp");

    let event_cache = client.event_cache().unwrap();

    // Receive an event which isn't part of the thread, after a gap.
    let f = EventFactory::new().room(room_id).sender(User::Alice);
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("Hello").event_id(event_id!("$hello")))
                .set_timeline_prev_batch("prev_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _drop_handles) = event_cache.room(room_id).await.unwrap();

    // Paginate the room backwards: the gap is filled with a reply of the
    // thread.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default().events(vec![
            f.text_msg("Thread reply")
                .in_thread(thread_root_id, thread_root_id)
                .event_id(thread_resp_id),
        ]))
        .mock_once()
        .mount()
        .await;

    let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
    assert_eq!(outcome.events.len(), 1);

    // The summaries are updated in the background: wait a bit, to make sure
    // nothing happens.
    sleep(Duration::from_millis(200)).await;

    assert!(event_cache.thread_info(room_id, thread_root_id).await.unwrap().is_none());
}

#[async_test]
async fn test_room_pagination_does_not_count_replies_of_a_thread_without_summary() {
    // A thread cache exists, but it has never seen an event: the thread has no
    // summary. A back-pagination of the room loads a reply of this thread. It
    // must not start counting the replies either: the count would come with
    // no latest reply.

    let server = MatrixMockServer::new().await;
    let client = client_with_threading_support(&server).await;

    let room_id = room_id!("!galette:saucisse.bzh");
    let thread_root_id = event_id!("$thread_root");
    let thread_resp_id = event_id!("$thread_resp");

    let event_cache = client.event_cache().unwrap();

    // Receive an event which isn't part of the thread, after a gap.
    let f = EventFactory::new().room(room_id).sender(User::Alice);
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(f.text_msg("Hello").event_id(event_id!("$hello")))
                .set_timeline_prev_batch("prev_batch".to_owned())
                .set_timeline_limited(),
        )
        .await;

    let (room_event_cache, _drop_handles) = event_cache.room(room_id).await.unwrap();

    // Open the thread: it's known now, with an empty summary.
    let (_thread_event_cache, _drop_handles) =
        event_cache.thread(room_id, thread_root_id).await.unwrap();

    let thread_info = event_cache.thread_info(room_id, thread_root_id).await.unwrap().unwrap();
    assert!(thread_info.latest_event.is_none());
    assert_eq!(thread_info.number_of_replies, 0);

    // Paginate the room backwards: the gap is filled with a reply of the
    // thread.
    server
        .mock_room_messages()
        .match_from("prev_batch")
        .ok(RoomMessagesResponseTemplate::default().events(vec![
            f.text_msg("Thread reply")
                .in_thread(thread_root_id, thread_root_id)
                .event_id(thread_resp_id),
        ]))
        .mock_once()
        .mount()
        .await;

    let outcome = room_event_cache.pagination().run_backwards_once(20).await.unwrap();
    assert_eq!(outcome.events.len(), 1);

    // The summaries are updated in the background: wait a bit, to make sure
    // nothing happens.
    sleep(Duration::from_millis(200)).await;

    let thread_info = event_cache.thread_info(room_id, thread_root_id).await.unwrap().unwrap();
    assert!(thread_info.latest_event.is_none());
    assert_eq!(thread_info.number_of_replies, 0);
}
