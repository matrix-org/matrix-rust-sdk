use std::{
    collections::BTreeSet,
    pin::pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use assert_matches::assert_matches;
use futures_util::future::join_all;
use matrix_sdk::{
    assert_next_with_timeout, assert_recv_with_timeout,
    room::{Receipts, RoomMemberRole, edit::EditedContent},
    test_utils::mocks::MatrixMockServer,
};
use matrix_sdk_base::{EncryptionState, RoomMembersUpdate, RoomState};
use matrix_sdk_common::executor::spawn;
use matrix_sdk_test::{
    InvitedRoomBuilder, JoinedRoomBuilder, TestRoom, User, async_test, event_factory::EventFactory,
};
use ruma::{
    OwnedUserId, RoomVersionId, TransactionId,
    api::{
        MatrixVersion,
        client::{
            membership::Invite3pidInit, receipt::create_receipt::v3::ReceiptType,
            room::upgrade_room::v3::Request as UpgradeRoomRequest,
        },
    },
    assign, event_id,
    events::{
        RoomAccountDataEventType, StateEventType, TimelineEventType,
        receipt::ReceiptThread,
        room::{
            member::MembershipState,
            message::{RoomMessageEventContent, RoomMessageEventContentWithoutRelation},
        },
    },
    int, mxc_uri, owned_event_id, thirdparty,
};
#[cfg(feature = "unstable-msc4536")]
use ruma::{profile::ProfileFieldValue, room_id};
use serde_json::json;
use strass::assert_let;
use stream_assert::assert_pending;
use tokio::time::sleep;

#[async_test]
async fn test_invite_user_by_id() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_invite_user_by_id().ok().expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.invite_user_by_id(User::Carol.into()).await.unwrap();
}

#[async_test]
async fn test_invite_user_by_3pid() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_invite_user_by_id().ok().expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.invite_user_by_3pid(
        Invite3pidInit {
            id_server: "example.org".to_owned(),
            id_access_token: "IdToken".to_owned(),
            medium: thirdparty::Medium::Email,
            address: "address".to_owned(),
        }
        .into(),
    )
    .await
    .unwrap();
}

#[async_test]
async fn test_leave_room() -> Result<(), anyhow::Error> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_room_leave().ok(TestRoom::Default).expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.leave().await?;
    assert_eq!(room.state(), RoomState::Left);

    Ok(())
}

#[async_test]
async fn test_leave_joined_room_does_not_forget_it() -> Result<(), anyhow::Error> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    server.mock_room_leave().ok(room_id).mock_once().mount().await;
    // The forget endpoint should never be called
    server.mock_room_forget().ok().never().mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.leave().await?;

    assert_eq!(room.state(), RoomState::Left);

    // The left room is still around and in the right state
    let left_room = client.get_room(room_id.into());
    assert!(left_room.is_some());
    assert_eq!(left_room.unwrap().state(), RoomState::Left);

    Ok(())
}

#[async_test]
async fn test_leave_invited_room_also_forgets_it() -> Result<(), anyhow::Error> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    server.mock_room_leave().ok(room_id).mock_once().mount().await;
    server.mock_room_forget().ok().mock_once().mount().await;

    let invited_room_builder = InvitedRoomBuilder::default();
    let room = server.sync_room(&client, invited_room_builder).await;

    room.leave().await?;

    assert_eq!(room.state(), RoomState::Left);

    let forgotten_room = client.get_room(room_id.into());
    assert!(forgotten_room.is_none());

    Ok(())
}

#[async_test]
async fn test_leave_room_also_leaves_predecessor() -> Result<(), anyhow::Error> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let user = client.user_id().expect("client is logged in");
    let room_a_id = TestRoom::Default;
    let room_b_id = TestRoom::V12;
    let create_room_a_event_id = event_id!("$create_room_a_event_id:localhost");
    let tombstone_room_a_event_id = event_id!("$tombstone_room_a_event_id:localhost");
    let create_room_b_event_id = event_id!("$create_room_b_event_id:localhost");

    let room_a = server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_a_id).add_state_event(
                EventFactory::new()
                    .create(user, RoomVersionId::V1)
                    .room(room_a_id)
                    .sender(user)
                    .event_id(create_room_a_event_id),
            ),
        )
        .await;

    server.mock_upgrade_room().ok_with(room_b_id).mount().await;
    server
        .mock_sync()
        .ok_and_run(&client, |builder| {
            builder
                .add_joined_room(
                    JoinedRoomBuilder::new(room_a_id).add_state_event(
                        EventFactory::new()
                            .room_tombstone("This room (A) replaced by Room B!", room_b_id)
                            .room(room_a_id)
                            .sender(user)
                            .event_id(tombstone_room_a_event_id),
                    ),
                )
                .add_joined_room(
                    JoinedRoomBuilder::new(room_b_id).add_state_event(
                        EventFactory::new()
                            .create(user, RoomVersionId::V2)
                            .predecessor(room_a_id)
                            .room(room_b_id)
                            .sender(user)
                            .event_id(create_room_b_event_id),
                    ),
                );
        })
        .await;

    let upgrade_req = UpgradeRoomRequest::new(room_a_id.into(), RoomVersionId::V11);
    let _response = client.send(upgrade_req).await?;

    assert!(room_a.is_tombstoned(), "Room A not tombstoned.");

    let room_b = client.get_room(room_b_id.into()).expect("Room B not created");

    server.mock_room_leave().ok(room_b_id).mount().await;

    assert_eq!(room_a.state(), RoomState::Joined, "Room A not Joined");
    assert_eq!(room_b.state(), RoomState::Joined, "Room B not Joined");

    room_b.leave().await?;

    assert_eq!(room_b.state(), RoomState::Left, "Room B not Left");
    assert_eq!(room_a.state(), RoomState::Left, "Room A not Left");

    Ok(())
}

#[async_test]
async fn test_leave_predecessor_before_successor_no_error() -> Result<(), anyhow::Error> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let user = client.user_id().expect("client is logged in");
    let room_a_id = TestRoom::Default;
    let room_b_id = TestRoom::V12;
    let create_room_a_event_id = event_id!("$create_room_a_event_id:localhost");
    let tombstone_room_a_event_id = event_id!("$tombstone_room_a_event_id:localhost");
    let create_room_b_event_id = event_id!("$create_room_b_event_id:localhost");

    let room_a = server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_a_id).add_state_event(
                EventFactory::new()
                    .create(user, RoomVersionId::V1)
                    .room(room_a_id)
                    .sender(user)
                    .event_id(create_room_a_event_id),
            ),
        )
        .await;

    server.mock_upgrade_room().ok_with(room_b_id).mount().await;
    server
        .mock_sync()
        .ok_and_run(&client, |builder| {
            builder
                .add_joined_room(
                    JoinedRoomBuilder::new(room_a_id).add_state_event(
                        EventFactory::new()
                            .room_tombstone("This room (A) replaced by Room B!", room_b_id)
                            .room(room_a_id)
                            .sender(user)
                            .event_id(tombstone_room_a_event_id),
                    ),
                )
                .add_joined_room(
                    JoinedRoomBuilder::new(room_b_id).add_state_event(
                        EventFactory::new()
                            .create(user, RoomVersionId::V2)
                            .predecessor(room_a_id)
                            .room(room_b_id)
                            .sender(user)
                            .event_id(create_room_b_event_id),
                    ),
                );
        })
        .await;

    let upgrade_req = UpgradeRoomRequest::new(room_a_id.into(), RoomVersionId::V11);
    let _response = client.send(upgrade_req).await?;

    assert!(room_a.is_tombstoned(), "Room A not tombstoned.");

    let room_b = client.get_room(room_b_id.into()).expect("Room B not created");

    server.mock_room_leave().ok(room_b_id).mount().await;

    assert_eq!(room_a.state(), RoomState::Joined, "Room A not Joined");
    assert_eq!(room_b.state(), RoomState::Joined, "Room B not Joined");

    let res = room_a.leave().await;

    assert_eq!(room_b.state(), RoomState::Joined, "Room B Left");
    assert_eq!(room_a.state(), RoomState::Left, "Room A not Left");
    assert!(res.is_ok(), "Error leaving Room A");

    let res = room_b.leave().await;

    assert_eq!(room_b.state(), RoomState::Left, "Room B not Left");
    assert_eq!(room_a.state(), RoomState::Left, "Room A not Left");
    assert!(res.is_ok(), "Error leaving Room B: {res:?}");

    Ok(())
}

#[async_test]
async fn test_leave_room_with_fake_predecessor_no_error() -> Result<(), anyhow::Error> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let user = client.user_id().expect("client is logged in");
    let room_id = TestRoom::Default;
    let fake_room_id = TestRoom::V12;
    let create_room_event_id = event_id!("$create_room_event_id:localhost");

    let room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id).add_state_event(
                EventFactory::new()
                    .create(user, RoomVersionId::V2)
                    .predecessor(fake_room_id)
                    .room(room_id)
                    .sender(user)
                    .event_id(create_room_event_id),
            ),
        )
        .await;

    server.mock_room_leave().ok(room_id).mount().await;

    assert_eq!(room.state(), RoomState::Joined, "Room not Joined");

    let res = room.leave().await;

    assert_eq!(room.state(), RoomState::Left, "Room not Left");
    assert!(res.is_ok(), "Error leaving Room: {res:?}");

    Ok(())
}

#[async_test]
async fn test_leave_room_fails_with_error() -> Result<(), anyhow::Error> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let user = client.user_id().expect("client is logged in");
    let create_room_event_id = event_id!("$create_room_event_id:localhost");

    let room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_state_event(
                EventFactory::new()
                    .create(user, RoomVersionId::V2)
                    .default_room()
                    .sender(user)
                    .event_id(create_room_event_id),
            ),
        )
        .await;

    server
        .mock_room_leave()
        .respond_with_code_and_json(429, json!({"errcode": "M_LIMIT_EXCEEDED"}))
        .mount()
        .await;

    assert_eq!(room.state(), RoomState::Joined, "Room not Joined");

    let res = room.leave().await;

    assert!(res.is_err(), "Should have returned Error");
    assert_eq!(room.state(), RoomState::Joined, "Room should still be joined");

    Ok(())
}

/// This test reflects a particular use case where a user is trying to leave a
/// room and the server replies the user is forbidden to do so.
#[async_test]
async fn test_leave_invited_room_with_no_permissions() -> Result<(), anyhow::Error> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;

    server.mock_room_leave().forbidden().mock_once().mount().await;
    server.mock_room_forget().ok().mock_once().mount().await;

    let invited_room_builder = InvitedRoomBuilder::new(room_id);
    let room = server.sync_room(&client, invited_room_builder).await;

    room.leave().await?;

    assert_eq!(room.state(), RoomState::Left);

    let forgotten_room = client.get_room(room_id.into());
    assert!(forgotten_room.is_none());

    Ok(())
}

#[async_test]
async fn test_ban_user() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_ban_user().ok().expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.ban_user(User::Bob.into(), None).await.unwrap();
}

#[async_test]
async fn test_unban_user() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_unban_user().ok().expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.unban_user(User::Bob.into(), None).await.unwrap();
}

#[async_test]
async fn test_mark_as_unread() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    // Initial sync with our test room.
    let room = server.sync_default_joined_room(&client).await;
    assert!(!room.is_marked_unread());

    // Setting the room as unread makes a request.
    {
        let _guard = server
            .mock_set_room_account_data(RoomAccountDataEventType::MarkedUnread)
            .ok()
            .expect(1)
            .mount_as_scoped()
            .await;
        room.set_unread_flag(true).await.unwrap();
    }

    // Unsetting the room as unread is a no-op.
    room.set_unread_flag(false).await.unwrap();

    // Now we mark the room as unread.
    let f = EventFactory::new();
    server
        .sync_room(&client, JoinedRoomBuilder::default().add_account_data(f.marked_unread(true)))
        .await;
    assert!(room.is_marked_unread());

    // Unsetting the room as unread makes a request.
    {
        let _guard = server
            .mock_set_room_account_data(RoomAccountDataEventType::MarkedUnread)
            .ok()
            .expect(1)
            .mount_as_scoped()
            .await;
        room.set_unread_flag(false).await.unwrap();
    }

    // Setting the room as unread is a no-op.
    room.set_unread_flag(true).await.unwrap();
}

#[async_test]
async fn test_kick_user() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_kick_user().ok().expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.kick_user(User::Bob.into(), None).await.unwrap();
}

#[async_test]
async fn test_send_single_receipt() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_send_receipt(ReceiptType::Read).ok().mock_once().mount().await;

    // Initial sync with our test room.
    let room = server.sync_default_joined_room(&client).await;

    room.send_single_receipt(
        ReceiptType::Read,
        ReceiptThread::Unthreaded,
        owned_event_id!("$xxxxxx:example.org"),
    )
    .await
    .unwrap();
}

#[async_test]
async fn test_send_single_receipt_with_unread_flag() {
    let event_id = owned_event_id!("$xxxxxx:example.org");

    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_send_receipt(ReceiptType::Read).ok().expect(2).mount().await;

    // Initial sync with our test room, marked unread.
    let f = EventFactory::new();
    let room = server
        .sync_room(&client, JoinedRoomBuilder::default().add_account_data(f.marked_unread(true)))
        .await;
    assert!(room.is_marked_unread());

    // An unthreaded receipt triggers a marked unread update.
    {
        let _guard = server
            .mock_set_room_account_data(RoomAccountDataEventType::MarkedUnread)
            .ok()
            .mock_once()
            .mount_as_scoped()
            .await;

        room.send_single_receipt(ReceiptType::Read, ReceiptThread::Unthreaded, event_id.clone())
            .await
            .unwrap();
    }

    // A threaded read receipt update doesn't trigger a marked unread update.
    room.send_single_receipt(ReceiptType::Read, ReceiptThread::Main, event_id).await.unwrap();
}

#[async_test]
async fn test_send_multiple_receipts() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_send_read_markers().ok().mock_once().mount().await;

    // Initial sync with our test room.
    let room = server.sync_default_joined_room(&client).await;

    let receipts = Receipts::new().fully_read_marker(owned_event_id!("$xxxxxx:example.org"));
    room.send_multiple_receipts(receipts).await.unwrap();
}

#[async_test]
async fn test_send_multiple_receipts_with_unread_flag() {
    let event_id = owned_event_id!("$xxxxxx:example.org");

    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_send_read_markers().ok().mock_once().mount().await;
    server
        .mock_set_room_account_data(RoomAccountDataEventType::MarkedUnread)
        .ok()
        .mock_once()
        .mount()
        .await;

    // Initial sync with our test room, marked unread.
    let f = EventFactory::new();
    let room = server
        .sync_room(&client, JoinedRoomBuilder::default().add_account_data(f.marked_unread(true)))
        .await;
    assert!(room.is_marked_unread());

    // Sending receipts triggers a marked unread update.
    room.send_multiple_receipts(Receipts::new().public_read_receipt(event_id.clone()))
        .await
        .unwrap();
}

#[async_test]
async fn test_typing_notice() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_update_typing().ok().expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.typing_notice(true).await.unwrap();
}

#[async_test]
async fn test_room_state_event_send() {
    use ruma::events::room::member::{MembershipState, RoomMemberEventContent};

    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let event_id = owned_event_id!("$h29iv0s8:example.com");

    server.mock_room_send_state().ok(event_id.clone()).expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    let avatar_url = mxc_uri!("mxc://example.org/avA7ar");
    let member_event = assign!(RoomMemberEventContent::new(MembershipState::Join), {
        avatar_url: Some(avatar_url.to_owned())
    });
    let response = room.send_state_event_for_key(User::Alice.as_str(), member_event).await.unwrap();
    assert_eq!(response.event_id, event_id);
}

#[async_test]
async fn test_room_message_send() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let event_id = event_id!("$h29iv0s8:example.com");

    server.mock_room_send().ok(event_id).mount().await;
    server.mock_room_state_encryption().plain().mount().await;

    let room = server.sync_default_joined_room(&client).await;

    let content = RoomMessageEventContent::text_plain("Hello world");
    let txn_id = TransactionId::new();
    let response = room.send(content).with_transaction_id(txn_id).await.unwrap().response;

    assert_eq!(response.event_id, event_id);
}

#[async_test]
async fn test_room_redact() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room = server.sync_default_joined_room(&client).await;

    let event_id = event_id!("$h29iv0s8:example.com");
    server.mock_room_redact().ok(event_id).mock_once().mount().await;

    let txn_id = TransactionId::new();
    let reason = Some("Indecent material");
    let response =
        room.redact(event_id!("$xxxxxxxx:example.com"), reason, Some(txn_id)).await.unwrap();

    assert_eq!(response.event_id, event_id);
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_fetch_members_deduplication() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room = server.sync_default_joined_room(&client).await;

    // We don't need any members, we're just checking if we're correctly
    // deduplicating calls to the method.
    server.mock_get_members().ok(Vec::new()).mock_once().mount().await;

    let mut tasks = Vec::new();

    // Create N tasks that try to fetch the members.
    for _ in 0..5 {
        #[allow(unknown_lints, clippy::redundant_async_block)] // false positive
        let task = spawn({
            let room = room.clone();
            async move { room.sync_members().await }
        });

        tasks.push(task);
    }

    // Wait on all of them at once.
    join_all(tasks).await;
}

#[async_test]
async fn test_set_name() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room = server.sync_default_joined_room(&client).await;

    let name = "The room name";

    server
        .mock_room_send_state()
        .for_type(StateEventType::RoomName)
        .for_key("".into())
        .body_matches_partial_json(json!({
            "name": name,
        }))
        .ok(owned_event_id!("$newroomname"))
        .expect(1)
        .mount()
        .await;

    room.set_name(name.to_owned()).await.unwrap();
}

#[async_test]
async fn test_report_content() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_report_room_event().ok().expect(1).mount().await;
    let room = server.sync_default_joined_room(&client).await;

    let event_id = owned_event_id!("$offensive_event");
    room.report_content(event_id, Some("I am offended".to_owned())).await.unwrap();
}

#[async_test]
async fn test_subscribe_to_typing_notifications() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let typing_sequences: Arc<Mutex<Vec<Vec<OwnedUserId>>>> = Arc::new(Mutex::new(Vec::new()));
    // The expected typing sequences that we will receive, note that the current
    // user_id is filtered out.
    let asserted_typing_sequences = vec![vec![User::Alice, User::Bob], vec![]];

    // Initial sync with our test room.
    let room = server.sync_default_joined_room(&client).await;

    // Send to typing notification
    let join_handle = spawn({
        let typing_sequences = Arc::clone(&typing_sequences);
        async move {
            let (_drop_guard, mut subscriber) = room.subscribe_to_typing_notifications();

            while let Ok(typing_user_ids) = subscriber.recv().await {
                let mut typing_sequences = typing_sequences.lock().unwrap();
                typing_sequences.push(typing_user_ids);

                // When we have received 2 typing notifications, we can stop
                // listening.
                if typing_sequences.len() == 2 {
                    break;
                }
            }
        }
    });

    // Then send a typing notification with 3 users typing, including the
    // current user.
    let f = EventFactory::new();
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_typing(f.typing(vec![
                User::Alice,
                User::Bob,
                User::Default,
            ])),
        )
        .await;

    // Then send a typing notification with no user typing
    server.sync_room(&client, JoinedRoomBuilder::default().add_typing(f.typing::<User>([]))).await;

    join_handle.await.unwrap();
    assert_eq!(*typing_sequences.lock().unwrap(), asserted_typing_sequences);
}

#[async_test]
async fn test_get_suggested_user_role() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let creator = User::Alice;
    let f = EventFactory::new().sender(creator);

    let room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_state_bulk([
                f.create(creator, RoomVersionId::V10).into(),
                f.power_levels().set_users([(creator, 100)]).into(),
            ]),
        )
        .await;

    let role_admin = room.get_suggested_user_role(creator.into()).await.unwrap();
    assert_eq!(role_admin, RoomMemberRole::Administrator);

    // This user either does not exist in the room or has no special role
    let role_unknown = room.get_suggested_user_role(User::Carol.into()).await.unwrap();
    assert_eq!(role_unknown, RoomMemberRole::User);
}

#[async_test]
async fn test_get_power_level_for_user() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let creator = User::Alice;
    let f = EventFactory::new().sender(creator);

    let room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_state_bulk([
                f.create(creator, RoomVersionId::V10).into(),
                f.power_levels().set_users([(creator, 100)]).into(),
            ]),
        )
        .await;

    let power_level_admin = room.get_user_power_level(creator.into()).await.unwrap();
    assert_eq!(power_level_admin, int!(100));

    // This user either does not exist in the room or has no special power level
    let power_level_unknown = room.get_user_power_level(User::Carol.into()).await.unwrap();
    assert_eq!(power_level_unknown, int!(0));
}

#[async_test]
async fn test_get_users_with_power_levels() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let creator = User::Alice;
    let moderator = User::Bob;
    let f = EventFactory::new().sender(creator);

    let room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_state_bulk([
                f.create(creator, RoomVersionId::V10).into(),
                f.power_levels().set_users([(creator, 100), (moderator, 50)]).into(),
            ]),
        )
        .await;

    let users_with_power_levels = room.users_with_power_levels().await;
    assert_eq!(users_with_power_levels.len(), 2);
    assert_eq!(users_with_power_levels[creator.as_str()], 100);
    assert_eq!(users_with_power_levels[moderator.as_str()], 50);
}

#[async_test]
async fn test_get_users_with_power_levels_is_empty_if_power_level_info_is_not_available() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    // The room doesn't have any power level info
    let room = server.sync_default_joined_room(&client).await;

    assert!(room.users_with_power_levels().await.is_empty());
}

#[async_test]
async fn test_reset_power_levels() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let creator = User::Alice;
    let f = EventFactory::new().sender(creator);

    let room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_state_bulk([
                f.create(creator, RoomVersionId::V10).into(),
                f.power_levels()
                    .set_users([(creator, 100)])
                    .set_events([(TimelineEventType::RoomAvatar, 100)])
                    .into(),
            ]),
        )
        .await;

    server
        .mock_room_send_state()
        .for_type(StateEventType::RoomPowerLevels)
        .for_key(String::new())
        .body_matches_partial_json(json!({
            "events": {
                // 'm.room.avatar' was 100 initially, if we receive a value '50', the reset worked
                "m.room.avatar": 50,
            },
        }))
        .ok(event_id!("$newpowerlevels"))
        .expect(1)
        .mount()
        .await;

    let initial_power_levels = room.power_levels().await.unwrap();
    assert_eq!(initial_power_levels.events[&TimelineEventType::RoomAvatar], int!(100));

    room.reset_power_levels().await.unwrap();
}

#[async_test]
async fn test_is_direct_invite_by_3pid() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = TestRoom::Default;
    let third_party_id = "invited@localhost.com";

    server
        .mock_sync()
        .ok_and_run(&client, |sync_builder| {
            sync_builder.add_joined_room(JoinedRoomBuilder::default()).add_global_account_data(
                EventFactory::new().direct().add_user(third_party_id, room_id),
            );
        })
        .await;

    let room = client.get_room(room_id.into()).unwrap();
    assert!(room.is_direct().await.unwrap());
    assert!(room.direct_targets().contains(third_party_id));
}

#[async_test]
async fn test_make_reply_event_doesnt_require_event_cache() {
    // Even if we don't have enabled the event cache, we'll resort to using the
    // /event query to get details on an event.

    let mock = MatrixMockServer::new().await;
    let client = mock.client_builder().build().await;
    let user_id = client.user_id().unwrap();

    let room = mock.sync_default_joined_room(&client).await;

    let event_id = event_id!("$1");
    let f = EventFactory::new();
    mock.mock_room_event()
        .ok(f.text_msg("hi").event_id(event_id).sender(user_id).default_room().into_event())
        .expect(1)
        .named("/event")
        .mount()
        .await;

    let new_content = RoomMessageEventContentWithoutRelation::text_plain("uh i mean bonjour");

    // make_edit_event works, even if the event cache hasn't been enabled.
    room.make_edit_event(event_id, EditedContent::RoomMessage(new_content)).await.unwrap();
}

#[async_test]
async fn test_enable_encryption_doesnt_stay_unknown() {
    let mock = MatrixMockServer::new().await;
    let client = mock.client_builder().build().await;

    let room = mock.sync_default_joined_room(&client).await;

    assert_matches!(room.encryption_state(), EncryptionState::Unknown);

    mock.mock_room_state_encryption().plain().mount().await;
    mock.mock_set_room_state_encryption().ok(event_id!("$1")).mount().await;

    assert_matches!(room.latest_encryption_state().await.unwrap(), EncryptionState::NotEncrypted);

    room.enable_encryption().await.expect("enabling encryption should work");

    mock.verify_and_reset().await;
    mock.mock_room_state_encryption().encrypted().mount().await;

    assert_matches!(room.encryption_state(), EncryptionState::Unknown);

    assert!(room.latest_encryption_state().await.unwrap().is_encrypted());
    assert_matches!(room.encryption_state(), EncryptionState::Encrypted);
}

#[cfg(feature = "experimental-encrypted-state-events")]
#[async_test]
async fn test_enable_state_encryption_doesnt_stay_unknown() {
    let mock = MatrixMockServer::new().await;
    let client = mock.client_builder().build().await;

    let room = mock.sync_default_joined_room(&client).await;

    assert_matches!(room.encryption_state(), EncryptionState::Unknown);

    mock.mock_room_state_encryption().plain().mount().await;
    mock.mock_set_room_state_encryption().ok(event_id!("$1")).mount().await;

    assert_matches!(room.latest_encryption_state().await.unwrap(), EncryptionState::NotEncrypted);

    room.enable_encryption_with_state_event_encryption()
        .await
        .expect("enabling encryption should work");

    mock.verify_and_reset().await;
    mock.mock_room_state_encryption().state_encrypted().mount().await;

    assert_matches!(room.encryption_state(), EncryptionState::Unknown);

    assert!(room.latest_encryption_state().await.unwrap().is_state_encrypted());
    assert_matches!(room.encryption_state(), EncryptionState::StateEncrypted);
}

#[async_test]
async fn test_subscribe_to_knock_requests() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_room_state_encryption().plain().mount().await;

    let f = EventFactory::new().default_room();

    let user_id = User::Alice;
    let knock_event_id = event_id!("$alice-knock:b.c");
    let knock_event =
        f.member(user_id).membership(MembershipState::Knock).event_id(knock_event_id).into_raw();

    server.mock_get_members().ok(vec![knock_event]).mock_once().mount().await;

    let room = server.sync_default_joined_room(&client).await;
    let (stream, handle) = room.subscribe_to_knock_requests().await.unwrap();

    let mut stream = pin!(stream);

    // We receive an initial knock request from Alice
    let initial = assert_next_with_timeout!(stream, 1000);
    assert_eq!(initial.len(), 1);

    let knock_request = &initial[0];
    assert_eq!(knock_request.event_id, knock_event_id);
    assert!(!knock_request.is_seen);

    // We then mark the knock request as seen
    room.mark_knock_requests_as_seen(&[user_id.into()]).await.unwrap();

    // Now it's received again as seen
    let seen = assert_next_with_timeout!(stream, 1000);
    assert_eq!(initial.len(), 1);
    let seen_knock = &seen[0];
    assert_eq!(seen_knock.event_id, knock_event_id);
    assert!(seen_knock.is_seen);

    // If we then receive a new member event for Alice that's not 'knock'
    let joined_room_builder = JoinedRoomBuilder::default()
        .add_state_bulk(vec![f.member(user_id).membership(MembershipState::Invite).into()]);
    server.sync_room(&client, joined_room_builder).await;

    // The knock requests are now empty because we have new member events
    let updated_requests = assert_next_with_timeout!(stream, 1000);
    assert!(updated_requests.is_empty());

    // And it's emitted again because the seen id value has changed
    let updated_requests = assert_next_with_timeout!(stream);
    assert!(updated_requests.is_empty());

    // There should be no other knock requests
    assert_pending!(stream);

    // The seen knock request id is no longer there because the associated knock
    // request doesn't exist anymore
    let seen_knock_request_ids = room
        .get_seen_knock_request_ids()
        .await
        .expect("could not get current seen knock request ids");
    assert!(seen_knock_request_ids.is_empty());

    handle.abort();
}

#[async_test]
async fn test_subscribe_to_knock_requests_reloads_members_on_limited_sync() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_room_state_encryption().plain().mount().await;

    let f = EventFactory::new().default_room();

    let user_id = User::Alice;
    let knock_event = f.member(user_id).membership(MembershipState::Knock).into_raw();

    server
        .mock_get_members()
        .ok(vec![knock_event])
        // The endpoint will be called twice:
        //
        // 1. For the initial loading of room members.
        // 2. When a gappy (limited) sync is received.
        .expect(2)
        .mount()
        .await;

    let room = server.sync_default_joined_room(&client).await;
    let (stream, handle) = room.subscribe_to_knock_requests().await.unwrap();

    let mut stream = pin!(stream);

    // We receive an initial knock request from Alice
    let initial = assert_next_with_timeout!(stream, 500);
    assert!(!initial.is_empty());

    // This limited sync should trigger a new emission of knock requests, with a
    // reloading of the room members
    server.sync_room(&client, JoinedRoomBuilder::default().set_timeline_limited()).await;

    // We should receive a new list of knock requests
    assert_next_with_timeout!(stream, 500);

    // There should be no other knock requests
    assert_pending!(stream);

    handle.abort();
}

#[async_test]
async fn test_remove_outdated_seen_knock_requests_ids_when_membership_changed() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_room_state_encryption().plain().mount().await;

    let f = EventFactory::new().default_room();

    let user_id = User::Alice;
    let knock_event_id = event_id!("$alice-knock:b.c");
    let knock_event =
        f.member(user_id).membership(MembershipState::Knock).event_id(knock_event_id).into();

    // When syncing the room, we'll have a knock request coming from alice
    let room = server
        .sync_room(&client, JoinedRoomBuilder::default().add_state_bulk(vec![knock_event]))
        .await;

    // We then mark the knock request as seen
    room.mark_knock_requests_as_seen(&[user_id.into()]).await.unwrap();

    // Now it's received again as seen
    let seen = room.get_seen_knock_request_ids().await.unwrap();
    assert_eq!(seen.len(), 1);

    // If we then load the members again and the previously knocking member is
    // in another state now
    let joined_event = f.member(user_id).membership(MembershipState::Join).into_raw();

    server.mock_get_members().ok(vec![joined_event]).mock_once().mount().await;

    room.mark_members_missing();
    room.sync_members().await.expect("could not reload room members");

    // Calling remove outdated seen knock request ids will remove the seen id
    room.remove_outdated_seen_knock_requests_ids()
        .await
        .expect("could not remove outdated seen knock request ids");

    let seen = room.get_seen_knock_request_ids().await.unwrap();
    assert!(seen.is_empty());
}

#[async_test]
async fn test_remove_outdated_seen_knock_requests_ids_when_we_have_an_outdated_knock() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_room_state_encryption().plain().mount().await;

    let f = EventFactory::new().default_room();

    let user_id = User::Alice;
    let knock_event_id = event_id!("$alice-knock:b.c");
    let knock_event =
        f.member(user_id).membership(MembershipState::Knock).event_id(knock_event_id).into();

    // When syncing the room, we'll have a knock request coming from alice
    let room = server
        .sync_room(&client, JoinedRoomBuilder::default().add_state_bulk(vec![knock_event]))
        .await;

    // We then mark the knock request as seen
    room.mark_knock_requests_as_seen(&[user_id.into()]).await.unwrap();

    // Now it's received again as seen
    let seen = room.get_seen_knock_request_ids().await.unwrap();
    assert_eq!(seen.len(), 1);

    // If we then load the members again and the previously knocking member has
    // a different event id
    let knock_event = f
        .member(user_id)
        .membership(MembershipState::Knock)
        .event_id(event_id!("$knock-2:b.c"))
        .into_raw();

    server.mock_get_members().ok(vec![knock_event]).mock_once().mount().await;

    room.mark_members_missing();
    room.sync_members().await.expect("could not reload room members");

    // Calling remove outdated seen knock request ids will remove the seen id
    room.remove_outdated_seen_knock_requests_ids()
        .await
        .expect("could not remove outdated seen knock request ids");

    let seen = room.get_seen_knock_request_ids().await.unwrap();
    assert!(seen.is_empty());
}

#[async_test]
async fn test_subscribe_to_knock_requests_clears_seen_ids_on_member_reload() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    server.mock_room_state_encryption().plain().mount().await;

    let f = EventFactory::new().default_room();

    let user_id = User::Alice;
    let knock_event_id = event_id!("$alice-knock:b.c");
    let knock_event =
        f.member(user_id).membership(MembershipState::Knock).event_id(knock_event_id).into_raw();

    server.mock_get_members().ok(vec![knock_event]).mock_once().mount().await;

    let room = server.sync_default_joined_room(&client).await;
    let (stream, handle) = room.subscribe_to_knock_requests().await.unwrap();

    let mut stream = pin!(stream);

    // We receive an initial knock request from Alice
    let initial = assert_next_with_timeout!(stream, 100);
    assert_eq!(initial.len(), 1);

    let knock_request = &initial[0];
    assert_eq!(knock_request.event_id, knock_event_id);
    assert!(!knock_request.is_seen);

    // We then mark the knock request as seen
    room.mark_knock_requests_as_seen(&[user_id.into()]).await.unwrap();

    // Now it's received again as seen
    let seen = assert_next_with_timeout!(stream, 100);
    assert_eq!(seen.len(), 1);
    let seen_knock = &seen[0];
    assert_eq!(seen_knock.event_id, knock_event_id);
    assert!(seen_knock.is_seen);

    // If we then load the members again and the previously knocking member is
    // in another state now
    let joined_event = f.member(user_id).membership(MembershipState::Join).into_raw();

    server.mock_get_members().ok(vec![joined_event]).mock_once().mount().await;

    room.mark_members_missing();
    room.sync_members().await.expect("could not reload room members");

    // The knock requests are now empty because we have new member events
    let updated_requests = assert_next_with_timeout!(stream, 100);
    assert!(updated_requests.is_empty());

    // There should be no other knock requests
    assert_pending!(stream);

    // Give some time for the seen ids purging to be done
    sleep(Duration::from_millis(100)).await;

    // The seen knock request id is no longer there because the associated knock
    // request doesn't exist anymore
    let seen_knock_request_ids = room
        .get_seen_knock_request_ids()
        .await
        .expect("could not get current seen knock request ids");
    assert!(seen_knock_request_ids.is_empty());

    handle.abort();
}

#[async_test]
async fn test_room_member_updates_sender_on_full_member_reload() {
    use assert_matches::assert_matches;
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room = server.sync_default_joined_room(&client).await;

    let mut receiver = room.room_member_updates_sender.subscribe();
    assert!(receiver.is_empty());

    // When loading the full room member list
    let user_id = User::Alice;
    let joined_event = EventFactory::new()
        .default_room()
        .member(user_id)
        .membership(MembershipState::Join)
        .into_raw();
    server.mock_get_members().ok(vec![joined_event]).mock_once().mount().await;
    room.sync_members().await.expect("could not reload room members");

    // The member updates sender emits a full reload
    let next = assert_recv_with_timeout!(receiver, 100);
    assert_matches!(next, RoomMembersUpdate::FullReload);
}

#[async_test]
async fn test_room_member_updates_sender_on_partial_members_update() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let room = server.sync_default_joined_room(&client).await;

    let mut receiver = room.room_member_updates_sender.subscribe();
    assert!(receiver.is_empty());

    // When loading a few room member updates
    let user_id = User::Alice;
    let joined_event =
        EventFactory::new().default_room().member(user_id).membership(MembershipState::Join).into();
    server
        .sync_room(&client, JoinedRoomBuilder::default().add_state_bulk(vec![joined_event]))
        .await;

    // The member updates sender emits a partial update with the user ids of the
    // members
    let next = assert_recv_with_timeout!(receiver, 100);
    assert_let!(RoomMembersUpdate::Partial { user_ids, power_levels_changed: false } = next);
    assert_eq!(user_ids, BTreeSet::from([user_id.into()]));
}

#[async_test]
async fn test_room_member_updates_sender_on_any_member_event() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let f = EventFactory::new().default_room();

    // Given a room where Alice is joined, whose members updates are subscribed
    // to.
    let room = server
        .sync_room(&client, JoinedRoomBuilder::default().add_state_event(f.member(User::Alice)))
        .await;

    let mut receiver = room.room_member_updates_sender.subscribe();
    assert!(receiver.is_empty());

    // When Alice changes her display name.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default()
                .add_state_event(f.member(User::Alice).display_name("Alice")),
        )
        .await;

    // Then a partial update with her user ID is sent.
    let next = assert_recv_with_timeout!(receiver, 100);
    assert_let!(RoomMembersUpdate::Partial { user_ids, power_levels_changed: false } = next);
    assert_eq!(user_ids, BTreeSet::from([User::Alice.into()]));
    assert!(receiver.is_empty());

    // When Alice leaves.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default()
                .add_state_event(f.member(User::Alice).membership(MembershipState::Leave)),
        )
        .await;

    // Then a partial update with her user ID is sent.
    let next = assert_recv_with_timeout!(receiver, 100);
    assert_let!(RoomMembersUpdate::Partial { user_ids, power_levels_changed: false } = next);
    assert_eq!(user_ids, BTreeSet::from([User::Alice.into()]));
    assert!(receiver.is_empty());

    // When Bob joins, reported through `state_after`.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().use_state_after().add_state_event(f.member(User::Bob)),
        )
        .await;

    // Then a partial update with his user ID is sent.
    let next = assert_recv_with_timeout!(receiver, 100);
    assert_let!(RoomMembersUpdate::Partial { user_ids, power_levels_changed: false } = next);
    assert_eq!(user_ids, BTreeSet::from([User::Bob.into()]));
    assert!(receiver.is_empty());

    // When a sync contains no member events.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_timeline_event(f.text_msg("hi").sender(User::Bob)),
        )
        .await;

    // Then nothing is sent.
    assert!(receiver.is_empty());
}

#[async_test]
async fn test_room_member_updates_sender_on_power_levels_event() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let f = EventFactory::new().default_room();

    // Given a room whose members updates are subscribed to.
    let room = server.sync_default_joined_room(&client).await;

    let mut receiver = room.room_member_updates_sender.subscribe();
    assert!(receiver.is_empty());

    // When the power levels change.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_state_event(
                f.power_levels().set_users([(User::Alice, 100)]).sender(User::Alice),
            ),
        )
        .await;

    // Then a partial update with the power levels flag is sent.
    let next = assert_recv_with_timeout!(receiver, 100);
    assert_let!(RoomMembersUpdate::Partial { user_ids, power_levels_changed: true } = next);
    assert!(user_ids.is_empty());
    assert!(receiver.is_empty());

    // When Bob joins and the power levels change in the same sync.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::default()
                .add_state_event(f.member(User::Bob))
                .add_state_event(f.power_levels().set_users([(User::Bob, 50)]).sender(User::Alice)),
        )
        .await;

    // Then a single partial update is sent to cover both changes.
    let next = assert_recv_with_timeout!(receiver, 100);
    assert_let!(RoomMembersUpdate::Partial { user_ids, power_levels_changed: true } = next);
    assert_eq!(user_ids, BTreeSet::from([User::Bob.into()]));
    assert!(receiver.is_empty());
}

#[cfg(feature = "unstable-msc4536")]
#[async_test]
async fn test_room_member_updates_sender_on_global_profile_update() {
    let server = MatrixMockServer::new().await;
    server
        .mock_versions()
        .with_versions(vec!["v1.16"])
        .with_profiles_sliding_sync_extension()
        .with_query_profiles()
        .ok()
        .named("versions")
        .mount()
        .await;
    let client = server.client_builder().no_server_versions().build().await;

    let alice = User::Alice;
    let bob = User::Bob;

    // Given a room where Alice is joined, and another room where only Bob is,
    // whose members updates are subscribed to.
    let f = EventFactory::new().default_room();
    let room = server
        .sync_room(&client, JoinedRoomBuilder::default().add_state_event(f.member(alice)))
        .await;

    let other_room_id = room_id!("!other:example.org");
    let f = EventFactory::new().room(other_room_id);
    let other_room = server
        .sync_room(&client, JoinedRoomBuilder::new(other_room_id).add_state_event(f.member(bob)))
        .await;

    let mut receiver = room.room_member_updates_sender.subscribe();
    let other_receiver = other_room.room_member_updates_sender.subscribe();

    server
        .mock_query_profiles()
        .expect_users(&[alice.into()])
        .ok_with_profiles(vec![(
            alice.into(),
            vec![ProfileFieldValue::DisplayName("Alice".to_owned())],
        )])
        .mock_once()
        .mount()
        .await;

    // When Alice's global profile is fetched.
    room.fetch_missing_global_profiles_in_background().await.unwrap();

    // Then the room she is in gets a partial update with her user ID.
    let next = assert_recv_with_timeout!(receiver, 1000);
    assert_let!(RoomMembersUpdate::Partial { user_ids, power_levels_changed: false } = next);
    assert_eq!(user_ids, BTreeSet::from([alice.into()]));
    assert!(receiver.is_empty());

    // But the room she isn't in gets nothing.
    assert!(other_receiver.is_empty());
}

#[async_test]
async fn test_report_room() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().server_versions(vec![MatrixVersion::V1_13]).build().await;
    let reason = "this makes me sad";

    server.mock_report_room().with_reason(reason).ok().expect(1).mount().await;

    let room = server.sync_default_joined_room(&client).await;

    room.report_room(reason.to_owned()).await.unwrap();
}

#[async_test]
async fn test_set_own_member_display_name() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let user_id = client.user_id().unwrap();
    let f = EventFactory::new();

    let existing_name = "Old Name";
    let existing_avatar_url = mxc_uri!("mxc://example.org/avA7ar");

    // Given a room with an existing member event for the current user.
    let room = server
        .sync_room(
            &client,
            JoinedRoomBuilder::default().add_state_event(
                f.member(user_id).display_name(existing_name).avatar_url(existing_avatar_url),
            ),
        )
        .await;

    // When setting a new display name.
    let new_name = "New Name";

    // Then the user's display name is updated without changing the avatar URL.
    server
        .mock_room_send_state()
        .for_type(StateEventType::RoomMember)
        .for_key(user_id.into())
        .body_matches_partial_json(json!({
            "displayname": new_name,
            "avatar_url": existing_avatar_url,
            "membership": "join"
        }))
        .ok(owned_event_id!("$newroommember"))
        .expect(1)
        .mount()
        .await;

    room.set_own_member_display_name(Some(new_name.to_owned())).await.unwrap();
}

#[cfg(feature = "unstable-msc4354")]
#[async_test]
async fn test_send_sticky_event() {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room = server.sync_default_joined_room(&client).await;

    server.mock_room_state_encryption().plain().mount().await;

    // A raw sticky event carries the duration as a query parameter.
    server
        .mock_room_send()
        .for_type("m.rtc.member".into())
        .body_matches_partial_json(json!({ "msc4354_sticky_key": "laptop" }))
        .with_sticky_duration(Duration::from_secs(300))
        .ok(event_id!("$sticky"))
        .mock_once()
        .mount()
        .await;

    let result = room
        .send_raw(
            "m.rtc.member",
            json!({ "msc4354_sticky_key": "laptop", "application": "m.call" }),
        )
        .with_sticky_duration(Duration::from_secs(300))
        .await
        .unwrap();
    assert_eq!(result.response.event_id, event_id!("$sticky"));

    // So does a typed one.
    server
        .mock_room_send()
        .for_type("m.room.message".into())
        .with_sticky_duration(Duration::from_secs(60))
        .ok(event_id!("$sticky_message"))
        .mock_once()
        .mount()
        .await;

    let result = room
        .send(RoomMessageEventContent::text_plain("hello"))
        .with_sticky_duration(Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(result.response.event_id, event_id!("$sticky_message"));

    // A duration beyond what MSC4354 allows is clamped to one hour.
    server
        .mock_room_send()
        .for_type("m.room.message".into())
        .with_sticky_duration(Duration::from_secs(3600))
        .ok(event_id!("$sticky_clamped"))
        .mock_once()
        .mount()
        .await;

    let result = room
        .send(RoomMessageEventContent::text_plain("hello"))
        .with_sticky_duration(Duration::from_secs(7200))
        .await
        .unwrap();
    assert_eq!(result.response.event_id, event_id!("$sticky_clamped"));

    // An event that isn't marked sticky carries no duration.
    server
        .mock_room_send()
        .for_type("m.room.message".into())
        .without_sticky_duration()
        .ok(event_id!("$regular"))
        .mock_once()
        .mount()
        .await;

    let result = room.send(RoomMessageEventContent::text_plain("hello")).await.unwrap();
    assert_eq!(result.response.event_id, event_id!("$regular"));
}

#[cfg(feature = "unstable-msc4536")]
#[async_test]
async fn test_fetch_missing_global_profiles_in_background() {
    let server = MatrixMockServer::new().await;
    server
        .mock_versions()
        .with_versions(vec!["v1.16"])
        .with_profiles_sliding_sync_extension()
        .with_query_profiles()
        .ok()
        .named("versions")
        .mount()
        .await;
    let client = server.client_builder().no_server_versions().build().await;
    let mut profile_updates = client.subscribe_to_global_profile_updates();

    let alice = User::Alice;
    let bob = User::Bob;
    let factory = EventFactory::new().default_room();

    // Given a room whose members are loaded through `/members`, where Alice is
    // joined and Bob has left.
    let room = server.sync_default_joined_room(&client).await;
    server
        .mock_get_members()
        .ok(vec![
            factory.member(alice).membership(MembershipState::Join).into_raw(),
            factory.member(bob).membership(MembershipState::Leave).into_raw(),
        ])
        .mock_once()
        .mount()
        .await;
    room.sync_members().await.unwrap();

    server
        .mock_query_profiles()
        .expect_users(&[alice.into()])
        .ok_with_profiles(vec![(
            alice.into(),
            vec![ProfileFieldValue::DisplayName("Alice".to_owned())],
        )])
        .mock_once()
        .mount()
        .await;

    // When fetching the members' missing global profiles in the background.
    room.fetch_missing_global_profiles_in_background().await.unwrap();

    // Then only Alice is queried, as Bob has left (verified by the mock on
    // drop).
    let updated = assert_recv_with_timeout!(profile_updates, 1000);
    assert_eq!(updated, BTreeSet::from([alice.into()]));

    // And Alice's global profile is stored, with subscribers notified.
    let profile = client.state_store().get_global_profile(alice.into()).await.unwrap().unwrap();
    assert_eq!(profile.get("displayname"), Some(&json!("Alice")));
}

#[cfg(feature = "unstable-msc4536")]
#[async_test]
async fn test_fetch_missing_global_profiles_in_background_requires_server_support() {
    let server = MatrixMockServer::new().await;

    // Given a homeserver that syncs global profiles, but doesn't support
    // fetching multiple profiles.
    server
        .mock_versions()
        .with_versions(vec!["v1.16"])
        .with_profiles_sliding_sync_extension()
        .ok()
        .named("versions")
        .mount()
        .await;
    let client = server.client_builder().no_server_versions().build().await;
    let room = server.sync_default_joined_room(&client).await;

    // Then no profiles are fetched.
    server.mock_query_profiles().ok_with_profiles(vec![]).never().mount().await;

    // When fetching the members' missing global profiles in the background.
    room.fetch_missing_global_profiles_in_background().await.unwrap();
    sleep(Duration::from_millis(100)).await;
}
