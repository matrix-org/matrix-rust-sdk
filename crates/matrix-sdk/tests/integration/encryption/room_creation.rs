use matrix_sdk::{Client, Room, SlidingSyncList, test_utils::mocks::MatrixMockServer};
use matrix_sdk_test::{async_test, event_factory::EventFactory};
use ruma::{
    RoomId, RoomVersionId,
    api::client::{
        room::create_room::v3::Request as CreateRoomRequest,
        sync::sync_events::msc4186::{self as sliding_sync_http},
    },
    assign, device_id, event_id,
    events::{
        InitialStateEvent, StateEventType,
        room::{encryption::RoomEncryptionEventContent, message::RoomMessageEventContent},
    },
    room_id,
    serde::Raw,
    user_id,
};

const MESSAGE: &str = "It's a secret to everybody";

/// Set up a client for Alice and let her create a room, enabling encryption
/// through the room's initial state.
async fn create_encrypted_room(server: &MatrixMockServer) -> (Client, Room) {
    let alice = server
        .client_builder_for_crypto_end_to_end(user_id!("@alice:localhost"), device_id!("ALICE"))
        .build()
        .await;
    alice.encryption().wait_for_e2ee_initialization_tasks().await;

    server.mock_create_room().expect_any_access_token().ok().mock_once().mount().await;

    let encryption = InitialStateEvent::new(
        Default::default(),
        RoomEncryptionEventContent::with_recommended_defaults(),
    );
    let request = assign!(CreateRoomRequest::new(), {
        initial_state: vec![Raw::new(&encryption).unwrap().cast()],
    });

    let room = alice.create_room(request).await.expect("Alice should be able to create the room");

    (alice, room)
}

/// Send a message into the room and assert that it reached the server
/// encrypted.
async fn assert_message_is_sent_encrypted(server: &MatrixMockServer, alice: &Client, room: &Room) {
    let alice_user_id = alice.user_id().unwrap();
    let event_factory = EventFactory::new().room(room.room_id()).sender(alice_user_id);

    server
        .mock_get_members()
        .ok(vec![event_factory.member(alice_user_id).into_raw()])
        .mock_once()
        .mount()
        .await;

    let (event_receiver, mock) =
        server.mock_room_send().ok_with_capture(event_id!("$event"), alice_user_id);
    mock.mock_once().mount().await;

    room.send(RoomMessageEventContent::text_plain(MESSAGE))
        .await
        .expect("Alice should be able to send a message");

    let event = event_receiver.await.expect("The message should have been sent");
    let event_type = event.get_field::<String>("type").unwrap();

    assert_eq!(
        event_type.as_deref(),
        Some("m.room.encrypted"),
        "The message was sent unencrypted into an encrypted room"
    );
    assert!(!event.json().get().contains(MESSAGE), "The server should not see the plaintext body");
}

/// A message sent into a freshly created room, which had encryption enabled
/// via its initial state, must be encrypted, even if no sync for the room has
/// been received yet.
#[async_test]
async fn test_message_in_newly_created_encrypted_room_is_encrypted() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;

    // If the client asks the server for the encryption state of the room, the
    // server tells it that the room is encrypted.
    server.mock_room_state_encryption().expect_any_access_token().encrypted().mount().await;

    let (alice, room) = create_encrypted_room(&server).await;

    assert_message_is_sent_encrypted(&server, &alice, &room).await;
}

/// A message sent into a freshly created room, which had encryption enabled
/// via its initial state, must be encrypted, even if the server sent us a
/// sync response for the room which doesn't contain the `m.room.encryption`
/// event.
///
/// Such a response might be computed while the room is still being created.
/// Since we requested the `m.room.encryption` event, the response marks the
/// encryption state of the room as synced, and the missing event makes the
/// room look unencrypted.
#[async_test]
async fn test_message_in_newly_created_encrypted_room_is_encrypted_after_incomplete_sync() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;

    let (alice, room) = create_encrypted_room(&server).await;
    let room_id: &RoomId = room_id!("!room:example.org");
    assert_eq!(room.room_id(), room_id);

    // The server sends us a sliding sync response for the new room. We
    // requested the `m.room.encryption` state event, but the response doesn't
    // contain it.
    let alice_user_id = alice.user_id().unwrap();
    let event_factory = EventFactory::new().room(room_id).sender(alice_user_id);

    let sliding_sync_room = assign!(sliding_sync_http::response::Room::new(), {
        initial: Some(true),
        required_state: vec![
            event_factory.create(alice_user_id, RoomVersionId::V11).into_raw_sync_state(),
            event_factory.member(alice_user_id).into_raw_sync_state(),
        ],
    });
    let mut response = sliding_sync_http::Response::new("pos".to_owned());
    response.rooms.insert(room_id.to_owned(), sliding_sync_room);

    server
        .mock_sliding_sync()
        .ok_and_run(
            &alice,
            |builder| {
                builder.add_list(
                    SlidingSyncList::builder("all")
                        .required_state(vec![(StateEventType::RoomEncryption, "".to_owned())]),
                )
            },
            response,
        )
        .await;

    assert_message_is_sent_encrypted(&server, &alice, &room).await;
}
