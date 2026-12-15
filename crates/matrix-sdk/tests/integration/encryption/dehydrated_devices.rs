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

use std::{
    collections::BTreeMap,
    fmt::Debug,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{FutureExt, Stream, StreamExt};
use matrix_sdk::{
    Client,
    encryption::{
        backups::BackupState,
        dehydrated_devices::{DehydratedDeviceError, DehydratedDeviceEvent},
        recovery::RecoveryState,
    },
    test_utils::mocks::MatrixMockServer,
};
use matrix_sdk_base::crypto::{LocalTrust, store::types::DehydratedDeviceKey};
use matrix_sdk_test::{async_test, test_json};
use ruma::{DeviceId, OwnedDeviceId, UserId, device_id, owned_device_id, owned_user_id};
use serde_json::{Value, json};
use strass::assert_let;
use wiremock::{
    Request,
    matchers::{body_partial_json, method, path, path_regex},
};

/// Build a client logged in as `user_id` with exactly one `device`, along with
/// all the standard crypto endpoints mocked.
async fn make_client(server: &MatrixMockServer, user_id: &UserId, device_id: &DeviceId) -> Client {
    server.mock_crypto_endpoints_preset().await;
    server.client_builder_for_crypto_end_to_end(user_id, device_id).build().await
}

/// Build a client logged in as Alice with all the standard crypto endpoints
/// preset.
async fn alice_client(server: &MatrixMockServer) -> Client {
    make_client(server, &owned_user_id!("@alice:example.org"), &owned_device_id!("4L1C3")).await
}

/// Build a client logged in as Bob with all the standard crypto endpoints
/// preset.
#[allow(unused)]
async fn bob_client(server: &MatrixMockServer) -> Client {
    make_client(server, &owned_user_id!("@bob:example.org"), &owned_device_id!("B0BB")).await
}

/// Bootstrap cross-signing on the client; required before `create` can sign the
/// dehydrated-device payload it uploads.
async fn bootstrap_cross_signing(client: &Client) {
    client.encryption().bootstrap_cross_signing(None).await.unwrap();
}

/// Captured payload of a `PUT /dehydrated_device` request.
type CapturedDevice = Arc<Mutex<Option<(OwnedDeviceId, Value)>>>;

/// Mount a `PUT /dehydrated_device` mock that captures the uploaded device data
/// into the returned slot. The slot is later consumed to seed the GET mock
/// during rehydration tests.
async fn capture_uploaded_device(server: &MatrixMockServer) -> CapturedDevice {
    let captured: CapturedDevice = Arc::new(Mutex::new(None));
    let sink = captured.clone();
    server
        .mock_put_dehydrated_device()
        .respond_with(move |req: &Request| {
            #[derive(serde::Deserialize)]
            struct Body {
                device_id: OwnedDeviceId,
                device_data: Value,
            }
            let body: Body = req.body_json().expect("valid PUT body");
            *sink.lock().unwrap() = Some((body.device_id.clone(), body.device_data));
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({ "device_id": body.device_id }))
        })
        .mount()
        .await;
    captured
}

/// Mount a stateful account-data mock: PUT bodies are stored per event type and
/// served back by later GETs, with `M_NOT_FOUND` for anything not yet stored.
/// Enough of a backend for the Secret Storage machinery.
async fn mock_stateful_account_data(server: &MatrixMockServer) {
    let store: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));

    let sink = store.clone();
    wiremock::Mock::given(method("PUT"))
        .and(path_regex(r"^/_matrix/client/.*/user/[^/]+/account_data/[^/]+$"))
        .respond_with(move |req: &Request| {
            let body: Value = req.body_json().expect("valid account-data PUT body");
            sink.lock().unwrap().insert(account_data_type(req).to_owned(), body);
            wiremock::ResponseTemplate::new(200).set_body_json(json!({}))
        })
        .mount(server.server())
        .await;

    wiremock::Mock::given(method("GET"))
        .and(path_regex(r"^/_matrix/client/.*/user/[^/]+/account_data/[^/]+$"))
        .respond_with(move |req: &Request| {
            match store.lock().unwrap().get(account_data_type(req)) {
                Some(content) => wiremock::ResponseTemplate::new(200).set_body_json(content),
                None => wiremock::ResponseTemplate::new(404).set_body_json(json!({
                    "errcode": "M_NOT_FOUND",
                    "error": "Account data not found",
                })),
            }
        })
        .mount(server.server())
        .await;
}

/// Event type carried in the last path segment of an account-data URL.
fn account_data_type(req: &Request) -> &str {
    req.url.path_segments().and_then(Iterator::last).expect("account-data URL has path segments")
}

/// Drain `events` until the next [`DehydratedDeviceEvent::Uploaded`], returning
/// the uploaded device id.
async fn next_uploaded_device_id<E: Debug>(
    events: &mut (impl Stream<Item = Result<DehydratedDeviceEvent, E>> + Unpin),
) -> OwnedDeviceId {
    loop {
        let event = events.next().await.expect("event stream is open").expect("no skipped events");
        if let DehydratedDeviceEvent::Uploaded { device_id } = event {
            return device_id;
        }
    }
}

#[async_test]
async fn test_is_supported_ok() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;

    server
        .mock_get_dehydrated_device()
        .ok(&owned_device_id!("DEHYDRATED"), json!({}))
        .mock_once()
        .mount()
        .await;

    assert!(client.encryption().dehydrated_devices().is_supported().await.unwrap());
}

#[async_test]
async fn test_is_supported_not_found() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;

    server.mock_get_dehydrated_device().not_found().mock_once().mount().await;

    assert!(client.encryption().dehydrated_devices().is_supported().await.unwrap());
}

#[async_test]
async fn test_is_supported_unrecognized() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;

    server.mock_get_dehydrated_device().error_unrecognized().mock_once().mount().await;

    assert!(!client.encryption().dehydrated_devices().is_supported().await.unwrap());
}

#[async_test]
async fn test_is_supported_propagates_other_errors() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;

    server.mock_get_dehydrated_device().error500().mock_once().mount().await;

    client
        .encryption()
        .dehydrated_devices()
        .is_supported()
        .await
        .expect_err("server 500 should propagate");
}

#[async_test]
async fn test_create_with_explicit_display_name() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;
    bootstrap_cross_signing(&client).await;

    server.mock_put_dehydrated_device().ok_echo().mock_once().mount().await;

    let mut events = client.encryption().dehydrated_devices().state_stream();
    let dehydration_key = DehydratedDeviceKey::new();
    let device_id = client
        .encryption()
        .dehydrated_devices()
        .create(Some("Bespoke offline catcher"), &dehydration_key)
        .await
        .unwrap();

    assert_let!(
        Some(Ok(DehydratedDeviceEvent::Created { device_id: emitted })) = events.next().await
    );
    assert_eq!(emitted, device_id);
    assert_let!(
        Some(Ok(DehydratedDeviceEvent::Uploaded { device_id: uploaded })) = events.next().await
    );
    assert_eq!(uploaded, device_id);
}

#[async_test]
async fn test_create_uses_default_display_name() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;
    bootstrap_cross_signing(&client).await;

    // The PUT mock asserts that the upload carries the default display name.
    wiremock::Mock::given(method("PUT"))
        .and(path("/_matrix/client/unstable/org.matrix.msc3814.v1/dehydrated_device"))
        .and(body_partial_json(json!({
            "initial_device_display_name": "Dehydrated device",
        })))
        .respond_with(|req: &Request| {
            #[derive(serde::Deserialize)]
            struct Body {
                device_id: OwnedDeviceId,
            }
            let body: Body = req.body_json().expect("PUT body deserializes");
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({ "device_id": body.device_id }))
        })
        .expect(1)
        .mount(server.server())
        .await;

    let dehydration_key = DehydratedDeviceKey::new();
    client.encryption().dehydrated_devices().create(None, &dehydration_key).await.unwrap();
}

#[async_test]
async fn test_delete_emits_event_on_success() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;

    server
        .mock_delete_dehydrated_device()
        .ok(&owned_device_id!("DEHYDRATED"))
        .mock_once()
        .mount()
        .await;

    let mut events = client.encryption().dehydrated_devices().state_stream();
    client.encryption().dehydrated_devices().delete().await.unwrap();

    assert_let!(Some(Ok(DehydratedDeviceEvent::Deleted)) = events.next().await);
}

#[async_test]
async fn test_delete_silent_on_not_found() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;

    server.mock_delete_dehydrated_device().not_found().mock_once().mount().await;

    let mut events = client.encryption().dehydrated_devices().state_stream();
    client.encryption().dehydrated_devices().delete().await.unwrap();

    // No event should have fired; the broadcast channel must remain empty.
    assert!(events.next().now_or_never().is_none());
}

#[async_test]
async fn test_delete_silent_on_unrecognized() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;

    server.mock_delete_dehydrated_device().error_unrecognized().mock_once().mount().await;

    let mut events = client.encryption().dehydrated_devices().state_stream();
    client.encryption().dehydrated_devices().delete().await.unwrap();

    assert!(events.next().now_or_never().is_none());
}

#[async_test]
async fn test_rehydrate_round_trip() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;
    bootstrap_cross_signing(&client).await;
    let dehydration_key = DehydratedDeviceKey::new();

    // First create a real dehydrated device, capturing its payload so the
    // subsequent GET can hand the same bytes back.
    let captured = capture_uploaded_device(&server).await;
    let device_id =
        client.encryption().dehydrated_devices().create(None, &dehydration_key).await.unwrap();

    let (uploaded_id, uploaded_data) =
        captured.lock().unwrap().clone().expect("PUT mock recorded the upload");
    assert_eq!(uploaded_id, device_id);

    server.mock_get_dehydrated_device().ok(&uploaded_id, uploaded_data).mock_once().mount().await;
    server
        .mock_dehydrated_device_events()
        .match_missing_next_batch()
        .ok(vec![], None)
        .mock_once()
        .mount()
        .await;
    server.mock_delete_dehydrated_device().ok(&uploaded_id).mock_once().mount().await;

    let mut events = client.encryption().dehydrated_devices().state_stream();
    let outcome =
        client.encryption().dehydrated_devices().rehydrate(&dehydration_key).await.unwrap();
    assert!(outcome);

    assert_let!(
        Some(Ok(DehydratedDeviceEvent::RehydrationStarted { device_id: started })) =
            events.next().await
    );
    assert_eq!(started, device_id);
    assert_let!(
        Some(Ok(DehydratedDeviceEvent::RehydrationCompleted { device_id: completed, .. })) =
            events.next().await
    );
    assert_eq!(completed, device_id);
    assert_let!(Some(Ok(DehydratedDeviceEvent::Deleted)) = events.next().await);
}

#[async_test]
async fn test_rehydrate_paginated() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;
    bootstrap_cross_signing(&client).await;
    let dehydration_key = DehydratedDeviceKey::new();

    let captured = capture_uploaded_device(&server).await;
    client.encryption().dehydrated_devices().create(None, &dehydration_key).await.unwrap();
    let (uploaded_id, uploaded_data) =
        captured.lock().unwrap().clone().expect("PUT mock recorded the upload");

    server.mock_get_dehydrated_device().ok(&uploaded_id, uploaded_data).mock_once().mount().await;
    // First call: no next_batch in body, return one event and a cursor.
    server
        .mock_dehydrated_device_events()
        .match_missing_next_batch()
        .ok(
            vec![json!({
                "type": "m.dummy",
                "sender": "@bob:example.org",
                "content": {},
            })],
            Some("next-cursor"),
        )
        .mock_once()
        .mount()
        .await;
    // Second call: body carries the cursor, return an empty batch to terminate.
    server
        .mock_dehydrated_device_events()
        .match_next_batch("next-cursor")
        .ok(vec![], None)
        .mock_once()
        .mount()
        .await;
    server.mock_delete_dehydrated_device().ok(&uploaded_id).mock_once().mount().await;

    let outcome =
        client.encryption().dehydrated_devices().rehydrate(&dehydration_key).await.unwrap();
    assert!(outcome);
}

#[async_test]
async fn test_rehydrate_absent_cursor_ends_the_drain() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;
    bootstrap_cross_signing(&client).await;
    let dehydration_key = DehydratedDeviceKey::new();

    let captured = capture_uploaded_device(&server).await;
    client.encryption().dehydrated_devices().create(None, &dehydration_key).await.unwrap();
    let (uploaded_id, uploaded_data) =
        captured.lock().unwrap().clone().expect("PUT mock recorded the upload");

    server.mock_get_dehydrated_device().ok(&uploaded_id, uploaded_data).mock_once().mount().await;
    // A non-empty batch without a cursor still terminates the drain cleanly.
    server
        .mock_dehydrated_device_events()
        .match_missing_next_batch()
        .ok(
            vec![json!({
                "type": "m.dummy",
                "sender": "@bob:example.org",
                "content": {},
            })],
            None,
        )
        .mock_once()
        .mount()
        .await;
    server.mock_delete_dehydrated_device().ok(&uploaded_id).mock_once().mount().await;

    let outcome =
        client.encryption().dehydrated_devices().rehydrate(&dehydration_key).await.unwrap();
    assert!(outcome);
}

#[async_test]
async fn test_rehydrate_repeated_cursor_keeps_the_device() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;
    bootstrap_cross_signing(&client).await;
    let dehydration_key = DehydratedDeviceKey::new();

    let captured = capture_uploaded_device(&server).await;
    client.encryption().dehydrated_devices().create(None, &dehydration_key).await.unwrap();
    let (uploaded_id, uploaded_data) =
        captured.lock().unwrap().clone().expect("PUT mock recorded the upload");

    server.mock_get_dehydrated_device().ok(&uploaded_id, uploaded_data).mock_once().mount().await;
    let batch = vec![json!({
        "type": "m.dummy",
        "sender": "@bob:example.org",
        "content": {},
    })];
    server
        .mock_dehydrated_device_events()
        .match_missing_next_batch()
        .ok(batch.clone(), Some("repeated-cursor"))
        .mock_once()
        .mount()
        .await;
    // The server hands back the same cursor again; the drain must stop without
    // deleting the device so a retry can resume the queue.
    server
        .mock_dehydrated_device_events()
        .match_next_batch("repeated-cursor")
        .ok(batch, Some("repeated-cursor"))
        .mock_once()
        .mount()
        .await;
    server.mock_delete_dehydrated_device().ok(&uploaded_id).never().mount().await;

    let mut events = client.encryption().dehydrated_devices().state_stream();
    let error = client
        .encryption()
        .dehydrated_devices()
        .rehydrate(&dehydration_key)
        .await
        .expect_err("a truncated drain must surface as an error");
    assert_let!(DehydratedDeviceError::DrainTruncated { to_device_events: 2 } = error);

    assert_let!(Some(Ok(DehydratedDeviceEvent::RehydrationStarted { .. })) = events.next().await);
    assert_let!(Some(Ok(DehydratedDeviceEvent::RehydrationProgress { .. })) = events.next().await);
    assert_let!(Some(Ok(DehydratedDeviceEvent::RehydrationProgress { .. })) = events.next().await);
    // Neither RehydrationCompleted nor Deleted may follow a truncated drain.
    assert!(events.next().now_or_never().is_none());
}

#[async_test]
async fn test_rehydrate_empty_server() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;

    server.mock_get_dehydrated_device().not_found().mock_once().mount().await;

    let mut events = client.encryption().dehydrated_devices().state_stream();
    let dehydration_key = DehydratedDeviceKey::new();
    let outcome =
        client.encryption().dehydrated_devices().rehydrate(&dehydration_key).await.unwrap();
    assert!(!outcome);

    assert!(events.next().now_or_never().is_none());
}

#[async_test]
async fn test_rehydrate_wrong_dehydration_key() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;
    bootstrap_cross_signing(&client).await;
    let correct_key = DehydratedDeviceKey::new();
    let wrong_key = DehydratedDeviceKey::new();

    let captured = capture_uploaded_device(&server).await;
    client.encryption().dehydrated_devices().create(None, &correct_key).await.unwrap();
    let (uploaded_id, uploaded_data) =
        captured.lock().unwrap().clone().expect("PUT mock recorded the upload");

    server.mock_get_dehydrated_device().ok(&uploaded_id, uploaded_data).mock_once().mount().await;

    // Direct callers of rehydrate() get the failure as the Err return value;
    // RehydrationError is emitted by start() rather than rehydrate() so a
    // direct call here does not produce that event.
    client
        .encryption()
        .dehydrated_devices()
        .rehydrate(&wrong_key)
        .await
        .expect_err("a mismatched dehydration key must fail rehydration");
}

/// Apply `trust` to the user's device with ID `device_id`. Panics if the device
/// is not found (or a crypto store error occurs).
async fn apply_local_trust(client: &Client, other: &Client, trust: LocalTrust) {
    let device_id = other.device_id().unwrap();
    client
        .encryption()
        .get_device(other.user_id().unwrap(), device_id)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("device with ID `{device_id}` not found"))
        .set_local_trust(trust)
        .await
        .unwrap();
}

#[async_test]
async fn test_reset_dehydration_key_pushes_to_verified_devices() {
    let server = MatrixMockServer::new().await;
    let device_a = alice_client(&server).await;
    bootstrap_cross_signing(&device_a).await;
    // Creating a secret store/pushing secrets needs account data to work, so we
    // mock it.
    mock_stateful_account_data(&server).await;

    // Create a second device belonging to this user.
    let user_id = device_a.user_id().unwrap().to_owned();
    let device_b =
        server.set_up_new_device_for_encryption(&device_a, device_id!("OTHER"), vec![]).await;

    // Both devices must trust each other in order to push secrets.
    apply_local_trust(&device_a, &device_b, LocalTrust::Verified).await;
    apply_local_trust(&device_b, &device_a, LocalTrust::Verified).await;

    // Device A resets the dehydration key.
    let secret_store = device_a.encryption().secret_storage().create_secret_store().await.unwrap();
    let device_a_key =
        device_a.encryption().dehydrated_devices().reset_key(&secret_store).await.unwrap();

    // Device A's next sync should send out the queued push ...
    let pushed = server.mock_capture_put_to_device_then_sync_back(&user_id, &device_b).await;
    server.mock_sync().ok_and_run(&device_a, |_| {}).await;
    tokio::time::timeout(Duration::from_secs(5), pushed)
        .await
        .expect("device A should push the dehydration key");

    // ... and it should be received by device B.
    let machine = device_b.olm_machine_for_testing().await;
    let device_b_key = machine
        .as_ref()
        .unwrap()
        .dehydrated_devices()
        .get_dehydrated_device_pickle_key()
        .await
        .unwrap()
        .expect("device A did not receive the dehydration key");

    assert_eq!(device_a_key.to_base64(), device_b_key.to_base64(), "dehydration keys do not match");
}

#[async_test]
async fn test_reset_dehydration_key_not_pushed_to_or_received_from_unverified_device() {
    let server = MatrixMockServer::new().await;
    let device_a = alice_client(&server).await;
    bootstrap_cross_signing(&device_a).await;
    // Creating a secret store/pushing secrets needs account data to work, so we
    // mock it.
    mock_stateful_account_data(&server).await;

    // Create a second device belonging to this user.
    let user_id = device_a.user_id().unwrap().to_owned();
    let device_b =
        server.set_up_new_device_for_encryption(&device_a, device_id!("OTHER"), vec![]).await;

    // Device A trusts device B, but not the other way around.
    apply_local_trust(&device_a, &device_b, LocalTrust::Verified).await;

    // Device A resets the dehydration key.
    let secret_store = device_a.encryption().secret_storage().create_secret_store().await.unwrap();
    device_a.encryption().dehydrated_devices().reset_key(&secret_store).await.unwrap();

    // Device A trusts B, so the next sync should send out the queued push ...
    let pushed = server.mock_capture_put_to_device_then_sync_back(&user_id, &device_b).await;
    server.mock_sync().ok_and_run(&device_a, |_| {}).await;
    tokio::time::timeout(Duration::from_secs(5), pushed)
        .await
        .expect("device A should push the dehydration key");

    // ... but B should reject it.
    let machine = device_b.olm_machine_for_testing().await;
    let device_b_key = machine
        .as_ref()
        .unwrap()
        .dehydrated_devices()
        .get_dehydrated_device_pickle_key()
        .await
        .unwrap();

    assert!(device_b_key.is_none(), "device B should not have received the dehydration key");

    // Conversely, device B trusts A, but not the other way around.
    apply_local_trust(&device_a, &device_b, LocalTrust::Unset).await;
    apply_local_trust(&device_b, &device_a, LocalTrust::Verified).await;

    // Device A resets the dehydration key.
    let secret_store = device_a.encryption().secret_storage().create_secret_store().await.unwrap();
    device_a.encryption().dehydrated_devices().reset_key(&secret_store).await.unwrap();

    // Device A does not trust B, so the next sync should not contain any
    // pushes. Mock the `sendToDevice` endpoint, and enforce it is hit 0 times.
    let guard = wiremock::Mock::given(method("PUT"))
        .and(path_regex(r"^/_matrix/client/.*/sendToDevice/m.room.encrypted/.*"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(&*test_json::EMPTY))
        .expect(0)
        .mount_as_scoped(server.server())
        .await;
    server.mock_sync().ok_and_run(&device_a, |_| {}).await;
    drop(guard);
}

#[cfg(feature = "experimental-send-custom-to-device")]
#[async_test]
async fn test_dehydration_key_not_pushed_to_or_received_from_other_users() {
    let server = MatrixMockServer::new().await;
    let alice = alice_client(&server).await;
    let bob = bob_client(&server).await;

    bootstrap_cross_signing(&alice).await;
    bootstrap_cross_signing(&bob).await;

    // Creating a secret store/pushing secrets needs account data to work, so we
    // mock it.
    mock_stateful_account_data(&server).await;

    // Alice and Bob exchange identities, and trust each other, so only their
    // user IDs differentiate their secret pushes.
    server.exchange_e2ee_identities(&alice, &bob).await;
    apply_local_trust(&alice, &bob, LocalTrust::Verified).await;
    apply_local_trust(&bob, &alice, LocalTrust::Verified).await;

    // Alice resets her dehydration key.
    let secret_store = alice.encryption().secret_storage().create_secret_store().await.unwrap();
    let alice_key = alice.encryption().dehydrated_devices().reset_key(&secret_store).await.unwrap();

    // Bob is another user, so Alice's next sync should not contain any pushes.
    let guard = wiremock::Mock::given(method("PUT"))
        .and(path_regex(r"^/_matrix/client/.*/sendToDevice/m.room.encrypted/.*"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(&*test_json::EMPTY))
        .expect(0)
        .mount_as_scoped(server.server())
        .await;
    server.mock_sync().ok_and_run(&alice, |_| {}).await;
    drop(guard);

    // Bob decides to be evil, and forges a secret push to-device event ...
    let alice_device = bob
        .encryption()
        .get_device(alice.user_id().unwrap(), alice.device_id().unwrap())
        .await
        .unwrap()
        .unwrap();
    let content = ruma::serde::Raw::new(&json!({
        "name": "org.matrix.msc3814",
        "secret": DehydratedDeviceKey::new().to_base64(),
    }))
    .unwrap()
    .cast_unchecked();

    // ... and sends it to Alice.
    let pushed =
        server.mock_capture_put_to_device_then_sync_back(bob.user_id().unwrap(), &alice).await;
    bob.encryption()
        .encrypt_and_send_raw_to_device(
            vec![&alice_device],
            "io.element.msc4385.secret.push",
            content,
            matrix_sdk_base::crypto::CollectStrategy::AllDevices,
        )
        .await
        .unwrap();
    pushed.await;

    // Alice should reject Bob's forged event, and her key should be intact.
    let machine = alice.olm_machine_for_testing().await;
    let key = machine
        .as_ref()
        .unwrap()
        .dehydrated_devices()
        .get_dehydrated_device_pickle_key()
        .await
        .unwrap()
        .expect("Alice should still have a dehydration key");
    assert_eq!(key.to_base64(), alice_key.to_base64(), "Bob replaced Alice's dehydration key");
}

#[async_test]
async fn test_start_round_trips_the_dehydration_key_through_secret_storage() {
    let server = MatrixMockServer::new().await;
    let client = alice_client(&server).await;
    bootstrap_cross_signing(&client).await;
    mock_stateful_account_data(&server).await;
    let captured = capture_uploaded_device(&server).await;

    let secret_store = client.encryption().secret_storage().create_secret_store().await.unwrap();

    let dehydrated = client.encryption().dehydrated_devices();
    let mut events = dehydrated.state_stream();

    dehydrated.start(&secret_store).await.unwrap();
    let first_id = next_uploaded_device_id(&mut events).await;

    // The generated dehydration key must have landed in Secret Storage, not
    // only in the local cache.
    assert!(dehydrated.is_key_stored(&secret_store).await.unwrap());

    // The second start rehydrates the first device and uploads a fresh one.
    let (uploaded_id, uploaded_data) =
        captured.lock().unwrap().clone().expect("PUT mock recorded the upload");
    assert_eq!(uploaded_id, first_id);
    server.mock_get_dehydrated_device().ok(&uploaded_id, uploaded_data).mock_once().mount().await;
    server.mock_dehydrated_device_events().ok(vec![], None).mock_once().mount().await;
    server.mock_delete_dehydrated_device().ok(&uploaded_id).mock_once().mount().await;

    dehydrated.start(&secret_store).await.unwrap();
    let second_id = next_uploaded_device_id(&mut events).await;
    assert_ne!(second_id, first_id, "the second start must upload a fresh dehydrated device");

    dehydrated.stop();
}

#[async_test]
async fn test_dehydration_key_imported_during_recovery() {
    let server = MatrixMockServer::new().await;
    let device_a = alice_client(&server).await;
    bootstrap_cross_signing(&device_a).await;
    // Creating a secret store/pushing secrets needs account data to work, so we
    // mock it.
    mock_stateful_account_data(&server).await;

    // Create a second device belonging to this user.
    let device_b =
        server.set_up_new_device_for_encryption(&device_a, device_id!("OTHER"), vec![]).await;

    // Device A enables recovery.
    server.mock_room_keys_version().expect_any_access_token().none().mount().await;
    server.mock_add_room_keys_version().ok().mount().await;
    let recovery_key =
        device_a.encryption().recovery().enable().wait_for_backups_to_upload().await.unwrap();
    assert_eq!(device_a.encryption().backups().state(), BackupState::Enabled);
    assert_eq!(device_a.encryption().recovery().state(), RecoveryState::Enabled);

    // Device A resets the dehydration key. We open a secret store rather than
    // creating one, since recovery sets one up for us. Neither device trusts
    // the other, so no secret pushing should occur.
    let secret_store =
        device_a.encryption().secret_storage().open_secret_store(&recovery_key).await.unwrap();
    let dehydration_key_a =
        device_a.encryption().dehydrated_devices().reset_key(&secret_store).await.unwrap();

    // Device B recovers using the recovery key ...
    device_b.encryption().recovery().recover(&recovery_key).await.unwrap();

    // ... which should result in the dehydration key reaching B.
    let machine = device_b.olm_machine_for_testing().await;
    let dehydration_key_b = machine
        .as_ref()
        .unwrap()
        .dehydrated_devices()
        .get_dehydrated_device_pickle_key()
        .await
        .unwrap()
        .expect("Device B should have the dehydration key");
    assert_eq!(
        dehydration_key_a.to_base64(),
        dehydration_key_b.to_base64(),
        "Device A and B have different dehydration keys"
    );
}
