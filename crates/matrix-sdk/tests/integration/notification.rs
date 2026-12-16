use matrix_sdk::{
    sync::{Notification, SyncNotifications},
    test_utils::mocks::MatrixMockServer,
};
use matrix_sdk_base::deserialized_responses::RawAnySyncOrStrippedTimelineEvent;
use matrix_sdk_test::{
    InvitedRoomBuilder, JoinedRoomBuilder, TestRoom, User, async_test, event_factory::EventFactory,
};
use ruma::{
    EventId, OwnedRoomId, RoomId, event_id,
    events::{
        AnyStrippedStateEvent, Mentions, StateEventType,
        room::message::RoomMessageEventContentWithoutRelation,
    },
    serde::Raw,
};
use strass::assert_let;
use stream_assert::{assert_pending, assert_ready};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

#[async_test]
async fn test_notifications_joined() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;
    let user_id = client.user_id().unwrap();
    let bob = User::Bob;
    let f = EventFactory::new().default_room();

    let (sender, receiver) = mpsc::channel::<(OwnedRoomId, Notification)>(10);
    let mut receiver_stream = ReceiverStream::new(receiver);

    client
        .register_notification_handler(move |notification, room, _client| {
            let sender = sender.clone();
            async move {
                sender.send((room.room_id().to_owned(), notification)).await.unwrap();
            }
        })
        .await;

    // Set up the room state, no notifications.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_state_bulk([
                f.power_levels()
                    .set_users([(user_id, 100), (bob.into(), 0)])
                    .sender(user_id)
                    .into_raw_sync_state(),
                f.member(user_id).display_name("example").into_raw_sync_state(),
            ]),
        )
        .await;

    assert_pending!(receiver_stream);

    // Sync with two notifications.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_timeline_bulk([
                f.text_msg("Hello example!")
                    .event_id(event_id!("$aaa"))
                    .server_ts(2189)
                    .sender(bob)
                    .into_raw_sync(),
                f.text_msg("How are you?")
                    .event_id(event_id!("$bbb"))
                    .server_ts(3189)
                    .sender(bob)
                    .into_raw_sync(),
            ]),
        )
        .await;

    let (notif_room_id, notification) = assert_ready!(receiver_stream);
    assert_eq!(notif_room_id, room_id);
    assert_let!(RawAnySyncOrStrippedTimelineEvent::Sync(raw_event) = notification.event);
    let event = raw_event.deserialize().unwrap();
    assert_eq!(event.event_id(), "$aaa");

    let (notif_room_id, notification) = assert_ready!(receiver_stream);
    assert_eq!(notif_room_id, room_id);
    assert_let!(RawAnySyncOrStrippedTimelineEvent::Sync(raw_event) = notification.event);
    let event = raw_event.deserialize().unwrap();
    assert_eq!(event.event_id(), "$bbb");

    assert_pending!(receiver_stream);
}

#[async_test]
async fn test_notifications_invite() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Invited;
    let user_id = client.user_id().unwrap();
    let bob = User::Bob;
    let f = EventFactory::new().room(room_id);

    let (sender, receiver) = mpsc::channel::<(OwnedRoomId, Notification)>(10);
    let mut receiver_stream = ReceiverStream::new(receiver);

    client
        .register_notification_handler(move |notification, room, _client| {
            let sender = sender.clone();
            async move {
                sender.send((room.room_id().to_owned(), notification)).await.unwrap();
            }
        })
        .await;

    let power_levels_event: Raw<AnyStrippedStateEvent> =
        f.power_levels().set_users([(user_id, 100), (bob.into(), 0)]).sender(user_id).into();

    server
        .sync_room(
            &client,
            InvitedRoomBuilder::new(room_id).add_state_bulk([
                power_levels_event,
                f.member(bob).into(),
                f.member(bob).invited(user_id).display_name("example").into(),
            ]),
        )
        .await;

    let (notif_room_id, notification) = assert_ready!(receiver_stream);
    assert_eq!(notif_room_id, room_id);
    assert_let!(RawAnySyncOrStrippedTimelineEvent::Stripped(raw_event) = notification.event);
    let event = raw_event.deserialize().unwrap();
    assert_eq!(event.event_type(), StateEventType::RoomMember);
    assert_eq!(event.state_key(), user_id);

    assert_pending!(receiver_stream);
}

#[async_test]
async fn test_notifications_not_repeated_for_known_events() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let user_id = client.user_id().unwrap();
    let bob = User::Bob;
    let f = EventFactory::new().default_room();

    let (sender, receiver) = mpsc::channel::<(OwnedRoomId, Notification)>(10);
    let mut receiver_stream = ReceiverStream::new(receiver);

    client
        .register_notification_handler(move |notification, room, _client| {
            let sender = sender.clone();
            async move {
                sender.send((room.room_id().to_owned(), notification)).await.unwrap();
            }
        })
        .await;

    // Set up the room state, no notifications.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default()
                .add_state_bulk([f.member(user_id).display_name("example").into_raw_sync_state()]),
        )
        .await;

    assert_pending!(receiver_stream);

    let first_message =
        f.text_msg("Hello example!").event_id(event_id!("$aaa")).sender(bob).into_raw_sync();

    server
        .sync_room(&client, JoinedRoomBuilder::default().add_timeline_event(first_message.clone()))
        .await;

    let (_, notification) = assert_ready!(receiver_stream);
    assert_let!(RawAnySyncOrStrippedTimelineEvent::Sync(raw_event) = notification.event);
    assert_eq!(raw_event.deserialize().unwrap().event_id(), "$aaa");
    assert_pending!(receiver_stream);

    // The homeserver sends the first message again, with a new one: only the
    // new one notifies.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_timeline_bulk([
                first_message,
                f.text_msg("How are you?").event_id(event_id!("$bbb")).sender(bob).into_raw_sync(),
            ]),
        )
        .await;

    let (_, notification) = assert_ready!(receiver_stream);
    assert_let!(RawAnySyncOrStrippedTimelineEvent::Sync(raw_event) = notification.event);
    assert_eq!(raw_event.deserialize().unwrap().event_id(), "$bbb");
    assert_pending!(receiver_stream);
}

#[async_test]
async fn test_invite_notification_not_repeated() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Invited;
    let user_id = client.user_id().unwrap();
    let bob = User::Bob;
    let f = EventFactory::new().room(room_id);

    let (sender, receiver) = mpsc::channel::<(OwnedRoomId, Notification)>(10);
    let mut receiver_stream = ReceiverStream::new(receiver);

    client
        .register_notification_handler(move |notification, room, _client| {
            let sender = sender.clone();
            async move {
                sender.send((room.room_id().to_owned(), notification)).await.unwrap();
            }
        })
        .await;

    let invited_room = || {
        InvitedRoomBuilder::new(room_id).add_state_bulk([
            f.member(bob).into(),
            f.member(bob).invited(user_id).display_name("example").into(),
        ])
    };

    server.sync_room(&client, invited_room()).await;

    let (notif_room_id, _) = assert_ready!(receiver_stream);
    assert_eq!(notif_room_id, room_id);
    assert_pending!(receiver_stream);

    // The homeserver sends the invite again: it doesn't notify again.
    server.sync_room(&client, invited_room()).await;
    assert_pending!(receiver_stream);
}

#[async_test]
async fn test_sync_notifications_handler() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let joined_room_id = TestRoom::Default;
    let invited_room_id = TestRoom::Invited;
    let user_id = client.user_id().unwrap();
    let bob = User::Bob;
    let f = EventFactory::new().default_room();

    let (sender, receiver) = mpsc::channel::<SyncNotifications>(10);
    let mut receiver_stream = ReceiverStream::new(receiver);

    client
        .register_sync_notifications_handler(move |notifications, _client| {
            let sender = sender.clone();
            async move {
                sender.send(notifications).await.unwrap();
            }
        })
        .await;

    // Set up the room state, no notifications: the handler isn't called.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default()
                .add_state_bulk([f.member(user_id).display_name("example").into_raw_sync_state()]),
        )
        .await;

    assert_pending!(receiver_stream);

    // Sync with notifications in two rooms.
    server
        .mock_sync()
        .ok_and_run(&client, |builder| {
            builder
                .add_joined_room(
                    JoinedRoomBuilder::default().add_timeline_bulk([
                        f.text_msg("Hello example!")
                            .event_id(event_id!("$aaa"))
                            .sender(bob)
                            .into_raw_sync(),
                        f.text_msg("How are you?")
                            .event_id(event_id!("$bbb"))
                            .sender(bob)
                            .into_raw_sync(),
                    ]),
                )
                .add_invited_room(InvitedRoomBuilder::new(invited_room_id).add_state_bulk([
                    f.member(bob).room(invited_room_id).into(),
                    f.member(bob).room(invited_room_id).invited(user_id).into(),
                ]));
        })
        .await;

    // They are all received at once, grouped by room.
    let SyncNotifications { mut notifications, edits } = assert_ready!(receiver_stream);
    assert!(edits.is_empty());
    assert_eq!(notifications.len(), 2);

    let joined_room_notifications = notifications.remove(<&RoomId>::from(joined_room_id)).unwrap();
    let event_ids: Vec<_> = joined_room_notifications
        .into_iter()
        .map(|notification| {
            assert_let!(RawAnySyncOrStrippedTimelineEvent::Sync(raw_event) = notification.event);
            raw_event.deserialize().unwrap().event_id().to_owned()
        })
        .collect();
    assert_eq!(event_ids, ["$aaa", "$bbb"]);

    let invited_room_notifications =
        notifications.remove(<&RoomId>::from(invited_room_id)).unwrap();
    assert_eq!(invited_room_notifications.len(), 1);
    assert_let!(
        RawAnySyncOrStrippedTimelineEvent::Stripped(raw_event) =
            &invited_room_notifications[0].event
    );
    assert_eq!(raw_event.deserialize().unwrap().state_key(), user_id);

    assert_pending!(receiver_stream);
}

/// The event IDs of the given notifications of timeline events.
fn sync_event_ids(notifications: &[Notification]) -> Vec<String> {
    notifications
        .iter()
        .map(|notification| {
            assert_let!(RawAnySyncOrStrippedTimelineEvent::Sync(raw_event) = &notification.event);
            raw_event.deserialize().unwrap().event_id().to_string()
        })
        .collect()
}

#[async_test]
async fn test_sync_notifications_handler_edits() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = <&RoomId>::from(TestRoom::Default);
    let user_id = client.user_id().unwrap().to_owned();
    let bob = User::Bob;
    let f = EventFactory::new().default_room();

    let (sender, receiver) = mpsc::channel::<SyncNotifications>(10);
    let mut receiver_stream = ReceiverStream::new(receiver);

    client
        .register_sync_notifications_handler(move |notifications, _client| {
            let sender = sender.clone();
            async move {
                sender.send(notifications).await.unwrap();
            }
        })
        .await;

    // Set up the room state, no notifications.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default()
                .add_state_bulk([f.member(&user_id).display_name("example").into_raw_sync_state()]),
        )
        .await;
    assert_pending!(receiver_stream);

    let edit = |event_id: &str, body: &str| {
        f.text_msg(format!("* {body}"))
            .edit(event_id!("$aaa"), RoomMessageEventContentWithoutRelation::text_plain(body))
            .event_id(EventId::parse(event_id).unwrap())
    };
    let bob_edit = edit("$edit_bob", "Hello there!").sender(bob).into_raw_sync();

    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_timeline_bulk([
                f.text_msg("Hello example!")
                    .event_id(event_id!("$aaa"))
                    .sender(bob)
                    .into_raw_sync(),
                // An edit by another user, which doesn't notify: it's reported as an edit.
                bob_edit.clone(),
                // An edit by the current user isn't reported.
                edit("$edit_own", "Hello you!").sender(&user_id).into_raw_sync(),
                // An edit mentioning the current user notifies: it's only reported as a
                // notification.
                edit("$edit_mention", "Hello example!")
                    .sender(bob)
                    .mentions(Mentions::with_user_ids([user_id.clone()]))
                    .into_raw_sync(),
            ]),
        )
        .await;

    let SyncNotifications { notifications, edits } = assert_ready!(receiver_stream);
    assert_eq!(notifications.len(), 1);
    assert_eq!(sync_event_ids(&notifications[room_id]), ["$aaa", "$edit_mention"]);
    assert_eq!(edits.len(), 1);
    assert_eq!(sync_event_ids(&edits[room_id]), ["$edit_bob"]);
    assert!(!edits[room_id][0].actions.iter().any(|action| action.should_notify()));
    assert_pending!(receiver_stream);

    // The homeserver sends the edit again, with a new one: only the new one is
    // reported.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_timeline_bulk([
                bob_edit,
                edit("$edit_bob_2", "Hello again!").sender(bob).into_raw_sync(),
            ]),
        )
        .await;

    let SyncNotifications { notifications, edits } = assert_ready!(receiver_stream);
    assert!(notifications.is_empty());
    assert_eq!(edits.len(), 1);
    assert_eq!(sync_event_ids(&edits[room_id]), ["$edit_bob_2"]);
    assert_pending!(receiver_stream);

    // Sending the same edit again doesn't call the handler.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_timeline_event(
                edit("$edit_bob_2", "Hello again!").sender(bob).into_raw_sync(),
            ),
        )
        .await;
    assert_pending!(receiver_stream);
}
