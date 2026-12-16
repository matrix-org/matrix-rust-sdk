use assert_matches::assert_matches;
use js_int::uint;
use matrix_sdk::test_utils::mocks::{MatrixMockServer, RoomSummaryResponseBuilder};
use matrix_sdk_base::{RequestedRequiredStates, RoomState};
use matrix_sdk_test::{
    InvitedRoomBuilder, JoinedRoomBuilder, KnockedRoomBuilder, TestRoom, User, async_test,
};
use ruma::{
    api::client::sync::sync_events::msc4186::{self as sliding_sync_http, response::Hero},
    assign,
    events::room::member::MembershipState,
};

#[async_test]
async fn test_room_preview_leave_invited() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    let room = server.sync_room(&client, InvitedRoomBuilder::default()).await;

    server
        .mock_room_summary()
        .ok(RoomSummaryResponseBuilder::new(room_id).membership(MembershipState::Invite))
        .mock_once()
        .mount()
        .await;
    server.mock_room_leave().ok(room_id).mock_once().mount().await;

    let room_preview = client.get_room_preview(room_id.into(), Vec::new()).await.unwrap();
    assert_eq!(room_preview.state.unwrap(), RoomState::Invited);

    room.leave().await.unwrap();

    assert_eq!(room.state(), RoomState::Left);
}

#[async_test]
async fn test_room_preview_invite_leave_room_summary_msc3266_disabled() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    let room = server.sync_room(&client, InvitedRoomBuilder::default()).await;

    // A preview should be built from the sync data above
    let preview = client
        .get_room_preview(room_id.into(), Vec::new())
        .await
        .expect("Room preview should be retrieved");

    assert_eq!(preview.room_id, room_id);
    assert_matches!(preview.state.unwrap(), RoomState::Invited);

    server.mock_room_leave().ok(room_id).expect(1).mount().await;

    room.leave().await.unwrap();

    assert_matches!(room.state(), RoomState::Left);
    assert_matches!(
        client.get_room_preview(room_id.into(), Vec::new()).await.unwrap().state.unwrap(),
        RoomState::Left
    );
}

#[async_test]
async fn test_room_preview_leave_knocked() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    let room = server.sync_room(&client, KnockedRoomBuilder::default()).await;

    server
        .mock_room_summary()
        .ok(RoomSummaryResponseBuilder::new(room_id).membership(MembershipState::Knock))
        .mock_once()
        .mount()
        .await;
    server.mock_room_leave().ok(room_id).mock_once().mount().await;

    let room_preview = client.get_room_preview(room_id.into(), Vec::new()).await.unwrap();
    assert_eq!(room_preview.state.unwrap(), RoomState::Knocked);

    room.leave().await.unwrap();

    assert_eq!(room.state(), RoomState::Left);
}

#[async_test]
async fn test_room_preview_leave_joined() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    let room = server.sync_room(&client, JoinedRoomBuilder::default()).await;

    server.mock_room_leave().ok(room_id).mock_once().mount().await;

    let room_preview = client.get_room_preview(room_id.into(), Vec::new()).await.unwrap();
    assert_eq!(room_preview.state.unwrap(), RoomState::Joined);

    room.leave().await.unwrap();

    assert_eq!(room.state(), RoomState::Left);
}

#[async_test]
async fn test_room_preview_leave_unknown_room_fails() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    server
        .mock_room_summary()
        .ok(RoomSummaryResponseBuilder::new(room_id))
        .mock_once()
        .mount()
        .await;

    let room_preview = client.get_room_preview(room_id.into(), Vec::new()).await.unwrap();
    assert!(room_preview.state.is_none());

    assert!(client.get_room(room_id.into()).is_none());
}

#[async_test]
async fn test_room_preview_computes_name_if_room_is_known() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    // Given a room with no name but a hero
    let room = assign!(sliding_sync_http::response::Room::new(), {
        name: None,
        heroes: Some(vec![assign!(Hero::new(User::Alice.into()), {
            name: Some("Alice".to_owned()),
            avatar: None,
        })]),
        joined_count: Some(uint!(1)),
        invited_count: Some(uint!(1)),
    });
    let mut response = sliding_sync_http::Response::new("0".to_owned());
    response.rooms.insert(room_id.into(), room);

    client
        .process_sliding_sync_test_helper(&response, &RequestedRequiredStates::default())
        .await
        .expect("Failed to process sync");

    // When we get its preview
    let room_preview = client.get_room_preview(room_id.into(), Vec::new()).await.unwrap();

    // Its name is computed from its heroes
    assert_eq!(room_preview.name.unwrap(), "Alice");
}
