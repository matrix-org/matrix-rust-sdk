use std::{
    assert_matches,
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use futures_util::FutureExt;
use matrix_sdk::{
    Client,
    encryption::{
        VerificationState,
        verification::{Verification, VerificationRequestState},
    },
    test_utils::{
        logged_in_client_with_server,
        mocks::{MatrixMockServer, encryption::PendingToDeviceMessages},
    },
};
use matrix_sdk_base::crypto::{
    SasState,
    vodozemac::{Curve25519PublicKey, Curve25519SecretKey, Ed25519SecretKey, sas::Sas as OlmSas},
};
use matrix_sdk_test::{async_test, test_json::keys_query_sets::sign_json};
use ruma::{
    CanonicalJsonValue, DeviceId, UserId, api::client::keys::get_keys,
    events::key::verification::VerificationMethod, owned_device_id, owned_user_id, user_id,
};
use serde_json::{Value, json};
use strass::assert_let;
use wiremock::{
    Mock, ResponseTemplate,
    matchers::{body_json, header, method, path, path_regex},
};

async fn bootstrap_cross_signing(client: &Client) {
    client.encryption().bootstrap_cross_signing(None).await.unwrap();

    let status = client.encryption().cross_signing_status().await.unwrap();
    assert!(status.is_complete());
}

#[async_test]
async fn test_own_verification() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;

    let user_id = owned_user_id!("@alice:example.org");
    let device_id = owned_device_id!("4L1C3");
    let alice = server.client_builder_for_crypto_end_to_end(&user_id, &device_id).build().await;
    // Subscribe to verification state updates
    let mut verification_state_subscriber = alice.encryption().verification_state();
    assert_eq!(alice.encryption().verification_state().get(), VerificationState::Unknown);

    // We don't know our own identity yet, so the state stays unknown rather
    // than flashing unverified.
    alice.encryption().wait_for_e2ee_initialization_tasks().await;
    assert_eq!(alice.encryption().verification_state().get(), VerificationState::Unknown);

    // Have Alice bootstrap cross-signing.
    bootstrap_cross_signing(&alice).await;

    // The local device is considered verified by default, we need a keys query
    // to run
    let own_device = alice.encryption().get_device(&user_id, &device_id).await.unwrap().unwrap();
    assert!(own_device.is_verified());
    assert!(!own_device.is_deleted());

    // Bootstrapping re-queries our own keys, so the device is cross-signed
    // straight away.
    assert_eq!(
        verification_state_subscriber.next().now_or_never().flatten().unwrap(),
        VerificationState::Verified
    );
    assert_eq!(alice.encryption().verification_state().get(), VerificationState::Verified);

    // Manually re-verifying doesn't change the outcome.
    own_device.verify().await.unwrap();
    assert!(own_device.is_verified());

    // Bootstrapping signed the user identity we created.
    let user_identity = alice.encryption().get_user_identity(&user_id).await.unwrap().unwrap();

    assert_eq!(user_identity.user_id(), user_id);
    assert!(user_identity.is_verified());

    let master_pub_key = user_identity.master_key();
    assert_eq!(master_pub_key.user_id(), user_id);
    assert!(!master_pub_key.keys().is_empty());
    assert_eq!(master_pub_key.keys().iter().count(), 1);

    // Manually re-verifying doesn't change the outcome.
    user_identity.verify().await.unwrap();
    assert!(user_identity.is_verified());
}

#[async_test]
async fn test_bootstrap_cross_signing_succeeds_when_querying_own_keys_fails() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;
    // Only the keys query made by the bootstrap fails, later ones reach the
    // preset.
    server
        .mock_query_keys()
        .expect_any_access_token()
        .error500()
        .with_priority(1)
        .up_to_n_times(1)
        .mount()
        .await;

    let user_id = owned_user_id!("@alice:example.org");
    let device_id = owned_device_id!("4L1C3");
    let alice = server.client_builder_for_crypto_end_to_end(&user_id, &device_id).build().await;
    alice.encryption().wait_for_e2ee_initialization_tasks().await;

    // The signatures were uploaded, so failing to query our own keys afterwards
    // doesn't fail the bootstrap. The state isn't recomputed, so it stays
    // unknown.
    bootstrap_cross_signing(&alice).await;
    assert_eq!(alice.encryption().verification_state().get(), VerificationState::Unknown);

    // A later keys query, triggered by a sync, still picks up the cross-signing
    // state.
    server
        .mock_sync()
        .ok_and_run(&alice, |builder| {
            builder.add_change_device(&user_id);
        })
        .await;
    assert_eq!(alice.encryption().verification_state().get(), VerificationState::Verified);
}

#[async_test]
async fn test_reset_cross_signing_resets_verification() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;

    let user_id = owned_user_id!("@alice:example.org");
    let device_id = owned_device_id!("4L1C3");
    let alice = server.client_builder_for_crypto_end_to_end(&user_id, &device_id).build().await;

    // Subscribe to verification state updates
    let mut verification_state_subscriber = alice.encryption().verification_state();
    assert_eq!(alice.encryption().verification_state().get(), VerificationState::Unknown);

    // Have Alice bootstrap cross-signing.
    bootstrap_cross_signing(&alice).await;

    // The device is cross-signed straight away.
    assert_eq!(
        verification_state_subscriber.next().now_or_never().unwrap().unwrap(),
        VerificationState::Verified
    );
    assert_eq!(alice.encryption().verification_state().get(), VerificationState::Verified);

    let device_id = owned_device_id!("AliceDevice2");
    let alice2 = server.client_builder_for_crypto_end_to_end(&user_id, &device_id).build().await;

    // Have Alice bootstrap cross-signing again, this time on her second device.
    bootstrap_cross_signing(&alice2).await;

    server
        .mock_sync()
        .ok_and_run(&alice, |builder| {
            builder.add_change_device(&user_id);
        })
        .await;

    // The device shouldn't be cross-signed anymore.
    assert_eq!(alice.encryption().verification_state().get(), VerificationState::Unverified);
    assert_eq!(
        verification_state_subscriber.next().now_or_never().unwrap().unwrap(),
        VerificationState::Unverified
    );
}

#[async_test]
async fn test_unchecked_mutual_verification() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;

    let user_id = owned_user_id!("@alice:example.org");
    let device_id = owned_device_id!("4L1C3");
    let alice = server.client_builder_for_crypto_end_to_end(&user_id, &device_id).build().await;

    let bob_user_id = owned_user_id!("@bob:example.org");
    let bob_device_id = owned_device_id!("B0B0B0B0B");

    let bob =
        server.client_builder_for_crypto_end_to_end(&bob_user_id, &bob_device_id).build().await;

    let alice_verifies_bob =
        alice.encryption().get_verification(bob.user_id().unwrap(), "flow_id").await;
    assert!(alice_verifies_bob.is_none());

    let alice_verifies_bob_request =
        alice.encryption().get_verification_request(&bob_user_id, "flow_id").await;
    assert!(alice_verifies_bob_request.is_none());

    let alice_bob_device =
        alice.encryption().get_device(&bob_user_id, &bob_device_id).await.unwrap();
    assert!(alice_bob_device.is_none());

    // Have both Alice and Bob bootstrap cross-signing.
    bootstrap_cross_signing(&alice).await;
    bootstrap_cross_signing(&bob).await;

    // Have Alice and Bob upload their signed device keys.
    server.mock_sync().ok_and_run(&alice, |_builder| {}).await;
    server.mock_sync().ok_and_run(&bob, |_builder| {}).await;

    // Have Alice track Bob, so she queries his keys later.
    {
        let alice_olm = alice.olm_machine_for_testing().await;
        let alice_olm = alice_olm.as_ref().unwrap();
        alice_olm.update_tracked_users([bob_user_id.as_ref()]).await.unwrap();
    }

    // Run a sync so we do send outgoing requests, including the /keys/query for
    // getting bob's identity.
    server.mock_sync().ok_and_run(&alice, |_builder| {}).await;

    // From the point of view of Alice, Bob now has a device.
    let alice_bob_device = alice
        .encryption()
        .get_device(&bob_user_id, &bob_device_id)
        .await
        .unwrap()
        .expect("alice sees bob's device");

    assert!(!alice_bob_device.is_verified());
    assert!(!alice_bob_device.is_deleted());
    assert!(alice_bob_device.verify().await.is_err(), "can't sign the device of another user");

    let alice_bob_ident = alice
        .encryption()
        .get_user_identity(&bob_user_id)
        .await
        .unwrap()
        .expect("alice sees bob's identity");

    alice_bob_ident.verify().await.unwrap();

    // Notify Alice's devices that some identify changed, so it does another
    // /keys/query request.
    server
        .mock_sync()
        .ok_and_run(&alice, |builder| {
            builder.add_change_device(&bob_user_id);
        })
        .await;

    let alice_bob_ident = alice
        .encryption()
        .get_user_identity(&bob_user_id)
        .await
        .unwrap()
        .expect("alice sees bob's identity");
    assert_eq!(alice_bob_ident.user_id(), bob_user_id);
    assert!(alice_bob_ident.is_verified());

    let master_pub_key = alice_bob_ident.master_key();
    assert_eq!(master_pub_key.user_id(), bob_user_id);
    assert!(!master_pub_key.keys().is_empty());
    assert_eq!(master_pub_key.keys().iter().count(), 1);

    let alice_bob_device = alice
        .encryption()
        .get_device(&bob_user_id, &bob_device_id)
        .await
        .unwrap()
        .expect("alice sees bob's device");
    assert!(alice_bob_device.is_verified());
    assert!(alice_bob_device.is_verified_with_cross_signing());
}

#[async_test]
async fn test_request_user_identity() {
    let (client, server) = logged_in_client_with_server().await;
    let bob_id = user_id!("@bob:example.org");

    Mock::given(method("POST"))
        .and(path("/_matrix/client/r0/keys/query"))
        .and(body_json(json!({ "device_keys": { bob_id: []}})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "failures": {},
            "device_keys": {
                "@bob:example.org": {
                    "B0B0B0B0B": {
                        "user_id": "@bob:example.org",
                        "device_id": "B0B0B0B0B",
                        "algorithms": [
                            "m.olm.v1.curve25519-aes-sha2",
                            "m.megolm.v1.aes-sha2"
                        ],
                        "keys": {
                            "curve25519:B0B0B0B0B": "I3YsPwqMZQXHkSQbjFNEs7b529uac2xBpI83eN3LUXo",
                            "ed25519:B0B0B0B0B": "qzdW3F5IMPFl0HQgz5w/L5Oi/npKUFn8Um84acIHfPY"
                        },
                        "signatures": {
                            "@bob:example.org": {
                                "ed25519:5JpU6BNHsBZbf4Y3t0IvpIWa7kKDSGy3b+DjVjUuJmc": "MpU1mqNNWymS2mWYsBH0HFxizIVWDgTRmh+qXzXZVdD0dvhwyLKaUAZF/jrbrdyPvjikBtRQGRAk/hhj7DOjDg",
                                "ed25519:B0B0B0B0B": "jU36UPWk8rrCOUR+v1MN7CsjThmFn4doNR5rFEO2fTERku4zLpAR9oG3OLgRcs+L1Vc8Hqm5++wv9bYuJhp2Bg"
                            }
                        }
                    },
                },
            },
            "master_keys": {
                "@bob:example.org": {
                    "user_id": "@bob:example.org",
                    "usage": ["master"],
                    "keys": {
                        "ed25519:3NZwYz0VjFrhONhYT2iBWCYdEYF266jn/vmZqc6QdDU": "3NZwYz0VjFrhONhYT2iBWCYdEYF266jn/vmZqc6QdDU"
                    },
                    "signatures": {
                        "@bob:example.org": {
                            "ed25519:3NZwYz0VjFrhONhYT2iBWCYdEYF266jn/vmZqc6QdDU": "TCnq8/vy6lp56cF5J9PmsqTnLjKcvsNYN7qFpD6isYWmEFLFBfml8B2ceBzlu9NLwi0xT9jpQV7SYRQt4ZnICQ",
                            "ed25519:B0B0B0B0B": "yCQFDN+1sJQ+qhqfubOnmPOu/agHT8k17SaD886QmVDwEXCeFFDSZKY29oBDaCRJZJ2BvE2WSK+GACXv5t2FDw"
                        }
                    }
                },
            },
            "self_signing_keys": {
                "@bob:example.org": {
                    "user_id": "@bob:example.org",
                    "usage": ["self_signing"],
                    "keys": {
                        "ed25519:5JpU6BNHsBZbf4Y3t0IvpIWa7kKDSGy3b+DjVjUuJmc": "5JpU6BNHsBZbf4Y3t0IvpIWa7kKDSGy3b+DjVjUuJmc"
                    },
                    "signatures": {
                        "@bob:example.org": {
                            "ed25519:3NZwYz0VjFrhONhYT2iBWCYdEYF266jn/vmZqc6QdDU": "yre3bDdzSYNQweNRRB0BXSaaM8n9IA2puathxXSDGebyF6Bh1+Kd6Q8/tl271LwM4Wdar4vgPwrgExW7k2hLBg"
                        }
                    }
                },
            },
            "user_signing_keys": {
                "@bob:example.org": {
                    "user_id": "@bob:example.org",
                    "usage": ["user_signing"],
                    "keys": {
                        "ed25519:JIKwmV4DJMn4/OY/WuNQrJpNOT8zJSq7fWebLdBq4E8": "JIKwmV4DJMn4/OY/WuNQrJpNOT8zJSq7fWebLdBq4E8"
                    },
                    "signatures": {
                        "@bob:example.org": {
                            "ed25519:3NZwYz0VjFrhONhYT2iBWCYdEYF266jn/vmZqc6QdDU": "pd0MbRNyh9riLeA9yqEBo+Dk0TUVkdrxyEqkwExKEsP5e3LhPAd6t6f9g7fZv68rxUWjJ2lDbw2xRu3SJghaDA"
                        }
                    }
                },
            },
        })))
        .expect(1)
        .mount(&server)
        .await;

    let encryption = client.encryption();

    // We don't have Bob's identity yet.
    assert_matches!(encryption.get_user_identity(bob_id).await, Ok(None));

    assert_matches!(encryption.request_user_identity(bob_id).await, Ok(Some(_)));
    assert_matches!(encryption.get_user_identity(bob_id).await, Ok(Some(_)));
}

/// Create device keys for the given device, signed by the given Ed25519 key,
/// like a malicious homeserver could do to inject a device.
fn fake_device_keys(
    user_id: &UserId,
    device_id: &DeviceId,
    signing_key: &Ed25519SecretKey,
) -> Value {
    let curve25519_key = Curve25519PublicKey::from(&Curve25519SecretKey::new());

    let mut device_keys = json!({
        "user_id": user_id,
        "device_id": device_id,
        "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
        "keys": {
            format!("curve25519:{device_id}"): curve25519_key.to_base64(),
            format!("ed25519:{device_id}"): signing_key.public_key().to_base64(),
        },
    });

    let canonical_json = CanonicalJsonValue::try_from(device_keys.clone()).unwrap().to_string();
    let signature = signing_key.sign(canonical_json.as_bytes());

    device_keys["signatures"] =
        json!({ user_id: { format!("ed25519:{device_id}"): signature.to_base64() } });

    device_keys
}

/// Take all the to-device events the homeserver has captured for the given
/// device, removing them from the queue.
fn take_to_device_events(
    queue: &Mutex<PendingToDeviceMessages>,
    user_id: &UserId,
    device_id: &DeviceId,
) -> Vec<Value> {
    queue
        .lock()
        .unwrap()
        .get_mut(user_id)
        .and_then(|devices| devices.remove(device_id))
        .unwrap_or_default()
        .into_iter()
        .map(|event| serde_json::from_str(event.json().get()).unwrap())
        .collect()
}

/// Get the ephemeral key from the last `m.key.verification.key` event in the
/// given to-device events, if there is one.
fn last_verification_key(events: &[Value]) -> Option<String> {
    events
        .iter()
        .filter(|event| event["type"] == "m.key.verification.key")
        .filter_map(|event| event["content"]["key"].as_str().map(ToOwned::to_owned))
        .next_back()
}

/// Deliver all the captured to-device events for the given client with a
/// sync.
async fn deliver_to_device_events(
    server: &MatrixMockServer,
    queue: &Mutex<PendingToDeviceMessages>,
    client: &Client,
) {
    let events =
        take_to_device_events(queue, client.user_id().unwrap(), client.device_id().unwrap());
    deliver_events(server, client, events).await;
}

/// Deliver the given to-device events to the given client with a sync.
async fn deliver_events(server: &MatrixMockServer, client: &Client, events: Vec<Value>) {
    server
        .mock_sync()
        .ok_and_run(client, |builder| {
            for event in events {
                builder.add_to_device_event(event);
            }
        })
        .await;
}

/// A malicious homeserver attempts to get a device it injected verified:
///
/// 1. The first device, with the device ID `C`, bootstraps cross-signing. Its
///    device ID is lexicographically larger than the device ID of the second
///    device, `A`.
/// 2. The homeserver serves the first device fake device keys for the second
///    device, the homeserver holds the private part of the fake keys.
/// 3. The second device sends a verification request to our other devices, the
///    first device accepts it and starts an emoji based SAS verification. The
///    two devices proceed until the keys have been exchanged.
/// 4. The homeserver sends a `m.key.verification.start` event, pretending to be
///    the second device, to the first device.
/// 5. The first device auto-accepts the new SAS verification object, if the
///    request switched to one. The homeserver sends its own ephemeral key. It
///    knows the first device's ephemeral key, since verification events are not
///    encrypted: either a new one, if the first device accepted the new SAS
///    verification, or the one from the original key exchange.
/// 6. The user keeps looking at the emojis of the original SAS verification,
///    which match, and confirms the verification object the request currently
///    holds. The homeserver sends a `m.key.verification.mac` event for the fake
///    device keys.
///
/// The fake device keys must not get verified.
#[async_test]
async fn test_homeserver_cannot_hijack_sas_verification_with_an_injected_device() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;

    let user_id = owned_user_id!("@alice:example.org");
    let first_device_id = owned_device_id!("C");
    let second_device_id = owned_device_id!("A");

    let to_device_queue = Arc::new(Mutex::new(PendingToDeviceMessages::default()));
    let _to_device_guard = server.capture_put_to_device_traffic(to_device_queue.clone()).await;

    // The first device bootstraps cross-signing.
    let first =
        server.client_builder_for_crypto_end_to_end(&user_id, &first_device_id).build().await;
    first.encryption().wait_for_e2ee_initialization_tasks().await;
    bootstrap_cross_signing(&first).await;

    // The second device logs in and uploads its device keys.
    let second =
        server.client_builder_for_crypto_end_to_end(&user_id, &second_device_id).build().await;
    second.encryption().wait_for_e2ee_initialization_tasks().await;
    server.mock_sync().ok_and_run(&second, |_| {}).await;

    assert!(
        second.encryption().get_device(&user_id, &first_device_id).await.unwrap().is_some(),
        "The second device should know about the first device"
    );

    // The homeserver replaces the device keys of the second device with fake
    // ones, but only in the `/keys/query` responses for the first device.
    let mut request = get_keys::v3::Request::new();
    request.device_keys = BTreeMap::from([(user_id.clone(), Vec::new())]);
    let response = second.send(request).await.unwrap();

    let fake_signing_key = Ed25519SecretKey::new();
    let mut device_keys = serde_json::to_value(&response.device_keys).unwrap();
    device_keys[user_id.as_str()][second_device_id.as_str()] =
        fake_device_keys(&user_id, &second_device_id, &fake_signing_key);

    Mock::given(method("POST"))
        .and(path_regex(r"^/_matrix/client/.*/keys/query"))
        .and(header("authorization", format!("Bearer {}", first.access_token().unwrap())))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_keys": device_keys,
            "master_keys": response.master_keys,
            "self_signing_keys": response.self_signing_keys,
            "user_signing_keys": response.user_signing_keys,
            "failures": {},
        })))
        .with_priority(1)
        .mount(server.server())
        .await;

    server
        .mock_sync()
        .ok_and_run(&first, |builder| {
            builder.add_change_device(&user_id);
        })
        .await;

    let firsts_second_device = first
        .encryption()
        .get_device(&user_id, &second_device_id)
        .await
        .unwrap()
        .expect("The first device should know about the (fake) second device");

    // Let us check that the first device sees the wrong keys.
    assert_eq!(
        firsts_second_device.ed25519_key().unwrap().to_base64(),
        fake_signing_key.public_key().to_base64(),
        "The first device should have received the fake device keys"
    );

    // The second device sends a verification request to our other devices.
    let seconds_request = second
        .encryption()
        .get_user_identity(&user_id)
        .await
        .unwrap()
        .expect("The second device should know about our identity")
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .unwrap();
    let flow_id = seconds_request.flow_id().to_owned();

    deliver_to_device_events(&server, &to_device_queue, &first).await;

    let firsts_request = first
        .encryption()
        .get_verification_request(&user_id, &flow_id)
        .await
        .expect("The first device should have received the verification request");

    firsts_request.accept().await.unwrap();
    deliver_to_device_events(&server, &to_device_queue, &second).await;

    assert_matches!(seconds_request.state(), VerificationRequestState::Ready { .. });

    // The first device starts the emoji based SAS verification.
    let firsts_sas = firsts_request
        .start_sas()
        .await
        .unwrap()
        .expect("The first device should be able to start a SAS verification");

    deliver_to_device_events(&server, &to_device_queue, &second).await;
    assert_let!(
        VerificationRequestState::Transitioned { verification: Verification::SasV1(seconds_sas) } =
            seconds_request.state()
    );

    seconds_sas.accept().await.unwrap();

    // Exchange the accept and key events. Verification events aren't
    // encrypted, the homeserver learns the ephemeral key of the first device
    // while relaying it to the second device.
    deliver_to_device_events(&server, &to_device_queue, &first).await;
    let events_for_second = take_to_device_events(&to_device_queue, &user_id, &second_device_id);
    let firsts_original_ephemeral_key = last_verification_key(&events_for_second)
        .expect("The first device should have sent its ephemeral key");
    deliver_events(&server, &second, events_for_second).await;
    deliver_to_device_events(&server, &to_device_queue, &first).await;

    assert_eq!(
        firsts_sas.emoji().expect("The first SAS should be presentable"),
        seconds_sas.emoji().expect("The second SAS should be presentable"),
        "The emojis should match"
    );

    // The homeserver now attempts to hijack the verification, pretending to be
    // the second device.
    server
        .mock_sync()
        .ok_and_run(&first, |builder| {
            builder.add_to_device_event(json!({
                "sender": user_id,
                "type": "m.key.verification.start",
                "content": {
                    "from_device": second_device_id,
                    "transaction_id": flow_id,
                    "method": "m.sas.v1",
                    "key_agreement_protocols": ["curve25519-hkdf-sha256"],
                    "hashes": ["sha256"],
                    "message_authentication_codes": ["hkdf-hmac-sha256.v2"],
                    "short_authentication_string": ["decimal", "emoji"],
                },
            }));
        })
        .await;

    // A downstream user of the SDK might keep showing the emojis of the SAS
    // verification object it started with, while it blindly picks up whatever
    // verification object the request now holds, and auto-accepts it if it's a
    // new one.
    assert_let!(
        VerificationRequestState::Transitioned {
            verification: Verification::SasV1(firsts_current_sas)
        } = firsts_request.state()
    );

    if matches!(firsts_current_sas.state(), SasState::Started { .. }) {
        firsts_current_sas.accept().await.unwrap();
    }

    // The homeserver sends its own ephemeral key.
    let homeserver_sas = OlmSas::new();

    server
        .mock_sync()
        .ok_and_run(&first, |builder| {
            builder.add_to_device_event(json!({
                "sender": user_id,
                "type": "m.key.verification.key",
                "content": {
                    "transaction_id": flow_id,
                    "key": homeserver_sas.public_key().to_base64(),
                },
            }));
        })
        .await;

    // The homeserver intercepts the events the first device sends to the
    // second device and learns the new ephemeral key of the first device, if
    // it sent one. Otherwise it uses the one from the original key exchange.
    let firsts_ephemeral_key = last_verification_key(&take_to_device_events(
        &to_device_queue,
        &user_id,
        &second_device_id,
    ))
    .unwrap_or(firsts_original_ephemeral_key);

    // The user is still looking at the emojis of the original SAS
    // verification, which match, and presses the "the emojis match" button,
    // which confirms the verification object the request currently holds.
    firsts_current_sas.confirm().await.unwrap();

    // The homeserver can now calculate the MAC for its fake device keys.
    let established_sas = homeserver_sas
        .diffie_hellman(Curve25519PublicKey::from_base64(&firsts_ephemeral_key).unwrap())
        .unwrap();

    // This is duplicating a bit of the logic we have in the the crypto
    // crate, but eh, the alternative would be to have these test helpers
    // moved to the crypto crate.
    let info = format!(
        "MATRIX_KEY_VERIFICATION_MAC{user_id}{second_device_id}{user_id}{first_device_id}{flow_id}"
    );
    let key_id = format!("ed25519:{second_device_id}");

    let key_mac = established_sas
        .calculate_mac(&fake_signing_key.public_key().to_base64(), &format!("{info}{key_id}"))
        .to_base64();
    let keys_mac = established_sas.calculate_mac(&key_id, &format!("{info}KEY_IDS")).to_base64();

    server
        .mock_sync()
        .ok_and_run(&first, |builder| {
            builder.add_to_device_event(json!({
                "sender": user_id,
                "type": "m.key.verification.mac",
                "content": {
                    "transaction_id": flow_id,
                    "mac": { key_id: key_mac },
                    "keys": keys_mac,
                },
            }));
        })
        .await;

    // And finishes the verification.
    server
        .mock_sync()
        .ok_and_run(&first, |builder| {
            builder.add_to_device_event(json!({
                "sender": user_id,
                "type": "m.key.verification.done",
                "content": { "transaction_id": flow_id },
            }));
        })
        .await;

    // Let the first device send out any pending requests.
    server.mock_sync().ok_and_run(&first, |_| {}).await;

    let firsts_second_device = first
        .encryption()
        .get_device(&user_id, &second_device_id)
        .await
        .unwrap()
        .expect("The first device should still know about the (fake) second device");

    assert_eq!(
        firsts_second_device.ed25519_key().unwrap().to_base64(),
        fake_signing_key.public_key().to_base64()
    );
    assert!(
        !firsts_second_device.is_verified(),
        "The fake device keys injected by the homeserver should not be verified"
    );
    assert!(
        !firsts_current_sas.is_done(),
        "The SAS verification with the homeserver should not succeed"
    );
}

/// The key ID of an Ed25519 cross-signing key.
fn cross_signing_key_id(key: &Ed25519SecretKey) -> String {
    format!("ed25519:{}", key.public_key().to_base64())
}

/// SAS verification only puts the key IDs and the keys it verifies into the
/// `m.key.verification.mac` event, not the whole cross-signing key object. A
/// master key object can contain more than one key, while signatures of the
/// master key are checked using only one of them.
///
/// A malicious homeserver tries to abuse this:
///
/// 1. Alice and Bob both set up cross-signing.
/// 2. The homeserver serves Alice a modified copy of Bob's identity: his master
///    key object contains his real master key and an additional key the
///    homeserver controls, which sorts first. The additional key signs a
///    self-signing key the homeserver controls, which in turn signs a device
///    the homeserver injected for Bob.
/// 3. Alice verifies Bob's real device using SAS. Bob's device includes his
///    real master key in its `m.key.verification.mac` event.
///
/// Alice must not end up trusting the injected device.
#[async_test]
async fn test_sas_verification_does_not_trust_additional_master_keys() {
    let server = MatrixMockServer::new().await;
    server.mock_crypto_endpoints_preset().await;

    let alice_id = owned_user_id!("@alice:example.org");
    let bob_id = owned_user_id!("@bob:example.org");
    let bob_device_id = owned_device_id!("B0B");
    let fake_device_id = owned_device_id!("FAKE");

    let alice = server
        .client_builder_for_crypto_end_to_end(&alice_id, &owned_device_id!("4L1C3"))
        .build()
        .await;
    let bob = server.client_builder_for_crypto_end_to_end(&bob_id, &bob_device_id).build().await;

    alice.encryption().wait_for_e2ee_initialization_tasks().await;
    bob.encryption().wait_for_e2ee_initialization_tasks().await;

    bootstrap_cross_signing(&alice).await;
    bootstrap_cross_signing(&bob).await;

    let to_device_queue = Arc::new(Mutex::new(PendingToDeviceMessages::default()));
    let _guard = server.capture_put_to_device_traffic(to_device_queue.clone()).await;

    // Bob needs to know about Alice's device to accept her verification
    // request.
    bob.encryption().request_user_identity(&alice_id).await.unwrap();

    // The homeserver modifies Bob's identity in the `/keys/query` responses for
    // Alice.
    let mut request = get_keys::v3::Request::new();
    request.device_keys =
        BTreeMap::from([(alice_id.clone(), Vec::new()), (bob_id.clone(), Vec::new())]);
    let response = bob.send(request).await.unwrap();

    let mut master_keys = serde_json::to_value(&response.master_keys).unwrap();
    let mut self_signing_keys = serde_json::to_value(&response.self_signing_keys).unwrap();
    let mut device_keys = serde_json::to_value(&response.device_keys).unwrap();

    // An additional master key. Its key ID needs to sort before the key ID of
    // Bob's real master key so that it's the one used to check signatures. The
    // key ID isn't checked against the key, and `+` is the lowest base64
    // character, so this key ID always sorts first.
    let fake_master_key = Ed25519SecretKey::new();
    let fake_master_key_name = "+";

    let bob_master_key = &mut master_keys[bob_id.as_str()];
    bob_master_key["keys"][format!("ed25519:{fake_master_key_name}")] =
        json!(fake_master_key.public_key().to_base64());
    sign_json(bob_master_key, &fake_master_key, &bob_id, fake_master_key_name);

    // A self-signing key, signed by the additional master key.
    let fake_self_signing_key = Ed25519SecretKey::new();
    let mut self_signing_key = json!({
        "user_id": bob_id,
        "usage": ["self_signing"],
        "keys": {
            cross_signing_key_id(&fake_self_signing_key):
                fake_self_signing_key.public_key().to_base64(),
        },
    });
    sign_json(&mut self_signing_key, &fake_master_key, &bob_id, fake_master_key_name);
    self_signing_keys[bob_id.as_str()] = self_signing_key;

    // A device for Bob, signed by the self-signing key.
    let fake_device_key = Ed25519SecretKey::new();
    let mut fake_device = json!({
        "user_id": bob_id,
        "device_id": fake_device_id,
        "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
        "keys": {
            format!("curve25519:{fake_device_id}"):
                Curve25519PublicKey::from(&Curve25519SecretKey::new()).to_base64(),
            format!("ed25519:{fake_device_id}"): fake_device_key.public_key().to_base64(),
        },
    });
    sign_json(&mut fake_device, &fake_device_key, &bob_id, fake_device_id.as_str());
    sign_json(
        &mut fake_device,
        &fake_self_signing_key,
        &bob_id,
        &fake_self_signing_key.public_key().to_base64(),
    );
    device_keys[bob_id.as_str()][fake_device_id.as_str()] = fake_device;

    let keys_query_response = Arc::new(Mutex::new(json!({
        "device_keys": device_keys,
        "master_keys": master_keys,
        "self_signing_keys": self_signing_keys,
        "user_signing_keys": response.user_signing_keys,
        "failures": {},
    })));

    Mock::given(method("POST"))
        .and(path_regex(r"^/_matrix/client/.*/keys/query"))
        .and(header("authorization", format!("Bearer {}", alice.access_token().unwrap())))
        .respond_with({
            let keys_query_response = keys_query_response.clone();
            move |_: &wiremock::Request| {
                ResponseTemplate::new(200)
                    .set_body_json(keys_query_response.lock().unwrap().clone())
            }
        })
        .with_priority(1)
        .mount(server.server())
        .await;

    // Like a real homeserver, the homeserver serves the signatures Alice
    // uploads for Bob's master key in its `/keys/query` responses.
    Mock::given(method("POST"))
        .and(path_regex(r"^/_matrix/client/.*/keys/signatures/upload"))
        .and(header("authorization", format!("Bearer {}", alice.access_token().unwrap())))
        .respond_with({
            let keys_query_response = keys_query_response.clone();
            let alice_id = alice_id.clone();
            let bob_id = bob_id.clone();

            move |request: &wiremock::Request| {
                let body: Value = request.body_json().unwrap();
                let mut response = keys_query_response.lock().unwrap();

                for signed_key in
                    body[bob_id.as_str()].as_object().into_iter().flat_map(|k| k.values())
                {
                    let is_master_key = signed_key["usage"]
                        .as_array()
                        .is_some_and(|usage| usage.contains(&json!("master")));

                    if let (true, Some(signatures)) =
                        (is_master_key, signed_key["signatures"][alice_id.as_str()].as_object())
                    {
                        let master_key_signatures =
                            &mut response["master_keys"][bob_id.as_str()]["signatures"];

                        for (key_id, signature) in signatures {
                            master_key_signatures[alice_id.as_str()][key_id] = signature.clone();
                        }
                    }
                }

                ResponseTemplate::new(200).set_body_json(json!({ "failures": {} }))
            }
        })
        .with_priority(1)
        .mount(server.server())
        .await;

    alice.encryption().request_user_identity(&bob_id).await.unwrap();

    // Alice verifies Bob's real device using SAS.
    let alices_request = alice
        .encryption()
        .get_device(&bob_id, &bob_device_id)
        .await
        .unwrap()
        .expect("Alice should know about Bob's device")
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .unwrap();
    let flow_id = alices_request.flow_id().to_owned();

    server.sync_back_pending_to_device_messages(to_device_queue.clone(), &bob).await;

    let bobs_request = bob
        .encryption()
        .get_verification_request(&alice_id, &flow_id)
        .await
        .expect("Bob should have received the verification request");
    bobs_request.accept().await.unwrap();

    server.sync_back_pending_to_device_messages(to_device_queue.clone(), &alice).await;
    assert_matches!(alices_request.state(), VerificationRequestState::Ready { .. });

    let alices_sas = alices_request
        .start_sas()
        .await
        .unwrap()
        .expect("Alice should be able to start a SAS verification");

    server.sync_back_pending_to_device_messages(to_device_queue.clone(), &bob).await;
    assert_let!(
        VerificationRequestState::Transitioned { verification: Verification::SasV1(bobs_sas) } =
            bobs_request.state()
    );
    bobs_sas.accept().await.unwrap();

    // Exchange the accept and key events.
    server.sync_back_pending_to_device_messages(to_device_queue.clone(), &alice).await;
    server.sync_back_pending_to_device_messages(to_device_queue.clone(), &bob).await;
    server.sync_back_pending_to_device_messages(to_device_queue.clone(), &alice).await;

    assert_eq!(
        alices_sas.emoji().expect("Alice's SAS should be presentable"),
        bobs_sas.emoji().expect("Bob's SAS should be presentable"),
        "The emojis should match"
    );

    // Both users confirm that the emojis match, exchange the MAC and done
    // events.
    alices_sas.confirm().await.unwrap();
    bobs_sas.confirm().await.unwrap();

    for _ in 0..2 {
        server.sync_back_pending_to_device_messages(to_device_queue.clone(), &alice).await;
        server.sync_back_pending_to_device_messages(to_device_queue.clone(), &bob).await;
    }

    // Bob's real device has been verified by the SAS verification.
    assert!(alices_sas.is_done(), "The SAS verification should have succeeded");
    let bobs_device = alice
        .encryption()
        .get_device(&bob_id, &bob_device_id)
        .await
        .unwrap()
        .expect("Alice should know about Bob's device");
    assert!(bobs_device.is_verified(), "Bob's real device should be verified");

    // Let Alice fetch Bob's keys again, including the signatures she uploaded.
    alice.encryption().request_user_identity(&bob_id).await.unwrap();

    // The device the homeserver injected must not be trusted.
    let fake_device = alice.encryption().get_device(&bob_id, &fake_device_id).await.unwrap();

    if let Some(fake_device) = fake_device {
        assert!(
            !fake_device.is_verified(),
            "The device signed by the additional master key should not be verified"
        );
    }
}
