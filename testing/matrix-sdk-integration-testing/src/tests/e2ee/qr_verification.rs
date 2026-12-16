use std::time::Duration;

use anyhow::Result;
use assert_matches::assert_matches;
use matrix_sdk::{
    encryption::{
        EncryptionSettings,
        recovery::RecoveryState,
        verification::{QrVerificationData, QrVerificationState, VerificationRequest},
    },
    ruma::{
        OwnedDeviceId, TransactionId, UserId,
        api::client::uiaa,
        events::{key::verification::VerificationMethod, secret::request::SecretName},
    },
    timeout::timeout,
};
use matrix_sdk_base::crypto::{GossipRequest, GossippedSecret, SecretInfo};
use serde_json::json;
use similar_asserts::assert_eq;
use tracing::warn;

use crate::helpers::{SyncTokenAwareClient, TestClientBuilder};

/// How the first device changes the cross-signing identity after the second
/// device has imported the private cross-signing keys.
#[derive(Clone, Copy, Debug)]
enum IdentityChange {
    /// The whole identity gets reset, all three cross-signing keys are
    /// replaced.
    FullReset,
    /// Only the master key gets replaced, the second device ends up with a
    /// valid private self-signing key, but without the private master key.
    ///
    /// Synapse doesn't allow us to re-upload the existing self-signing and
    /// user-signing keys with a signature from a new master key, so this is
    /// simulated: the whole identity gets reset and the new private
    /// self-signing key is then imported into the second device.
    MasterKeyRotation,
}

/// Password auth data for a user created by the [`TestClientBuilder`], the
/// password is the same as the localpart of the user.
fn password_auth_data(user_id: &UserId) -> uiaa::AuthData {
    uiaa::AuthData::Password(uiaa::Password::new(
        uiaa::UserIdentifier::Matrix(uiaa::MatrixUserIdentifier::new(
            user_id.localpart().to_owned(),
        )),
        user_id.localpart().to_owned(),
    ))
}

/// Copy the private self-signing key, but neither the private master key nor
/// the private user-signing key, from one client to another client of the same
/// user.
///
/// The key is imported the same way a gossiped secret would be, this doesn't
/// mark our own identity as verified.
async fn import_self_signing_key(
    from: &SyncTokenAwareClient,
    to: &SyncTokenAwareClient,
) -> Result<()> {
    let user_id = from.user_id().unwrap().to_owned();

    let self_signing_key = from
        .olm_machine_for_testing()
        .await
        .as_ref()
        .expect("The client should have an OlmMachine")
        .export_cross_signing_keys()
        .await?
        .expect("The client should have private cross-signing keys")
        .self_signing_key
        .clone()
        .expect("The client should have a private self-signing key");

    // The import checks the private key against the public identity we have in
    // the store, so make sure we know about the new public identity.
    to.encryption().request_user_identity(&user_id).await?;

    let olm_machine = to.olm_machine_for_testing().await;
    let olm_machine = olm_machine.as_ref().expect("The client should have an OlmMachine");
    let ed25519_key = olm_machine.identity_keys().ed25519.to_base64();

    let request_id = TransactionId::new();
    let event = serde_json::from_value(json!({
        "sender": user_id,
        "recipient": user_id,
        "keys": { "ed25519": ed25519_key },
        "recipient_keys": { "ed25519": ed25519_key },
        "type": "m.secret.send",
        "content": { "request_id": request_id, "secret": self_signing_key },
    }))?;

    let secret = GossippedSecret {
        secret_name: SecretName::CrossSigningSelfSigningKey,
        gossip_request: GossipRequest {
            request_recipient: user_id.clone(),
            request_id,
            info: SecretInfo::SecretRequest(SecretName::CrossSigningSelfSigningKey),
            sent_out: true,
        },
        event,
    };

    olm_machine.store().import_secret(&secret).await?;

    let status = olm_machine.cross_signing_status().await;
    assert!(
        !status.has_master && status.has_self_signing && !status.has_user_signing,
        "The client should only have the private self-signing key: {status:?}"
    );

    Ok(())
}

/// Which of the two devices displays the QR code, the other one scans it.
#[derive(Clone, Copy, Debug)]
enum QrShower {
    /// The device which imported the, now stale, private cross-signing keys
    /// using the recovery key.
    StaleDevice,
    /// The freshly logged in device which has no private cross-signing keys.
    NewDevice,
}

const QR_METHODS: [VerificationMethod; 3] = [
    VerificationMethod::QrCodeShowV1,
    VerificationMethod::QrCodeScanV1,
    VerificationMethod::ReciprocateV1,
];

/// Set up three devices of the same user:
///
/// 1. The first device creates a cross-signing identity and enables recovery.
/// 2. The second device uses the recovery key to import the private
///    cross-signing keys.
/// 3. The first device changes the cross-signing identity, as described by the
///    given [`IdentityChange`], some or all of the private keys the second
///    device holds are now stale.
/// 4. A third device logs in and starts a verification request with the second
///    device, which the second device accepts.
///
/// Returns the second and third client together with their verification
/// requests, which are in the ready state.
async fn setup_stale_identity_verification(
    username: &str,
    identity_change: IdentityChange,
) -> Result<(SyncTokenAwareClient, VerificationRequest, SyncTokenAwareClient, VerificationRequest)>
{
    let first_client = SyncTokenAwareClient::new(
        TestClientBuilder::new(username)
            .encryption_settings(EncryptionSettings {
                auto_enable_cross_signing: true,
                ..Default::default()
            })
            .build()
            .await?,
    );
    first_client.encryption().wait_for_e2ee_initialization_tasks().await;
    first_client.sync_once().await?;

    let user_id = first_client.user_id().expect("The first client should be logged in").to_owned();

    // The first client sets up recovery.
    let recovery_key = first_client.encryption().recovery().enable().await?;
    assert_eq!(first_client.encryption().recovery().state(), RecoveryState::Enabled);

    let old_master_key = first_client
        .encryption()
        .get_user_identity(&user_id)
        .await?
        .expect("The first client should know about its own identity")
        .master_key()
        .clone();

    warn!("The first device has set up recovery");

    // The second client uses the recovery key to get access to the private
    // cross-signing keys.
    let second_client = SyncTokenAwareClient::new(
        TestClientBuilder::with_exact_username(user_id.localpart().to_owned()).build().await?,
    );
    second_client.encryption().wait_for_e2ee_initialization_tasks().await;
    second_client.sync_once().await?;

    second_client.encryption().recovery().recover(&recovery_key).await?;
    assert!(
        second_client.encryption().cross_signing_status().await.unwrap().is_complete(),
        "The second client should have imported the private cross-signing keys"
    );

    warn!("The second device has recovered the private cross-signing keys");

    // The first client now resets the cross-signing identity.
    let reset_future = async {
        if let Some(handle) = first_client
            .encryption()
            .recovery()
            .reset_identity()
            .await
            .expect("We should be able to start the identity reset")
        {
            handle
                .reset(password_auth_data(&user_id))
                .await
                .expect("Providing the password to finalize the identity reset should work");
        }
    };

    timeout(reset_future, Duration::from_secs(5))
        .await
        .expect("We should be able to reset our identity in a timely manner");

    // For a master key rotation, the second client ends up with the new
    // private self-signing key, but not with the new private master key.
    if let IdentityChange::MasterKeyRotation = identity_change {
        import_self_signing_key(&first_client, &second_client).await?;
    }

    let new_master_key = first_client
        .encryption()
        .get_user_identity(&user_id)
        .await?
        .expect("The first client should know about its own identity")
        .master_key()
        .clone();
    assert_ne!(old_master_key, new_master_key, "The master key should have been rotated");

    warn!(?identity_change, "The first device has changed the cross-signing identity");

    // The third client logs in, it only knows about the new identity.
    let third_client = SyncTokenAwareClient::new(
        TestClientBuilder::with_exact_username(user_id.localpart().to_owned()).build().await?,
    );
    third_client.encryption().wait_for_e2ee_initialization_tasks().await;
    third_client.sync_once().await?;

    assert!(
        !third_client.encryption().cross_signing_status().await.unwrap().has_master,
        "The third client should not have any private cross-signing keys"
    );
    let thirds_own_identity = third_client
        .encryption()
        .get_user_identity(&user_id)
        .await?
        .expect("The third client should know about the new identity");
    assert_eq!(thirds_own_identity.master_key(), &new_master_key);

    let second_device_id: OwnedDeviceId = second_client.device_id().unwrap().to_owned();
    let third_device_id: OwnedDeviceId = third_client.device_id().unwrap().to_owned();
    warn!(%second_device_id, %third_device_id, "The second and third device are ready");

    // Make the second client aware of the third device.
    second_client.sync_once().await?;

    // The third client requests a verification with the second client.
    let thirds_second_device = third_client
        .encryption()
        .get_device(&user_id, &second_device_id)
        .await?
        .expect("The third client should know about the second device");

    let thirds_request =
        thirds_second_device.request_verification_with_methods(QR_METHODS.to_vec()).await?;
    let flow_id = thirds_request.flow_id().to_owned();

    second_client.sync_once().await?;

    let seconds_request = second_client
        .encryption()
        .get_verification_request(&user_id, &flow_id)
        .await
        .expect("The second client should have received the verification request");

    seconds_request.accept_with_methods(QR_METHODS.to_vec()).await?;
    third_client.sync_once().await?;

    assert!(seconds_request.is_ready(), "The second client should be in the ready state");
    assert!(thirds_request.is_ready(), "The third client should be in the ready state");

    Ok((second_client, seconds_request, third_client, thirds_request))
}

/// Run a QR code verification between the second and third device after the
/// identity has been changed, and check that it does not succeed.
async fn assert_qr_verification_with_stale_identity_fails(
    username: &str,
    identity_change: IdentityChange,
    shower: QrShower,
) -> Result<()> {
    let (second_client, seconds_request, third_client, thirds_request) =
        setup_stale_identity_verification(username, identity_change).await?;

    let user_id = third_client.user_id().unwrap().to_owned();

    let (showing_client, showing_request, scanning_client, scanning_request) = match shower {
        QrShower::StaleDevice => (&second_client, &seconds_request, &third_client, &thirds_request),
        QrShower::NewDevice => (&third_client, &thirds_request, &second_client, &seconds_request),
    };

    let shown_qr = showing_request.generate_qr_code().await?;

    if let Some(shown_qr) = shown_qr {
        assert_matches!(shown_qr.state(), QrVerificationState::Started);

        warn!(?shower, "A QR code has been generated, attempting to scan it");

        let scan_result = scanning_request
            .scan_qr_code(QrVerificationData::from_bytes(shown_qr.to_bytes()?)?)
            .await;

        match scan_result {
            Ok(Some(scanned_qr)) => {
                warn!("The QR code has been scanned, continuing with the verification");

                showing_client.sync_once().await?;

                // A user would confirm that the other side has scanned the QR
                // code, so let's do so as well. The verification should still
                // not succeed.
                if let QrVerificationState::Scanned = shown_qr.state() {
                    shown_qr.confirm().await?;
                }

                for _ in 0..3 {
                    scanning_client.sync_once().await?;
                    showing_client.sync_once().await?;
                }

                assert!(
                    !scanned_qr.is_done(),
                    "The QR code verification on the scanning side should not succeed"
                );
            }
            Ok(None) => {
                warn!("Scanning the QR code didn't produce a verification object");
            }
            Err(e) => {
                warn!("Scanning the QR code failed: {e:?}");

                // Exchange the cancellation, if any.
                showing_client.sync_once().await?;
                scanning_client.sync_once().await?;
            }
        }

        assert!(
            !shown_qr.is_done(),
            "The QR code verification on the showing side should not succeed"
        );
    } else {
        warn!(?shower, "No QR code could be generated");
    }

    assert!(!seconds_request.is_done(), "The verification request should not succeed");
    assert!(!thirds_request.is_done(), "The verification request should not succeed");

    // Let both clients catch up with whatever state the server has.
    second_client.sync_once().await?;
    third_client.sync_once().await?;

    // The third device should not have been verified.
    let thirds_own_device = third_client
        .encryption()
        .get_own_device()
        .await?
        .expect("The third client should have access to its own device");
    assert!(
        !thirds_own_device.is_cross_signed_by_owner(),
        "The third device should not be signed by the current identity"
    );

    let thirds_own_identity = third_client
        .encryption()
        .get_user_identity(&user_id)
        .await?
        .expect("The third client should know about its own identity");
    assert!(
        !thirds_own_identity.is_verified(),
        "The third client should not consider its own identity to be verified"
    );

    // The third client should not have received any private cross-signing keys.
    let cross_signing_status = third_client.encryption().cross_signing_status().await.unwrap();
    assert!(
        !cross_signing_status.has_master
            && !cross_signing_status.has_self_signing
            && !cross_signing_status.has_user_signing,
        "The third client should not have received any private cross-signing keys"
    );

    Ok(())
}

/// The device holding the stale private cross-signing keys shows the QR code,
/// the new device scans it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_qr_verification_with_stale_identity_stale_device_shows() -> Result<()> {
    assert_qr_verification_with_stale_identity_fails(
        "alice_stale_shows",
        IdentityChange::FullReset,
        QrShower::StaleDevice,
    )
    .await
}

/// The new device shows the QR code, the device holding the stale private
/// cross-signing keys scans it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_qr_verification_with_stale_identity_new_device_shows() -> Result<()> {
    assert_qr_verification_with_stale_identity_fails(
        "alice_new_shows",
        IdentityChange::FullReset,
        QrShower::NewDevice,
    )
    .await
}

/// Only the master key has been rotated. The device holding only the still
/// valid private self-signing key shows the QR code, the new device scans it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_qr_verification_with_rotated_master_key_stale_device_shows() -> Result<()> {
    assert_qr_verification_with_stale_identity_fails(
        "alice_master_stale_shows",
        IdentityChange::MasterKeyRotation,
        QrShower::StaleDevice,
    )
    .await
}

/// Only the master key has been rotated. The new device shows the QR code, the
/// device holding only the still valid private self-signing key scans it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_qr_verification_with_rotated_master_key_new_device_shows() -> Result<()> {
    assert_qr_verification_with_stale_identity_fails(
        "alice_master_new_shows",
        IdentityChange::MasterKeyRotation,
        QrShower::NewDevice,
    )
    .await
}
