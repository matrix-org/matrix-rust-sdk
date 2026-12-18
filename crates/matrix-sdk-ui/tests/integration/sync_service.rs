// Copyright 2023 The Matrix.org Foundation C.I.C.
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
// See the License for that specific language governing permissions and
// limitations under the License.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use assert_matches::assert_matches;
use matrix_sdk::{assert_next_matches_with_timeout, test_utils::mocks::MatrixMockServer};
use matrix_sdk_test::async_test;
use matrix_sdk_ui::sync_service::{State, SyncService};
use ruma::presence::PresenceState;
use serde_json::json;
use stream_assert::{assert_next_matches, assert_pending};
use tokio::{sync::Notify, time::timeout};
use wiremock::{Match as _, Mock, MockGuard, MockServer, Request, ResponseTemplate};

use crate::sliding_sync::{
    PartialSlidingSyncRequest, SlidingSyncMatcher, assert_sliding_sync_presence_for_conn_ids,
};

/// Sets up a sliding sync server that use different `pos` values for the
/// encryption and the room sync.
async fn setup_mocking_sliding_sync_server(
    server: &MockServer,
    encryption_pos: Arc<Mutex<i32>>,
    room_pos: Arc<Mutex<i32>>,
) -> MockGuard {
    Mock::given(SlidingSyncMatcher)
        .respond_with(move |request: &Request| {
            let partial_request: PartialSlidingSyncRequest = request.body_json().unwrap();
            // Repeat the transaction id in the response, to validate sticky
            // parameters.
            let mut pos = match partial_request.conn_id.as_deref() {
                Some("encryption") => encryption_pos.lock().unwrap(),
                Some("room-list") => room_pos.lock().unwrap(),
                _ => panic!("unexpected conn id {:?}", partial_request.conn_id),
            };

            *pos += 1;
            let pos_as_str = (*pos).to_string();

            ResponseTemplate::new(200)
                .set_body_json(json!({
                    "txn_id": partial_request.txn_id,
                    "pos": pos_as_str
                }))
                .set_delay(Duration::from_millis(50))
        })
        .mount_as_scoped(server)
        .await
}

#[async_test]
async fn test_sync_service_state() -> anyhow::Result<()> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let encryption_pos = Arc::new(Mutex::new(0));
    let room_pos = Arc::new(Mutex::new(0));
    let guard =
        setup_mocking_sliding_sync_server(&server, encryption_pos.clone(), room_pos.clone()).await;

    let sync_service = SyncService::builder(client).build().await.unwrap();

    let mut state_stream = sync_service.state();

    // At first, the sync service is sleeping.
    assert_matches!(state_stream.get(), State::Idle);
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!sync_service.is_supervisor_running().await);
    assert!(sync_service.try_get_encryption_sync_permit().is_some());

    // After starting, the sync service is, well, running.
    sync_service.start().await;
    assert_next_matches!(state_stream, State::Running);
    assert!(sync_service.is_supervisor_running().await);
    assert!(sync_service.try_get_encryption_sync_permit().is_none());

    // Restarting while started doesn't change the current state.
    sync_service.start().await;
    assert_pending!(state_stream);
    assert!(sync_service.is_supervisor_running().await);
    assert!(sync_service.try_get_encryption_sync_permit().is_none());

    // Let the server respond a few times.
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The permit is still held while the encryption sync is running.
    assert!(sync_service.try_get_encryption_sync_permit().is_none());

    // Pausing will stop both syncs, after a bit of delay.
    sync_service.stop().await;
    assert_next_matches!(state_stream, State::Idle);
    assert!(!sync_service.is_supervisor_running().await);
    assert!(sync_service.try_get_encryption_sync_permit().is_some());

    let mut num_encryption_sync_requests: i32 = 0;
    let mut num_room_list_requests = 0;
    let mut latest_room_list_pos = None;
    for request in &server.received_requests().await.expect("Request recording has been disabled") {
        if !SlidingSyncMatcher.matches(request) {
            continue;
        }

        let mut json_value = serde_json::from_slice::<serde_json::Value>(&request.body).unwrap();

        if let Some(root) = json_value.as_object_mut()
            && let Some(conn_id) = root.get("conn_id").and_then(|obj| obj.as_str())
        {
            if conn_id == "encryption" {
                num_encryption_sync_requests += 1;
            } else if conn_id == "room-list" {
                num_room_list_requests += 1;

                // Retrieve the position used in the query.
                for (key, val) in request.url.query_pairs() {
                    if key == "pos" {
                        latest_room_list_pos = Some(val.to_string());
                    }
                }
            } else {
                panic!("unexpected conn id seen server side: {conn_id}");
            }
        }
    }

    assert!(num_encryption_sync_requests > 0);
    assert!(num_room_list_requests > 0);
    assert!(
        (num_encryption_sync_requests - num_room_list_requests).abs() <= 1,
        "encryption:{num_encryption_sync_requests} / room_list:{num_room_list_requests}"
    );
    assert!(latest_room_list_pos.is_some());

    // Now reset the server, wait for a bit that it doesn't receive extra
    // requests.
    drop(guard);
    server.reset().await;
    let _guard =
        setup_mocking_sliding_sync_server(&server, encryption_pos.clone(), room_pos.clone()).await;

    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(server.received_requests().await.unwrap().is_empty());

    // When restarting and waiting a bit, the server gets new requests, starting
    // at the same position than just before being stopped.
    sync_service.start().await;
    assert_next_matches!(state_stream, State::Running);
    assert!(sync_service.is_supervisor_running().await);
    assert!(sync_service.try_get_encryption_sync_permit().is_none());

    tokio::time::sleep(Duration::from_millis(100)).await;

    num_encryption_sync_requests = 0;
    num_room_list_requests = 0;

    for request in &server.received_requests().await.expect("Request recording has been disabled") {
        if !SlidingSyncMatcher.matches(request) {
            continue;
        }

        let mut json_value = serde_json::from_slice::<serde_json::Value>(&request.body).unwrap();

        if let Some(root) = json_value.as_object_mut()
            && let Some(conn_id) = root.get("conn_id").and_then(|obj| obj.as_str())
        {
            if conn_id == "encryption" {
                num_encryption_sync_requests += 1;
            } else if conn_id == "room-list" {
                if num_room_list_requests == 0 {
                    // Either it's the same pos, or it's the next one if the
                    // request could be processed by the client.
                    let mut current_pos = None;
                    for (key, val) in request.url.query_pairs() {
                        if key == "pos" {
                            current_pos = Some(val);
                        }
                    }
                    let current_pos: i32 = current_pos.unwrap().parse()?;
                    let prev_pos: i32 = latest_room_list_pos.take().unwrap().parse()?;
                    assert!((current_pos - prev_pos).abs() <= 1);
                }

                num_room_list_requests += 1;
            } else {
                panic!("unexpected conn id seen server side: {conn_id}");
            }
        }
    }

    assert!(num_encryption_sync_requests > 0);
    assert!(num_room_list_requests > 0);
    assert!(
        (num_encryption_sync_requests - num_room_list_requests).abs() <= 1,
        "encryption:{num_encryption_sync_requests} / room_list:{num_room_list_requests}"
    );

    assert_pending!(state_stream);

    Ok(())
}

#[async_test]
async fn test_sync_service_client_sync_presence_is_used_by_both_syncs() -> anyhow::Result<()> {
    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;

    let encryption_pos = Arc::new(Mutex::new(0));
    let room_pos = Arc::new(Mutex::new(0));
    let _guard = setup_mocking_sliding_sync_server(&server, encryption_pos, room_pos).await;

    let sync_service = SyncService::builder(client).build().await.unwrap();
    sync_service.start().await;

    tokio::time::sleep(Duration::from_millis(150)).await;

    sync_service.stop().await;

    assert_sliding_sync_presence_for_conn_ids(&server, None, &["encryption", "room-list"]).await;

    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    client.set_presence(PresenceState::Offline, None, false).await?;

    let encryption_pos = Arc::new(Mutex::new(0));
    let room_pos = Arc::new(Mutex::new(0));
    let _guard = setup_mocking_sliding_sync_server(&server, encryption_pos, room_pos).await;

    let sync_service = SyncService::builder(client).build().await.unwrap();
    sync_service.start().await;

    tokio::time::sleep(Duration::from_millis(150)).await;

    sync_service.stop().await;

    assert_sliding_sync_presence_for_conn_ids(
        &server,
        Some("offline"),
        &["encryption", "room-list"],
    )
    .await;

    Ok(())
}

#[async_test]
async fn test_sync_service_offline_mode() {
    let mock_server = MatrixMockServer::new().await;
    let client = mock_server.client_builder().build().await;

    let sync_service = SyncService::builder(client).with_offline_mode().build().await.unwrap();
    let mut states = sync_service.state();

    mock_server.mock_sliding_sync().error_unrecognized().expect(1..).mount().await;

    {
        let _versions_guard = mock_server.mock_versions().error500().mount_as_scoped().await;

        sync_service.start().await;
        assert_next_matches!(states, State::Running);
        assert_next_matches_with_timeout!(states, 2000, State::Offline);
    }

    mock_server.mock_versions().ok().expect(1..).mount().await;

    assert_next_matches_with_timeout!(states, 2000, State::Running);
}

#[async_test]
async fn test_sync_service_offline_mode_stopping() {
    let mock_server = MatrixMockServer::new().await;
    let client = mock_server.client_builder().build().await;

    let sync_service = SyncService::builder(client).with_offline_mode().build().await.unwrap();
    let mut states = sync_service.state();

    mock_server.mock_sliding_sync().error_unrecognized().expect(1..).mount().await;
    mock_server.mock_versions().error500().mount().await;

    sync_service.start().await;
    assert_next_matches!(states, State::Running);

    assert_next_matches_with_timeout!(states, 2000, State::Offline);
    sync_service.stop().await;
    assert_next_matches_with_timeout!(states, 2000, State::Idle);
}

#[async_test]
async fn test_sync_service_offline_mode_unknown_token_encryption() {
    let mock_server = MatrixMockServer::new().await;
    let client = mock_server.client_builder().build().await;

    let sync_service = SyncService::builder(client).with_offline_mode().build().await.unwrap();

    let mut states = sync_service.state();

    // Encryption fails with 401.
    Mock::given(SlidingSyncMatcher)
        .respond_with(|request: &Request| {
            let partial_request: PartialSlidingSyncRequest = request.body_json().unwrap();

            match partial_request.conn_id.as_deref() {
                Some("encryption") => ResponseTemplate::new(401).set_body_json(json!({
                    "errcode": "M_UNKNOWN_TOKEN",
                    "error": "Revoked token",
                    "soft_logout": false,
                })),

                Some("room-list") => ResponseTemplate::new(200).set_body_json(json!({
                    "pos": "1",
                })),

                _ => panic!("unexpected conn id"),
            }
        })
        .mount(&mock_server)
        .await;

    sync_service.start().await;

    assert_next_matches!(states, State::Running);

    assert_next_matches_with_timeout!(
        states,
        2000,
        State::Error(error) => {
            assert!(matches!(
                error.as_ref(),
                matrix_sdk_ui::sync_service::Error::EncryptionSync(_)
            ));
        }
    );
}

#[async_test]
async fn test_sync_service_offline_mode_unknown_token_room_list() {
    let mock_server = MatrixMockServer::new().await;
    let client = mock_server.client_builder().build().await;

    let sync_service = SyncService::builder(client).with_offline_mode().build().await.unwrap();

    let mut states = sync_service.state();

    // Room-list fails with 401.
    Mock::given(SlidingSyncMatcher)
        .respond_with(|request: &Request| {
            let partial_request: PartialSlidingSyncRequest = request.body_json().unwrap();

            match partial_request.conn_id.as_deref() {
                Some("room-list") => ResponseTemplate::new(401).set_body_json(json!({
                    "errcode": "M_UNKNOWN_TOKEN",
                    "error": "Revoked token",
                    "soft_logout": false,
                })),

                Some("encryption") => ResponseTemplate::new(200).set_body_json(json!({
                    "pos": "1",
                })),

                _ => panic!("unexpected conn id"),
            }
        })
        .mount(&mock_server)
        .await;

    sync_service.start().await;

    assert_next_matches!(states, State::Running);

    assert_next_matches_with_timeout!(
        states,
        2000,
        State::Error(error) => {
            assert!(matches!(
                error.as_ref(),
                matrix_sdk_ui::sync_service::Error::RoomList(_)
            ));
        }
    );
}

#[async_test]
async fn test_sync_service_offline_mode_reconnects_with_revoked_token() {
    use wiremock::matchers::{method, path};

    let mock_server = MatrixMockServer::new().await;
    let client = mock_server.client_builder().build().await;

    let sync_service = SyncService::builder(client).with_offline_mode().build().await.unwrap();
    let mut states = sync_service.state();

    // Enter Offline.
    {
        let _sync_guard =
            mock_server.mock_sliding_sync().error_unrecognized().mount_as_scoped().await;

        let _versions_guard = mock_server.mock_versions().error500().mount_as_scoped().await;

        sync_service.start().await;

        assert_next_matches!(states, State::Running);
        assert_next_matches_with_timeout!(states, 2000, State::Offline);
    }

    // Revoke access token.
    mock_server.mock_sliding_sync().error_unknown_token(false).mount().await;

    // The server is reachable again, but rejects the revoked token.
    Mock::given(method("GET"))
        .and(path("/_matrix/client/versions"))
        .respond_with(|request: &Request| {
            if request.headers.contains_key("authorization") {
                ResponseTemplate::new(401).set_body_json(json!({
                    "errcode": "M_UNKNOWN_TOKEN",
                    "error": "Revoked token",
                    "soft_logout": false,
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "versions": ["v1.1"],
                    "unstable_features": {},
                }))
            }
        })
        .mount(&mock_server)
        .await;

    // The versions check succeeds, we're back running.
    assert_next_matches_with_timeout!(states, 2000, State::Running);

    // Sync fails because of the revoked token and terminates.
    assert_next_matches_with_timeout!(states, 2000, State::Error(_));
}

#[async_test]
async fn test_sync_service_offline_mode_restarting() {
    let mock_server = MatrixMockServer::new().await;
    let client = mock_server.client_builder().build().await;

    let sync_service = SyncService::builder(client).with_offline_mode().build().await.unwrap();
    let mut states = sync_service.state();

    mock_server.mock_sliding_sync().error_unrecognized().expect(1..).mount().await;
    mock_server.mock_versions().error500().mount().await;

    sync_service.start().await;
    assert_next_matches!(states, State::Running);
    assert_next_matches_with_timeout!(states, 2000, State::Offline);

    sync_service.start().await;

    assert_next_matches_with_timeout!(states, 2000, State::Running);
    assert_next_matches_with_timeout!(states, 2000, State::Offline);
}

#[async_test]
async fn test_sync_service_expired_room_list_session_restarts() {
    assert_expired_session_restarts("room-list", false).await;
}

#[async_test]
async fn test_sync_service_expired_encryption_session_restarts() {
    assert_expired_session_restarts("encryption", false).await;
}

#[async_test]
async fn test_sync_service_offline_mode_expired_session_restarts() {
    assert_expired_session_restarts("room-list", true).await;
}

/// Fails the first request of the `expired_conn_id` connection with an expired
/// session, and asserts the sync service restarts without changing its state.
async fn assert_expired_session_restarts(expired_conn_id: &'static str, offline_mode: bool) {
    let mock_server = MatrixMockServer::new().await;
    let client = mock_server.client_builder().build().await;

    let mut builder = SyncService::builder(client);
    if offline_mode {
        builder = builder.with_offline_mode();
    }
    let sync_service = builder.build().await.unwrap();
    let mut states = sync_service.state();

    let expired_requests = Arc::new(Mutex::new(0));
    let restarted = Arc::new(Notify::new());

    Mock::given(SlidingSyncMatcher)
        .respond_with({
            let expired_requests = expired_requests.clone();
            let restarted = restarted.clone();
            move |request: &Request| {
                let partial_request: PartialSlidingSyncRequest = request.body_json().unwrap();
                let conn_id = partial_request.conn_id.as_deref();
                assert_matches!(conn_id, Some("room-list" | "encryption"));

                if conn_id == Some(expired_conn_id) {
                    let mut count = expired_requests.lock().unwrap();
                    *count += 1;

                    if *count == 1 {
                        return ResponseTemplate::new(400).set_body_json(json!({
                            "errcode": "M_UNKNOWN_POS",
                            "error": "Unknown position",
                        }));
                    }

                    // The connection is back after the expired session.
                    if *count == 2 {
                        restarted.notify_one();
                    }
                }

                ResponseTemplate::new(200)
                    .set_body_json(json!({ "pos": "1" }))
                    .set_delay(Duration::from_millis(50))
            }
        })
        .mount(&mock_server)
        .await;

    sync_service.start().await;
    assert_next_matches!(states, State::Running);

    timeout(Duration::from_secs(2), restarted.notified()).await.expect("sync never restarted");

    // The session restarted without ever leaving the running state.
    assert_pending!(states);
}
