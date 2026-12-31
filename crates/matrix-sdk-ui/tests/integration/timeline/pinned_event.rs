use std::{assert_matches, time::Duration};

use eyeball_im::VectorDiff;
use futures_util::StreamExt as _;
use matrix_sdk::{
    Client, Room, assert_let_timeout,
    test_utils::mocks::{
        MatrixMockServer, RoomMessagesResponseTemplate, RoomRelationsResponseTemplate,
    },
    timeout::timeout,
};
use matrix_sdk_base::deserialized_responses::TimelineEvent;
use matrix_sdk_common::executor::spawn;
use matrix_sdk_test::{JoinedRoomBuilder, User, async_test, event_factory::EventFactory};
use matrix_sdk_ui::timeline::{RoomExt, TimelineBuilder, TimelineFocus};
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, RoomId, UserId, assign,
    event_id,
    events::{
        AnySyncTimelineEvent, AnyTimelineEvent,
        room::{
            encrypted::{
                EncryptedEventScheme, MegolmV1AesSha2ContentInit, RoomEncryptedEventContent,
            },
            message::RoomMessageEventContentWithoutRelation,
        },
    },
    owned_device_id, owned_room_id, owned_user_id, room_id,
    serde::Raw,
    user_id,
};
use strass::assert_let;
use stream_assert::assert_pending;
use tokio::time::sleep;

#[async_test]
async fn test_pinned_event_with_reaction() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    let f = EventFactory::new().room(room_id).sender(User::Bob);
    let event_id = event_id!("$1");
    let event_1 = f
        .text_msg("in the end")
        .event_id(event_id)
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    let reaction = f.reaction(event_id, "👀").into_raw_timeline();

    // Mock /event endpoint for event $1.
    mock_events_endpoint(&server, room_id, vec![event_1]).await;

    // Mock /relations for event $1.
    server
        .mock_room_relations()
        .match_target_event(event_id.to_owned())
        .match_limit(256)
        .ok(RoomRelationsResponseTemplate::default().events(vec![reaction]))
        .mock_once()
        .mount()
        .await;

    // Load initial timeline items: a `m.room.pinned_events` with event $1
    // pinned
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec!["$1"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Room should be synced");
    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    assert!(
        timeline.live_back_pagination_status().await.is_none(),
        "there should be no live back-pagination status for a pinned events timeline"
    );

    // Load timeline items
    let (mut items, mut timeline_stream) = timeline.subscribe().await;

    if items.is_empty() {
        assert_let_timeout!(Some(updates) = timeline_stream.next());
        for up in updates {
            up.apply(&mut items);
        }
    }

    // Verify that the timeline contains the pinned event and its reaction.
    assert_eq!(items.len(), 1 + 1); // event item + a date divider
    assert!(items[0].is_date_divider());
    assert_eq!(items[1].as_event().unwrap().content().as_message().unwrap().body(), "in the end");
    let reactions = items[1].as_event().unwrap().reactions();
    assert_eq!(reactions.len(), 1);
    assert!(reactions.get("👀").is_some());
    assert_pending!(timeline_stream);
}

#[async_test]
async fn test_pinned_event_with_paginated_reactions() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    let f = EventFactory::new().room(room_id).sender(User::Bob);
    let event_id = event_id!("$1");
    let event_1 = f
        .text_msg("in the end")
        .event_id(event_id)
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    let reaction_1 = f.reaction(event_id, "👀").into_raw_timeline();
    let reaction_2 = f.reaction(event_id, "🤔").into_raw_timeline();

    // Mock /event endpoint for event $1.
    mock_events_endpoint(&server, room_id, vec![event_1]).await;

    // Mock /relations for event $1, split across two pages.
    let token = "foo";
    server
        .mock_room_relations()
        .match_target_event(event_id.to_owned())
        .match_limit(256)
        .ok(RoomRelationsResponseTemplate::default().events(vec![reaction_1]).next_batch(token))
        .mock_once()
        .mount()
        .await;
    server
        .mock_room_relations()
        .match_target_event(event_id.to_owned())
        .match_limit(256)
        .match_from(token)
        .ok(RoomRelationsResponseTemplate::default().events(vec![reaction_2]))
        .mock_once()
        .mount()
        .await;

    // Load initial timeline items: a `m.room.pinned_events` with event $1
    // pinned
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec!["$1"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Room should be synced");
    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    assert!(
        timeline.live_back_pagination_status().await.is_none(),
        "there should be no live back-pagination status for a pinned events timeline"
    );

    // Load timeline items
    let (mut items, mut timeline_stream) = timeline.subscribe().await;

    if items.is_empty() {
        assert_let_timeout!(Some(updates) = timeline_stream.next());
        for up in updates {
            up.apply(&mut items);
        }
    }

    // Verify that the timeline contains the pinned event and its reactions.
    assert_eq!(items.len(), 1 + 1); // event item + a date divider
    assert!(items[0].is_date_divider());
    assert_eq!(items[1].as_event().unwrap().content().as_message().unwrap().body(), "in the end");
    let reactions = items[1].as_event().unwrap().reactions();
    assert_eq!(reactions.len(), 2);
    assert!(reactions.get("👀").is_some());
    assert!(reactions.get("🤔").is_some());
    assert_pending!(timeline_stream);
}

#[async_test]
async fn test_new_pinned_event_ids_reload_the_timeline() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    let f = EventFactory::new().room(room_id).sender(User::Bob);
    let event_id_1 = event_id!("$1");
    let event_1 = f
        .text_msg("in the end")
        .event_id(event_id_1)
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();
    let event_id_2 = event_id!("$2");
    let event_2 = f
        .text_msg("it doesn't even matter")
        .event_id(event_id_2)
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    // Mock /event endpoint for events $1 and $2.
    mock_events_endpoint(&server, room_id, vec![event_1.clone(), event_2.clone()]).await;

    // Mock /relations endpoint for events $1 and $2.
    server
        .mock_room_relations()
        .match_target_event(event_id_1.to_owned())
        .match_limit(256)
        .ok(RoomRelationsResponseTemplate::default().events(Vec::<Raw<AnyTimelineEvent>>::new()))
        .mock_once()
        .mount()
        .await;
    server
        .mock_room_relations()
        .match_target_event(event_id_2.to_owned())
        .match_limit(256)
        .ok(RoomRelationsResponseTemplate::default().events(Vec::<Raw<AnyTimelineEvent>>::new()))
        .mock_once()
        .mount()
        .await;

    // Load initial timeline items: 2 text messages and a `m.room.pinned_events`
    // with event $1 and $2 pinned
    let room = PinnedEventsSync::new(room_id)
        .with_timeline_events(vec![event_2.clone()])
        .with_pinned_event_ids(vec!["$1"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Room should be synced");

    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    assert!(
        timeline.live_back_pagination_status().await.is_none(),
        "there should be no live back-pagination status for a focused timeline"
    );

    let (mut items, mut timeline_stream) = timeline.subscribe().await;

    // Wait for the event cache to handle initialization of the pinned events
    // timeline.
    if items.is_empty() {
        assert_let_timeout!(Some(updates) = timeline_stream.next());
        for up in updates {
            up.apply(&mut items);
        }
    }

    assert_eq!(items.len(), 1 + 1); // event item + a date divider
    assert!(items[0].is_date_divider());
    assert_eq!(items[1].as_event().unwrap().content().as_message().unwrap().body(), "in the end");
    assert_pending!(timeline_stream);

    // Reload timeline with new pinned event ids
    mock_events_endpoint(&server, room_id, vec![event_1.clone(), event_2.clone()]).await;
    let _ = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec!["$1", "$2"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    assert_let_timeout!(
        Duration::from_millis(300),
        Some(timeline_updates) = timeline_stream.next()
    );
    assert_eq!(timeline_updates.len(), 4);

    assert_let!(VectorDiff::Clear = &timeline_updates[0]);

    assert_let!(VectorDiff::PushBack { value } = &timeline_updates[1]);
    assert_eq!(value.as_event().unwrap().event_id().unwrap(), "$1");

    assert_let!(VectorDiff::PushBack { value } = &timeline_updates[2]);
    assert_eq!(value.as_event().unwrap().event_id().unwrap(), "$2");

    assert_let!(VectorDiff::PushFront { value } = &timeline_updates[3]);
    assert!(value.is_date_divider());

    assert_pending!(timeline_stream);

    // Reload timeline with no pinned event
    mock_events_endpoint(&server, room_id, vec![event_1.clone(), event_2.clone()]).await;
    let _ = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(Vec::new())
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    assert_let_timeout!(Some(timeline_updates) = timeline_stream.next());
    assert_eq!(timeline_updates.len(), 1);
    assert_let!(VectorDiff::Clear = &timeline_updates[0]);

    assert_pending!(timeline_stream);
}

#[async_test]
async fn test_max_events_to_load_is_honored() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    client.event_cache().unwrap().config_mut().max_pinned_events_to_load = 1;

    let f = EventFactory::new().room(room_id).sender(User::Bob);
    let pinned_event = f
        .text_msg("in the end")
        .event_id(event_id!("$1"))
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    // Load initial timeline items: a text message and a `m.room.pinned_events`
    // with event $1 and $2 pinned
    mock_events_endpoint(&server, room_id, vec![pinned_event]).await;
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec!["$1", "$2"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    // We're only taking the last event id, `$2`, and it's not available so the
    // timeline fails to fill itself with events.
    let (items, mut stream) = timeline.subscribe().await;

    assert!(items.is_empty());
    sleep(Duration::from_millis(100)).await;
    assert_pending!(stream);
}

#[async_test]
async fn test_cached_events_are_kept_for_different_room_instances() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    let f = EventFactory::new().room(room_id).sender(User::Bob);
    let event_id = event_id!("$1");
    let pinned_event = f
        .text_msg("in the end")
        .event_id(event_id)
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    // Mock /event for the pinned event.
    mock_events_endpoint(&server, room_id, vec![pinned_event]).await;

    // Mock /relations for the pinned event.
    server
        .mock_room_relations()
        .match_target_event(event_id.to_owned())
        .match_limit(256)
        .ok(RoomRelationsResponseTemplate::default().events(Vec::<Raw<AnyTimelineEvent>>::new()))
        .mock_once()
        .mount()
        .await;

    // Load initial timeline items: a `m.room.pinned_events` with event
    // $1 and $2 pinned
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec!["$1", "$2"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    let (room_cache, _drop_handles) = client.event_cache().unwrap().room(room_id).await.unwrap();
    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    assert!(
        timeline.live_back_pagination_status().await.is_none(),
        "there should be no live back-pagination status for a focused timeline"
    );

    let (mut items, mut timeline_stream) = timeline.subscribe().await;

    if items.is_empty() {
        assert_let_timeout!(Some(updates) = timeline_stream.next());
        for up in updates {
            up.apply(&mut items);
        }
    }

    assert_pending!(timeline_stream);

    assert!(room_cache.find_event(event_id!("$1")).await.unwrap().is_some());

    // Drop the existing room and timeline instances
    drop(timeline_stream);
    drop(timeline);
    drop(room);

    // Set up a sync response with only the pinned event ids and no events, so
    // if they exist later we know they come from the cache
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec!["$1", "$2"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    // And a new timeline one
    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    let (items, _) = timeline.subscribe().await;
    assert!(!items.is_empty()); // These events came from the cache
    assert!(room_cache.find_event(event_id!("$1")).await.unwrap().is_some());

    // Drop the existing room and timeline instances
    server.server().reset().await;
    drop(timeline);
    drop(room);
}

#[async_test]
async fn test_pinned_timeline_with_pinned_event_ids_and_empty_result_fails() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    // Load initial timeline items: a `m.room.pinned_events` with event
    // $1 and $2 pinned, but they're not available neither in the cache nor in
    // the HS
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec!["$1", "$2"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    // While the timeline gets initialized, it will fail to be updated by the
    // background pinned cache task, after one second.
    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    let (_, mut timeline_stream) = timeline.subscribe().await;

    let result = timeout(timeline_stream.next(), Duration::from_millis(300)).await;

    assert!(result.is_err());
}

#[async_test]
async fn test_pinned_timeline_with_no_pinned_event_ids_is_just_empty() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    // Load initial timeline items: an empty `m.room.pinned_events` event
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(Vec::new())
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");
    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    // The timeline couldn't load any events, but it expected none, so it just
    // returns an empty list
    let (items, _) = timeline.subscribe().await;
    assert!(items.is_empty());
}

#[async_test]
async fn test_pinned_timeline_with_no_pinned_events_and_an_utd_on_sync_is_just_empty() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");
    let event_id = event_id!("$1:morpheus.localhost");
    let sender_id = owned_user_id!("@example:localhost");

    // Load initial timeline items: an empty `m.room.pinned_events` event
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(Vec::new())
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    // Mock encrypted event for which we don't have keys (an UTD)
    let utd_event = create_utd(room_id, &sender_id, event_id);
    mock_events_endpoint(&server, room_id, vec![utd_event]).await;

    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    // The timeline couldn't load any events, but it expected none, so it just
    // returns an empty list
    let (items, _) = timeline.subscribe().await;
    assert!(items.is_empty());
}

#[async_test]
async fn test_pinned_timeline_with_no_pinned_events_on_pagination_is_just_empty() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");
    let event_id = event_id!("$1.localhost");
    let sender_id = owned_user_id!("@example:localhost");

    // Load initial timeline items: an empty `m.room.pinned_events` event
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(Vec::new())
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");
    let pinned_timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    // The timeline couldn't load any events, but it expected none, so it just
    // returns an empty list
    let (pinned_items, mut pinned_events_stream) = pinned_timeline.subscribe().await;
    assert!(pinned_items.is_empty());

    // Create a non-pinned event to return in the pagination
    let not_pinned_event = EventFactory::new()
        .room(room_id)
        .sender(&sender_id)
        .text_msg("Hey")
        .event_id(event_id)
        .into_raw_timeline();

    server
        .mock_room_messages()
        .ok(assign!(RoomMessagesResponseTemplate::default(), {
            chunk: vec![not_pinned_event]
        }))
        .mock_once()
        .mount()
        .await;

    let (event_cache, _) = client
        .event_cache()
        .unwrap()
        .room(room_id)
        .await
        .expect("Event cache should be accessible");

    // Paginate backwards once using the event cache to load the event
    event_cache
        .pagination()
        .run_backwards_once(10)
        .await
        .expect("Pagination of events should successful");

    // Assert the event is loaded and added to the cache
    assert!(event_cache.find_event(event_id).await.unwrap().is_some());

    // And it won't cause an update in the pinned events timeline since it's not
    // pinned
    assert_pending!(pinned_events_stream);
}

#[async_test]
async fn test_pinned_timeline_with_pinned_utd_on_sync_contains_it() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");
    let event_id = event_id!("$1:morpheus.localhost");
    let sender_id = owned_user_id!("@example:localhost");

    // Sync the joined room with a pinned event id
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec![event_id.as_str()])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    // Mock encrypted pinned event for which we don't have keys (an UTD)
    let utd_event = create_utd(room_id, &sender_id, event_id);
    mock_events_endpoint(&server, room_id, vec![utd_event]).await;
    server
        .mock_room_relations()
        .match_target_event(event_id.to_owned())
        .match_limit(256)
        .ok(RoomRelationsResponseTemplate::default().events(Vec::<Raw<AnyTimelineEvent>>::new()))
        .mock_once()
        .mount()
        .await;

    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    // The timeline loaded with just a day divider and the pinned UTD
    let (mut items, mut stream) = timeline.subscribe().await;

    if items.is_empty() {
        assert_let_timeout!(Some(updates) = stream.next());
        for up in updates {
            up.apply(&mut items);
        }
    }

    assert_eq!(items.len(), 2);
    let pinned_utd_event = items.last().unwrap().as_event().unwrap();
    assert_eq!(pinned_utd_event.event_id().unwrap(), event_id);
}

#[async_test]
async fn test_edited_events_are_reflected_in_sync() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    let f = EventFactory::new().room(room_id).sender(User::Bob);
    let event_id = event_id!("$1");
    let pinned_event = f
        .text_msg("in the end")
        .event_id(event_id)
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    // Mock /event for the pinned event.
    mock_events_endpoint(&server, room_id, vec![pinned_event]).await;

    // Mock /relations for the pinned event.
    server
        .mock_room_relations()
        .match_target_event(event_id.to_owned())
        .match_limit(256)
        .ok(RoomRelationsResponseTemplate::default().events(Vec::<Raw<AnyTimelineEvent>>::new()))
        .mock_once()
        .mount()
        .await;

    // Load initial timeline items: a text message and a `m.room.pinned_events`
    // with event $1.
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec!["$1"])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");
    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    assert!(
        timeline.live_back_pagination_status().await.is_none(),
        "there should be no live back-pagination status for a focused timeline"
    );

    // Load timeline items.
    let (mut items, mut timeline_stream) = timeline.subscribe().await;

    if items.is_empty() {
        assert_let_timeout!(Some(updates) = timeline_stream.next());
        for up in updates {
            up.apply(&mut items);
        }
    }

    assert_eq!(items.len(), 1 + 1); // event item + a date divider
    assert!(items[0].is_date_divider());
    assert_eq!(items[1].as_event().unwrap().content().as_message().unwrap().body(), "in the end");
    assert_pending!(timeline_stream);

    let edited_event = f
        .text_msg("* edited message!")
        .edit(
            event_id!("$1"),
            RoomMessageEventContentWithoutRelation::text_plain("edited message!"),
        )
        .event_id(event_id!("$2"))
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    // Mock /event for some timeline events.
    mock_events_endpoint(&server, room_id, vec![edited_event.clone()]).await;

    // Load new pinned event contents from sync, where $2 is and edit on $1.
    let _ = PinnedEventsSync::new(room_id)
        .with_timeline_events(vec![edited_event])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    assert_let_timeout!(Some(timeline_updates) = timeline_stream.next());
    assert_eq!(timeline_updates.len(), 1);

    // The edit does replace the original event.
    assert_let!(VectorDiff::Set { index: 1, value } = &timeline_updates[0]);
    let event = value.as_event().unwrap();
    assert_eq!(event.event_id().unwrap(), "$1");
    assert_eq!(event.content().as_message().unwrap().body(), "edited message!");

    // That's all, folks!
    assert_pending!(timeline_stream);
}

#[async_test]
async fn test_redacted_events_are_reflected_in_sync() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!test:localhost");

    let f = EventFactory::new().room(room_id).sender(User::Bob);
    let pinned_event_id = event_id!("$1");
    let pinned_event = f
        .text_msg("in the end")
        .event_id(pinned_event_id)
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    // Mock /event for the pinned timeline event.
    mock_events_endpoint(&server, room_id, vec![pinned_event]).await;

    // Mock /relations for pinned timeline event.
    server
        .mock_room_relations()
        .match_target_event(pinned_event_id.to_owned())
        .match_limit(256)
        .ok(RoomRelationsResponseTemplate::default().events(Vec::<Raw<AnyTimelineEvent>>::new()))
        .mock_once()
        .mount()
        .await;

    // Load initial timeline items: a text message and a `m.room.pinned_events`
    // with event $1
    let room = PinnedEventsSync::new(room_id)
        .with_pinned_event_ids(vec![pinned_event_id.as_str()])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");
    let timeline =
        TimelineBuilder::new(&room).with_focus(TimelineFocus::PinnedEvents).build().await.unwrap();

    assert!(
        timeline.live_back_pagination_status().await.is_none(),
        "there should be no live back-pagination status for a focused timeline"
    );

    // Load timeline items
    let (mut items, mut timeline_stream) = timeline.subscribe().await;

    if items.is_empty() {
        assert_let_timeout!(Some(updates) = timeline_stream.next());
        for up in updates {
            up.apply(&mut items);
        }
    }

    assert_eq!(items.len(), 1 + 1); // event item + a date divider
    assert!(items[0].is_date_divider());
    assert_eq!(items[1].as_event().unwrap().event_id(), Some(pinned_event_id));
    assert_pending!(timeline_stream);

    let redaction_event_id = event_id!("$2");
    let redaction_event = f
        .redaction(pinned_event_id)
        .event_id(redaction_event_id)
        .server_ts(MilliSecondsSinceUnixEpoch::now())
        .into_raw_sync();

    // Mock /event for some timeline events
    mock_events_endpoint(&server, room_id, vec![redaction_event.clone()]).await;

    // Load new pinned event contents from sync, where $1 is now redacted
    let _ = PinnedEventsSync::new(room_id)
        .with_timeline_events(vec![redaction_event])
        .mock_and_sync(&client, &server)
        .await
        .expect("Sync failed");

    assert_let_timeout!(Some(timeline_updates) = timeline_stream.next());
    assert_eq!(timeline_updates.len(), 1);

    // The redaction takes place.
    assert_let!(VectorDiff::Set { index: 1, value } = &timeline_updates[0]);
    let event = value.as_event().unwrap();
    assert!(event.content().is_redacted());

    // That's all, folks!
    assert_pending!(timeline_stream);
}

#[async_test]
async fn test_ensure_max_concurrency_is_observed() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = owned_room_id!("!a_room:example.org");

    let pinned_event_ids: Vec<OwnedEventId> =
        (0..100).map(|idx| EventId::parse(format!("${idx}")).unwrap()).collect();

    let max_concurrent_requests = 10;

    // Define the max concurrent requests allowed for the event cache.
    client.event_cache().unwrap().config_mut().max_pinned_events_concurrent_requests =
        max_concurrent_requests;

    let f = EventFactory::new().room(&room_id).sender(user_id!("@example:localhost"));
    let joined_room_builder = JoinedRoomBuilder::new(&room_id)
        // Set up encryption
        .add_state_event(f.room_encryption())
        // Add 100 pinned events
        .add_state_bulk(vec![f.room_pinned_events(pinned_event_ids).into()]);

    let pinned_event =
        EventFactory::new().room(&room_id).sender(User::Bob).text_msg("A message").into_event();
    server
        .mock_room_event()
        .with_delay(Duration::from_secs(60))
        .ok(pinned_event)
        // Verify this endpoint is only called the max concurrent amount of times.
        .expect(max_concurrent_requests as u64)
        .mount()
        .await;

    let room = server.sync_room(&client, joined_room_builder).await;

    // Start loading the pinned event timeline asynchronously.
    let handle = spawn({
        let timeline_builder = room.timeline_builder().with_focus(TimelineFocus::PinnedEvents);
        async {
            let _ = timeline_builder.build().await;
        }
    });

    // Give the timeline enough time to spawn the maximum number of concurrent
    // requests.
    sleep(Duration::from_secs(2)).await;

    // Abort handle to stop requests from being processed.
    handle.abort();

    // The real check happens here, based on the `max_concurrent_requests`
    // expected value set above for the mock endpoint.
    server.server().verify().await;
}

#[async_test]
async fn test_pinned_events_listener_task_reloads_events_when_ids_change() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = owned_room_id!("!a_room:example.org");
    let event_id1 = event_id!("$1");
    let event_id2 = event_id!("$2");

    let f = EventFactory::new().room(&room_id).sender(user_id!("@example:localhost"));
    let joined_room_builder = JoinedRoomBuilder::new(&room_id)
        .add_state_bulk(vec![f.room_pinned_events(vec![event_id1.to_owned()]).into()]);

    let _room = server.sync_room(&client, joined_room_builder).await;

    let pinned_event_1 = f.text_msg("Event 1").event_id(event_id1).into_event();
    let pinned_event_2 = f.text_msg("Event 2").event_id(event_id2).into_event();
    server
        .mock_room_event()
        .match_event_id()
        .ok(pinned_event_1.clone())
        .named("fetch pinned_event_1")
        // Just called once, until cached
        .expect(1)
        .mount()
        .await;

    server
        .mock_room_event()
        .match_event_id()
        .ok(pinned_event_2.clone())
        .named("fetch pinned_event_2")
        // Just called once, until cached
        .expect(1)
        .mount()
        .await;

    let event_cache = client.event_cache().unwrap();

    let (pinned_events_cache, _handle) =
        event_cache.pinned_events(&room_id).await.expect("Got pinned events cache");

    let (_items, mut receiver) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");

    // Give some time for the pinned events cache to be populated.
    sleep(Duration::from_millis(100)).await;

    // We get an initial diff with the pinned events.
    let diffs = timeout(receiver.recv(), Duration::from_secs(3))
        .await
        .expect("Stream timed out")
        .expect("Got stream diff");
    assert_eq!(diffs.diffs.len(), 1);
    assert_let!(VectorDiff::Append { values } = &diffs.diffs[0]);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].event_id(), Some(event_id1));

    // Update the pinned event ids with a new event id.
    let joined_room_builder = JoinedRoomBuilder::new(&room_id).add_state_bulk(vec![
        f.room_pinned_events(vec![event_id1.to_owned(), event_id2.to_owned()]).into(),
    ]);
    server.sync_room(&client, joined_room_builder).await;

    // This should trigger a reload of the pinned events and the cache should
    // receive new diffs.
    let diffs = timeout(receiver.recv(), Duration::from_secs(3))
        .await
        .expect("Stream timed out")
        .expect("Got stream diff");
    assert_eq!(diffs.diffs.len(), 2);
    assert_matches!(&diffs.diffs[0], VectorDiff::Clear);

    assert_let!(VectorDiff::Append { values } = &diffs.diffs[1]);
    assert_eq!(values.len(), 2);
    assert_eq!(values[0].event_id(), Some(event_id1));
    assert_eq!(values[1].event_id(), Some(event_id2));

    // Update the pinned event ids by removing the just added event id.
    let joined_room_builder = JoinedRoomBuilder::new(&room_id)
        .add_state_bulk(vec![f.room_pinned_events(vec![event_id1.to_owned()]).into()]);
    server.sync_room(&client, joined_room_builder).await;

    // There are new diffs in the pinned events cache.
    let diffs = timeout(receiver.recv(), Duration::from_secs(3))
        .await
        .expect("Stream timed out")
        .expect("Got stream diff");
    assert_eq!(diffs.diffs.len(), 2);
    assert_matches!(&diffs.diffs[0], VectorDiff::Clear);

    assert_let!(VectorDiff::Append { values } = &diffs.diffs[1]);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].event_id(), Some(event_id1));
}

#[async_test]
async fn test_pinned_events_are_not_reloaded_when_one_pinned_event_cannot_be_loaded() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = owned_room_id!("!a_room:example.org");
    let event_id1 = event_id!("$1");
    let event_id2 = event_id!("$2");
    // No mock is registered for this event, so loading it fails, like a 404.
    let event_id3 = event_id!("$3");

    let f = EventFactory::new().room(&room_id).sender(user_id!("@example:localhost"));
    let joined_room_builder = JoinedRoomBuilder::new(&room_id).add_state_bulk(vec![
        f.room_pinned_events(vec![
            event_id1.to_owned(),
            event_id2.to_owned(),
            event_id3.to_owned(),
        ])
        .into(),
    ]);

    server.sync_room(&client, joined_room_builder).await;

    let pinned_event_1 = f.text_msg("Event 1").event_id(event_id1).into_event();
    let pinned_event_2 = f.text_msg("Event 2").event_id(event_id2).into_event();
    server
        .mock_room_event()
        .match_event_id()
        .ok(pinned_event_1)
        .named("fetch pinned_event_1")
        .expect(1)
        .mount()
        .await;

    server
        .mock_room_event()
        .match_event_id()
        .ok(pinned_event_2)
        .named("fetch pinned_event_2")
        .expect(1)
        .mount()
        .await;

    server
        .mock_room_relations()
        .match_target_event(event_id1.to_owned())
        .ok(RoomRelationsResponseTemplate::default())
        .named("fetch the relations of pinned_event_1")
        .expect(1)
        .mount()
        .await;

    server
        .mock_room_relations()
        .match_target_event(event_id2.to_owned())
        .ok(RoomRelationsResponseTemplate::default())
        .named("fetch the relations of pinned_event_2")
        .expect(1)
        .mount()
        .await;

    let event_cache = client.event_cache().unwrap();

    let (pinned_events_cache, _handle) =
        event_cache.pinned_events(&room_id).await.expect("Got pinned events cache");

    let (_items, mut receiver) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");

    // The pinned events that can be loaded are shown.
    let diffs = timeout(receiver.recv(), Duration::from_secs(3))
        .await
        .expect("Stream timed out")
        .expect("Got stream diff");
    assert!(!diffs.diffs.is_empty());

    // Several room info updates, with the same pinned event list, must not
    // reload the pinned events that could be loaded.
    for _ in 0..3 {
        let joined_room_builder =
            JoinedRoomBuilder::new(&room_id).add_timeline_event(f.text_msg("Not pinned"));
        server.sync_room(&client, joined_room_builder).await;

        // Give the listener task some time to (not) reload the pinned events.
        sleep(Duration::from_millis(200)).await;
    }

    // The mocks check that the other pinned events and their relations were
    // only fetched once, when the mock server is dropped.
}

#[async_test]
async fn test_pinned_events_listener_task_does_not_reload_events_when_ids_are_unchanged() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = owned_room_id!("!a_room:example.org");
    let event_id1 = event_id!("$1");
    let event_id2 = event_id!("$2");

    let f = EventFactory::new().room(&room_id).sender(user_id!("@example:localhost"));
    let joined_room_builder = JoinedRoomBuilder::new(&room_id).add_state_bulk(vec![
        f.room_pinned_events(vec![event_id1.to_owned(), event_id2.to_owned()]).into(),
    ]);

    server.sync_room(&client, joined_room_builder).await;

    let pinned_event_1 = f.text_msg("Event 1").event_id(event_id1).into_event();
    let pinned_event_2 = f.text_msg("Event 2").event_id(event_id2).into_event();
    server
        .mock_room_event()
        .match_event_id()
        .ok(pinned_event_1)
        .named("fetch pinned_event_1")
        .expect(1)
        .mount()
        .await;

    server
        .mock_room_event()
        .match_event_id()
        .ok(pinned_event_2)
        .named("fetch pinned_event_2")
        .expect(1)
        .mount()
        .await;

    // Only the first pinned event has a related event.
    server
        .mock_room_relations()
        .match_target_event(event_id1.to_owned())
        .ok(RoomRelationsResponseTemplate::default()
            .events(vec![f.reaction(event_id1, "👍").into_raw_timeline()]))
        .named("fetch the relations of pinned_event_1")
        .expect(1)
        .mount()
        .await;

    // The second pinned event has no related events to cache, so reloading it
    // would request its relations again.
    server
        .mock_room_relations()
        .match_target_event(event_id2.to_owned())
        .ok(RoomRelationsResponseTemplate::default())
        .named("fetch the relations of pinned_event_2")
        .expect(1)
        .mount()
        .await;

    let event_cache = client.event_cache().unwrap();

    let (pinned_events_cache, _handle) =
        event_cache.pinned_events(&room_id).await.expect("Got pinned events cache");

    let (_items, mut receiver) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");

    // We get an initial diff with the pinned events and the reaction.
    let diffs = timeout(receiver.recv(), Duration::from_secs(3))
        .await
        .expect("Stream timed out")
        .expect("Got stream diff");
    assert_eq!(diffs.diffs.len(), 1);
    assert_let!(VectorDiff::Append { values } = &diffs.diffs[0]);
    assert_eq!(values.len(), 3);

    // A sync that doesn't change the pinned events still updates the room info,
    // which notifies the listener task.
    let joined_room_builder =
        JoinedRoomBuilder::new(&room_id).add_timeline_event(f.text_msg("Not pinned"));
    server.sync_room(&client, joined_room_builder).await;

    // Give the listener task some time to (not) reload the pinned events.
    sleep(Duration::from_millis(200)).await;
    assert!(receiver.is_empty());

    // The mocks check that the pinned events and their relations were only
    // fetched once, when the mock server is dropped.
}

#[async_test]
async fn test_pinned_events_listener_task_does_not_reload_events_after_a_redaction() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = owned_room_id!("!a_room:example.org");
    let pinned_event_id = event_id!("$1");
    let redaction_event_id = event_id!("$2");

    let f = EventFactory::new().room(&room_id).sender(user_id!("@example:localhost"));
    let joined_room_builder = JoinedRoomBuilder::new(&room_id)
        .add_state_bulk(vec![f.room_pinned_events(vec![pinned_event_id.to_owned()]).into()]);

    server.sync_room(&client, joined_room_builder).await;

    server
        .mock_room_event()
        .match_event_id()
        .ok(f.text_msg("Event 1").event_id(pinned_event_id).into_event())
        .named("fetch the pinned event")
        .expect(1)
        .mount()
        .await;

    // The redaction isn't a relation, so reloading the pinned event would
    // request its relations again.
    server
        .mock_room_relations()
        .match_target_event(pinned_event_id.to_owned())
        .ok(RoomRelationsResponseTemplate::default())
        .named("fetch the relations of the pinned event")
        .expect(1)
        .mount()
        .await;

    let event_cache = client.event_cache().unwrap();

    let (pinned_events_cache, _handle) =
        event_cache.pinned_events(&room_id).await.expect("Got pinned events cache");

    let (_items, mut receiver) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");

    let diffs = timeout(receiver.recv(), Duration::from_secs(3))
        .await
        .expect("Stream timed out")
        .expect("Got stream diff");
    assert_eq!(diffs.diffs.len(), 1);
    assert_let!(VectorDiff::Append { values } = &diffs.diffs[0]);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].event_id(), Some(pinned_event_id));

    // The redaction of the pinned event gets added to the pinned events cache.
    let joined_room_builder = JoinedRoomBuilder::new(&room_id)
        .add_timeline_event(f.redaction(pinned_event_id).event_id(redaction_event_id));
    server.sync_room(&client, joined_room_builder).await;

    let diffs = timeout(receiver.recv(), Duration::from_secs(3))
        .await
        .expect("Stream timed out")
        .expect("Got stream diff");
    assert_eq!(diffs.diffs.len(), 1);
    assert_let!(VectorDiff::Append { values } = &diffs.diffs[0]);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].event_id(), Some(redaction_event_id));

    // Now that the cache holds the redaction, an unrelated sync notifies the
    // listener task again, which must not reload the pinned events.
    let joined_room_builder =
        JoinedRoomBuilder::new(&room_id).add_timeline_event(f.text_msg("Not pinned"));
    server.sync_room(&client, joined_room_builder).await;

    sleep(Duration::from_millis(200)).await;
    assert!(receiver.is_empty());
}

/// Loads the pinned events, clears the event cache, and checks that a room
/// info update with the same pinned event list loads them again.
///
/// If `with_refused_event` is set, the pinned event list also contains an event
/// that the server refuses to give (404).
async fn check_pinned_events_are_reloaded_after_a_cache_clear(with_refused_event: bool) {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = owned_room_id!("!a_room:example.org");
    let event_id1 = event_id!("$1");
    let event_id2 = event_id!("$2");
    // No mock is registered for this event, so loading it fails with a 404.
    let event_id3 = event_id!("$3");

    let mut pinned_event_ids = vec![event_id1.to_owned(), event_id2.to_owned()];
    if with_refused_event {
        pinned_event_ids.push(event_id3.to_owned());
    }

    let f = EventFactory::new().room(&room_id).sender(user_id!("@example:localhost"));
    let joined_room_builder = JoinedRoomBuilder::new(&room_id)
        .add_state_bulk(vec![f.room_pinned_events(pinned_event_ids).into()]);

    server.sync_room(&client, joined_room_builder).await;

    // The pinned events and their relations are fetched twice: for the initial
    // load, and for the reload after the event cache was cleared.
    for (event_id, text) in [(event_id1, "Event 1"), (event_id2, "Event 2")] {
        server
            .mock_room_event()
            .match_event_id()
            .ok(f.text_msg(text).event_id(event_id).into_event())
            .named(format!("fetch {event_id}"))
            .expect(2)
            .mount()
            .await;

        server
            .mock_room_relations()
            .match_target_event(event_id.to_owned())
            .ok(RoomRelationsResponseTemplate::default())
            .named(format!("fetch the relations of {event_id}"))
            .expect(2)
            .mount()
            .await;
    }

    let event_cache = client.event_cache().unwrap();

    let (pinned_events_cache, _handle) =
        event_cache.pinned_events(&room_id).await.expect("Got pinned events cache");

    let (_items, mut receiver) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");

    // The pinned events are loaded.
    let diffs = timeout(receiver.recv(), Duration::from_secs(3))
        .await
        .expect("Stream timed out")
        .expect("Got stream diff");
    assert!(!diffs.diffs.is_empty());

    let (items, _) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");
    assert_eq!(items.len(), 2);

    // Clearing the event cache also clears the pinned events.
    event_cache.clear_all_rooms().await.expect("Could clear the event cache");
    sleep(Duration::from_millis(200)).await;

    let (items, _) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");
    assert!(items.is_empty());

    // A room info update, with the same pinned event list, reloads them.
    let joined_room_builder =
        JoinedRoomBuilder::new(&room_id).add_timeline_event(f.text_msg("Not pinned"));
    server.sync_room(&client, joined_room_builder).await;

    // Give the listener task some time to reload the pinned events.
    sleep(Duration::from_millis(500)).await;

    let (items, _) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].event_id(), Some(event_id1));
    assert_eq!(items[1].event_id(), Some(event_id2));

    // The mocks check that the pinned events and their relations were fetched
    // twice, when the mock server is dropped.
}

#[async_test]
async fn test_pinned_events_are_reloaded_after_the_event_cache_is_cleared() {
    check_pinned_events_are_reloaded_after_a_cache_clear(false).await;
}

#[async_test]
async fn test_pinned_events_are_reloaded_after_the_event_cache_is_cleared_with_a_refused_event() {
    check_pinned_events_are_reloaded_after_a_cache_clear(true).await;
}

#[async_test]
async fn test_pinned_events_are_reloaded_after_a_temporary_failure() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = owned_room_id!("!a_room:example.org");
    let event_id1 = event_id!("$1");
    let event_id2 = event_id!("$2");

    let f = EventFactory::new().room(&room_id).sender(user_id!("@example:localhost"));
    let joined_room_builder = JoinedRoomBuilder::new(&room_id).add_state_bulk(vec![
        f.room_pinned_events(vec![event_id1.to_owned(), event_id2.to_owned()]).into(),
    ]);

    server.sync_room(&client, joined_room_builder).await;

    // The server fails to give any of the pinned events. The SDK retries server
    // errors, so each of the 2 pinned events is requested 3 times.
    server.mock_room_event().error500().up_to_n_times(6).mount().await;

    let event_cache = client.event_cache().unwrap();

    let (pinned_events_cache, _handle) =
        event_cache.pinned_events(&room_id).await.expect("Got pinned events cache");

    // Wait for all the requests of the failed load.
    timeout(
        async {
            loop {
                let requests = server.server().received_requests().await.unwrap_or_default();
                if requests.iter().filter(|r| r.url.path().contains("/event/")).count() >= 6 {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
        },
        Duration::from_secs(10),
    )
    .await
    .expect("The pinned events were not requested in time");

    // Give the listener task some time to handle the failure.
    sleep(Duration::from_millis(300)).await;

    let (items, _) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");
    assert!(items.is_empty());

    // The server answers again, as the failing mock above is used up.

    for (event_id, text) in [(event_id1, "Event 1"), (event_id2, "Event 2")] {
        server
            .mock_room_event()
            .match_event_id()
            .ok(f.text_msg(text).event_id(event_id).into_event())
            .named(format!("fetch {event_id}"))
            .expect(1)
            .mount()
            .await;

        server
            .mock_room_relations()
            .match_target_event(event_id.to_owned())
            .ok(RoomRelationsResponseTemplate::default())
            .named(format!("fetch the relations of {event_id}"))
            .expect(1)
            .mount()
            .await;
    }

    // A room info update, with the same pinned event list, loads them.
    let joined_room_builder =
        JoinedRoomBuilder::new(&room_id).add_timeline_event(f.text_msg("Not pinned"));
    server.sync_room(&client, joined_room_builder).await;

    // Give the listener task some time to reload the pinned events.
    sleep(Duration::from_millis(500)).await;

    let (items, _) =
        pinned_events_cache.subscribe().await.expect("Subscribed to pinned events cache");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].event_id(), Some(event_id1));
    assert_eq!(items[1].event_id(), Some(event_id2));
}

async fn mock_events_endpoint(
    server: &MatrixMockServer,
    room_id: &RoomId,
    events: Vec<Raw<AnySyncTimelineEvent>>,
) {
    for event in events {
        server
            .mock_room_event()
            .room(room_id.to_owned())
            .match_event_id()
            .ok(TimelineEvent::from_plaintext(event))
            .mount()
            .await;
    }
}

/// Allows to mock and sync a room adding optional timeline events and pinned
/// event ids
#[derive(Debug, Clone)]
struct PinnedEventsSync {
    room_id: OwnedRoomId,
    timeline_events: Vec<Raw<AnySyncTimelineEvent>>,
    pinned_event_ids: Option<Vec<OwnedEventId>>,
}

impl PinnedEventsSync {
    fn new(room_id: &RoomId) -> Self {
        Self { room_id: room_id.to_owned(), timeline_events: Vec::new(), pinned_event_ids: None }
    }

    fn with_timeline_events(mut self, items: Vec<Raw<AnySyncTimelineEvent>>) -> Self {
        self.timeline_events = items;
        self
    }

    fn with_pinned_event_ids(mut self, pinned_event_ids: Vec<&str>) -> Self {
        let pinned_event_ids: Vec<OwnedEventId> = pinned_event_ids
            .into_iter()
            .map(|id| match EventId::parse(id) {
                Ok(id) => id,
                Err(_) => panic!("Invalid event id: {id}"),
            })
            .collect();

        self.pinned_event_ids = Some(pinned_event_ids);
        self
    }

    async fn mock_and_sync(
        self,
        client: &Client,
        server: &MatrixMockServer,
    ) -> Result<Room, matrix_sdk::Error> {
        let f = EventFactory::new().room(&self.room_id).sender(user_id!("@example:localhost"));
        let mut joined_room_builder = JoinedRoomBuilder::new(&self.room_id)
            // Set up encryption
            .add_state_event(f.room_encryption());

        joined_room_builder = joined_room_builder.add_timeline_bulk(self.timeline_events);

        if let Some(pinned_event_ids) = self.pinned_event_ids {
            let pinned_events_event = EventFactory::new()
                .room(&self.room_id)
                .sender(user_id!("@example:localhost"))
                .room_pinned_events(pinned_event_ids)
                .into();

            joined_room_builder = joined_room_builder.add_state_bulk(vec![pinned_events_event]);
        }

        Ok(server.sync_room(client, joined_room_builder).await)
    }
}

fn create_utd(
    room_id: &RoomId,
    sender_id: &UserId,
    event_id: &EventId,
) -> Raw<AnySyncTimelineEvent> {
    EventFactory::new()
        .room(room_id)
        .sender(sender_id)
        .event(RoomEncryptedEventContent::new(
            EncryptedEventScheme::MegolmV1AesSha2(
                MegolmV1AesSha2ContentInit {
                    ciphertext: String::from(
                        "AwgAEpABhetEzzZzyYrxtEVUtlJnZtJcURBlQUQJ9irVeklCTs06LwgTMQj61PMUS4Vy\
                           YOX+PD67+hhU40/8olOww+Ud0m2afjMjC3wFX+4fFfSkoWPVHEmRVucfcdSF1RSB4EmK\
                           PIP4eo1X6x8kCIMewBvxl2sI9j4VNvDvAN7M3zkLJfFLOFHbBviI4FN7hSFHFeM739Zg\
                           iwxEs3hIkUXEiAfrobzaMEM/zY7SDrTdyffZndgJo7CZOVhoV6vuaOhmAy4X2t4UnbuV\
                           JGJjKfV57NAhp8W+9oT7ugwO",
                    ),
                    device_id: owned_device_id!("KIUVQQSDTM"),
                    sender_key: String::from("LvryVyoCjdONdBCi2vvoSbI34yTOx7YrCFACUEKoXnc"),
                    session_id: String::from("64H7XKokIx0ASkYDHZKlT5zd/Zccz/cQspPNdvnNULA"),
                }
                .into(),
            ),
            None,
        ))
        .event_id(event_id)
        .into_raw_sync()
}
