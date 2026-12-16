# Changelog

All notable changes to this project will be documented in this file.

<!-- changelog start -->

## [0.21.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.21.0) - 2026-12-17

### Added

- After a client successfully verifies against another of the user's devices,
  the dehydration key is now requested via secret gossiping if it is not already
  cached, alongside the cross-signing keys and the backup decryption key.

  This is an experimental feature gated behind the `unstable-msc3814` feature
  flag. ([#6909](https://github.com/matrix-org/matrix-rust-sdk/pull/6909))
- Add experimental support for
  [MSC4350](https://github.com/matrix-org/matrix-spec-proposals/pull/4350),
  behind the `experimental-msc4350` feature.

  A message sent with a bridge bot's device on behalf of a ghost user is no
  longer reported as coming from a mismatched sender if the ghost has an
  "impersonatable" device that the bot's device signed, the bot's device is
  cross-signed, and, if the ghost has cross-signing keys, the ghost's
  self-signing key signed that device.

  If the ghost has no cross-signing keys, so only the bot vouches for the
  message, and the bot's identity changed after it was verified, the message is
  reported with a verification violation, the same as a message sent by the bot
  itself.

  `OlmMachine::set_impersonator_membership_check` has to be used to provide a
  check that the bot is a member of the room. Without one, impersonation is
  never accepted.
  ([#7251](https://github.com/matrix-org/matrix-rust-sdk/pull/7251))
- Add new method `matrix_sdk_crypto::x509::cert_matches_user_id` which verifies
  that an X.509 certificate matches a specific matrix user ID.
  ([#7581](https://github.com/matrix-org/matrix-rust-sdk/pull/7581))
- With the `unstable-msc3814` feature enabled, `Store::export_secret()` and
  `Store::import_secret()` now handle the dehydrated device pickle key, so it is
  served to devices that request it over secret gossiping.

  `DehydratedDeviceKey::from_base64()` and the `DEHYDRATION_KEY_SECRET_NAME`
  constant have also been added.
  ([#7588](https://github.com/matrix-org/matrix-rust-sdk/pull/7588))
- A dehydration key received via secret pushing is now imported directly into
  the store, provided the sending device is verified.

  Previously, the key was placed into the secret inbox, which is not necessary
  for the dehydration key since it has no server-side public half to check
  against.

  This is an experimental feature gated behind the `unstable-msc3814` feature
  flag. ([#7617](https://github.com/matrix-org/matrix-rust-sdk/pull/7617))

### Changed

- [**breaking**] Dehydrated device support (MSC3814) is now behind the
  `unstable-msc3814` feature flag. Enable it to keep using the
  `dehydrated_devices` module, `OlmMachine::dehydrated_devices()`,
  `DehydratedDeviceKey::from_slice()` and `DehydrationError`.
  ([#7582](https://github.com/matrix-org/matrix-rust-sdk/pull/7582))
- [**breaking**] `DehydrationError::PickleKeyLength` has been replaced by
  `DehydrationError::PickleKey`, which wraps a `vodozemac::KeyError`. An invalid
  key length is now reported as `KeyError::InvalidKeyLength`.
  ([#7588](https://github.com/matrix-org/matrix-rust-sdk/pull/7588))
- Include `README.md` in the `matrix-sdk-crypto` crate so builds from vendored
  sources don't break.
  ([#7599](https://github.com/matrix-org/matrix-rust-sdk/pull/7599))
- The key that encrypts a dehydrated device is now called the "dehydration key"
  in the documentation instead of the pickle key.

  This is done to bring the wording in line with [MSC3814]. No public names
  have been changed.

  [MSC3814]: [https://github.com/matrix-org/matrix-spec-proposals/pull/3814][https-github-com-matrix-org-matrix-spec-proposals-pull-3814] ([#7616](https://github.com/matrix-org/matrix-rust-sdk/pull/7616))

## [0.20.1](https://github.com/matrix-org/matrix-rust-sdk/tree/0.20.1) - 2026-12-17

### Security

- MATRIXSEC-2026-1882 (Critical,
  [GHSA-f7mj-mq4w-h54w](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-f7mj-mq4w-h54w))
- MATRIXSEC-2026-1897 (Critical,
  [GHSA-45gv-27rj-p9hg](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-45gv-27rj-p9hg))
- MATRIXSEC-2026-1903 (Critical,
  [GHSA-847h-2gmw-xp5h](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-847h-2gmw-xp5h))
- MATRIXSEC-2026-1894 (Critical,
  [GHSA-88h7-52fr-r3r8](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-88h7-52fr-r3r8))

## [0.20.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.20.0) - 2026-11-25

### Added

- Add `CryptoStore::delete_next_batch_token()` to explicitly remove an
  outdated/malformed `to_device` token from the store without replacing it.
  ([#7135](https://github.com/matrix-org/matrix-rust-sdk/pull/7135))
- Add `UserDevices::has_other_devices_to_verify_against`, which checks whether
  the user has a device, other than our own, that could be used for interactive
  verification.

  For a device to be considered, it must be cross-signed by its owner, able to
  receive Olm messages, and must not be a dehydrated device.
  ([#7328](https://github.com/matrix-org/matrix-rust-sdk/pull/7328))
- Add `OlmMachine::reset_cross_signing()`, which generates a new cross-signing
  identity without persisting it.

  It returns an `UncommittedCrossSigningReset` handle exposing the signing-keys
  upload request. Once the server has accepted the upload, calling
  `UncommittedCrossSigningReset::commit()` stores the new identity in the crypto
  store and returns the request to upload the signatures for the new keys.

  This lets callers avoid overwriting their identity of record when a reset is
  abandoned before the server accepts the new keys.
  `OlmMachine::bootstrap_cross_signing()` is unchanged in behaviour and now uses
  this API internally.
  ([#7341](https://github.com/matrix-org/matrix-rust-sdk/pull/7341))
- `UtdCause` has a new `Malformed` variant, used when an event could not be
  decrypted because it is malformed or otherwise impossible to decrypt. Clients
  should indicate that UTDs with this variant are broken and cannot be viewed.
  ([#7345](https://github.com/matrix-org/matrix-rust-sdk/pull/7345))
- Expose the capacities of the `CryptoStoreWrapper`'s broadcast channels as
  constants behind the `testing` feature, so tests in downstream crates can
  exercise channel overflow behaviour.
  ([#7476](https://github.com/matrix-org/matrix-rust-sdk/pull/7476))

### Changed

- When using X.509 identity signing, log details about the calculations done in
  the logic to check signature expiry dates.
  ([#7289](https://github.com/matrix-org/matrix-rust-sdk/pull/7289))
- Improvements to the logging written when handling interactive verification.
  ([#7441](https://github.com/matrix-org/matrix-rust-sdk/pull/7441))

### Fixed

- The inlined HTML script that extracts and renders Mermaid diagrams in the
  rustdoc has been included in the published crate source. Previously they were
  not, and the script was referenced in the rustdoc with a path relative to the
  monorepo root, which failed to resolve when individual crates are published,
  thus breaking rustdoc build on docs.rs.
  ([#7058](https://github.com/matrix-org/matrix-rust-sdk/pull/7058))
- Restore the logging of the user and device ID when creating an OlmMachine
  ([#7064](https://github.com/matrix-org/matrix-rust-sdk/pull/7064))
- [**breaking**] Enforce size limits for the rendezvous ID and base homeserver
  URL in the
  [MSC4388](https://github.com/matrix-org/matrix-spec-proposals/pull/4388)
  variant of the QR code.
  ([#7130](https://github.com/matrix-org/matrix-rust-sdk/pull/7130))
- Room keys imported from a backup or file export are no longer made
  undecryptable under the `CrossSignedOrLegacy` trust requirement once the
  sender's device is fetched via `/keys/query`. Previously, the device lookup
  replaced the session's sender data with less useful data, dropping its legacy
  flag, and its events failed with "The sending device is not known".
  ([#7172](https://github.com/matrix-org/matrix-rust-sdk/pull/7172))
- [**breaking**] The `shared_history` flag of `m.room_key` contents, exported
  room keys and backed-up room keys is now (de)serialized as `shared_history`,
  as defined in the Matrix specification, instead of `m.shared_history`. The
  previous `m.shared_history` name and the unstable
  `org.matrix.msc3061.shared_history` name are still accepted when
  deserializing. Previously, keys from spec-compliant senders were treated as
  not shareable with newly invited users. Versions of the SDK before this change
  do not recognize the `shared_history` name, so they read keys, exports, and
  backups written by this version as not shareable.
  ([#7190](https://github.com/matrix-org/matrix-rust-sdk/pull/7190))
- Decrypted `m.room_key` to-device events passed to the application now keep
  their `shared_history` flag. Previously, the flag was dropped when the session
  key was zeroized, so applications always saw it as `false`.
  ([#7256](https://github.com/matrix-org/matrix-rust-sdk/pull/7256))
- Ignore in-room verification requests addressed to another user, instead of
  surfacing them to every non-sender member of a room with more than two
  members. ([#7269](https://github.com/matrix-org/matrix-rust-sdk/pull/7269))
- SAS verification now cancels with `m.mismatched_commitment` instead of
  `m.key_mismatch` when the public key in the other side's
  `m.key.verification.key` event doesn't match the commitment from its
  `m.key.verification.accept` event, as the spec requires.
  ([#7270](https://github.com/matrix-org/matrix-rust-sdk/pull/7270))
- Clarify the docs of `LimitedUrl` and `QrCodeData::new_msc4388()`.
  `new_msc4388()` encodes the normalized form of the base URL in the QR code,
  and `LimitedUrl::as_bytes()` returns the exact bytes encoded in the QR code,
  which MSC4388 requires to be used in the additional authenticated data. These
  can differ from `LimitedUrl::as_str()` and `LimitedUrl::as_url()`, which
  return the normalised URL.
  ([#7434](https://github.com/matrix-org/matrix-rust-sdk/pull/7434))
- Decryption now retains the sticky marker of
  [MSC4354](https://github.com/matrix-org/matrix-spec-proposals/pull/4354) (the
  top-level `sticky` or `msc4354_sticky` property of the encrypted envelope) on
  the decrypted event.
  ([#7508](https://github.com/matrix-org/matrix-rust-sdk/pull/7508))

## [0.19.1](https://github.com/matrix-org/matrix-rust-sdk/tree/0.19.1) - 2026-09-18

### Fixed

- The inlined HTML script that extracts and renders Mermaid diagrams in the
  rustdoc has been included in the published crate source. Previously they were
  not, and the script was referenced in the rustdoc with a path relative to the
  monorepo root, which failed to resolve when individual crates are published,
  thus breaking rustdoc build on docs.rs.
  ([#7058](https://github.com/matrix-org/matrix-rust-sdk/pulls/7058))
- Restore the logging of the user and device ID when creating an OlmMachine
  ([#7064](https://github.com/matrix-org/matrix-rust-sdk/pulls/7064))

## [0.19.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.19.0) - 2026-09-16

### Security fixes

- Fix a panic in when the `CollectStrategy::IdentityBasedStrategy` is used for
  the `Device::encrypt_event_raw` or `OlmMachine::encrypt_content_for_devices`
  methods. ([#6670](https://github.com/matrix-org/matrix-rust-sdk/pull/6670),
  [GHSA-45pr-7vv7-f64m](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-45pr-7vv7-f64m))
)

### Removed

- [**breaking**] Removed `OwnUserIdentityData::is_identity_verified()`.

  This method asked whether we had verified another user's identity from the
  perspective of our own identity, and so only ever considered cross-signing.

  Use `UserIdentity::is_verified()` or `OtherUserIdentity::is_verified()`
  instead, which account for every root of trust we have in that identity,
  including an X.509 signature on its master key.
  ([#6962](https://github.com/matrix-org/matrix-rust-sdk/pull/6962))

### Added

- Introduces a new `x509` module that provides the `RawX509Signer` and
  `RawX509Verifier` traits, and an `X509Signature` type in the signature system.
  A signer and verifier can be injected via
  `OlmMachineBuilder::with_x509_signer` and
  `OlmMachineBuilder::with_x509_verifier`.

  When configured, the master key is additionally signed with the X.509 signer
  during `OwnUserIdentity::verify`, and other users' master keys can be verified
  against their X.509 signatures.

  Gated behind the `experimental-x509-identity-verification` feature.
  ([#6727](https://github.com/matrix-org/matrix-rust-sdk/pull/6727))

### Changed

- Only keep the latest gossip request for each secret.
  ([#6631](https://github.com/matrix-org/matrix-rust-sdk/pull/6631))
- [**breaking**] Add `OlmMachineBuilder` to help with construction of
  `OlmMachine`. `OlmMachine::with_store` is removed, and callers should use the
  builder instead.
  ([#6658](https://github.com/matrix-org/matrix-rust-sdk/pull/6658))
- Accept `impl Into<Signature>` in `Signatures::add_signature`.

  [**breaking**] Make `OlmMachine::bootstrap_cross_signing` fallible to allow
  future signing implementations to produce errors. Further introduces
  `CrossSigningBootstrapError` to enumerate possible failure cases.

  [**breaking**] Removed `Account::sign_master_key`, as the master key is signed
  automatically when calling `OwnUserIdentity::verify`
  ([#6715](https://github.com/matrix-org/matrix-rust-sdk/pull/6715))
- Make X.509 signing an async operation, meaning that the experimental
  `RawX509Signer::sign` now returns a Future.
  ([#6867](https://github.com/matrix-org/matrix-rust-sdk/pull/6867))
- Change the return type of X509Signer::validity_not_after to Duration to make
  it easier for downstream crates to implement.
  ([#6904](https://github.com/matrix-org/matrix-rust-sdk/pull/6904))
- A user identity whose master key carries a valid X.509 signature chaining to
  one of the configured trust anchors now confers trust on that user's devices.

  Previously, such an identity was reported as verified by
  `UserIdentity::is_verified()`, but its devices would still be reported as
  unverified by `Device::is_verified()`, and the room key sharing strategies
  withheld room keys from them.

  Requires the `experimental-x509-identity-verification` feature and a
  configured X.509 verifier.
  ([#6962](https://github.com/matrix-org/matrix-rust-sdk/pull/6962))
- Move `types::Signature` and `types::Signatures` into submodules of `types`.
  ([#6660](https://github.com/matrix-org/matrix-rust-sdk/pull/6660))
- Move logic for parsing base64-encoded signatures into `Signature`.
  ([#6673](https://github.com/matrix-org/matrix-rust-sdk/pull/6673))

### Fixed

- [**breaking**] The `OlmMachine::receive_sync_changes()` method now correctly
  treats a missing one-time key count to mean that zero one-time keys exist on
  the homeserver.

  A new method `OlmMachine::receive_sync_changes_msc4186()` was added if the
  MSC4816 semantics for one-time key counts should be used.
  ([#6780](https://github.com/matrix-org/matrix-rust-sdk/pull/6780))
- [**breaking**] `Sas::emoji()` and `Sas::emoji_index()` now return `None` when
  the emoji method was not part of the negotiated short authentication string
  methods, instead of returning an emoji representation the remote side never
  agreed to display. Previously a client that offered only the (mandatory)
  `decimal` method would negotiate `["decimal"]` in the
  `m.key.verification.accept` event, yet a peer built on this crate would still
  be handed emoji and could show them to its user — leaving the two users
  comparing a decimal string against emoji, two incomparable projections of the
  same SAS bytes.
  ([#6945](https://github.com/matrix-org/matrix-rust-sdk/pull/6945))
- Any failures that occur while signing the cross-signing identity with X.509
  no longer break bootstrapping entirely.

  Previously, if signing was unavailable, for example because the hardware key
  holding was not present or the user dismissed its PIN prompt, etc., creating
  the cross-signing identity failed outright and left the user with no
  cross-signing keys at all. Instead, the identity is left unsigned, although
  may be signed later by a call to `OwnUserIdentity::refresh_x509_signature`.

  Only impactful when the `experimental-x509-identity-verification` feature is
  enabled. ([#6990](https://github.com/matrix-org/matrix-rust-sdk/pull/6990))

## [0.18.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.18.0) - 2026-06-02

### Fixed

- Upgrade Ruma to 0.16.0, fixing a deserialization issue for
  `m.key.verification.accept` events.
  ([#6628](https://github.com/matrix-org/matrix-rust-sdk/pull/6628))

## [0.17.0] - 2026-05-08

### Security fixes

- Check the user ID in the `sender_device_keys` property of Olm-encrypted
to-device events to prevent sender spoofing by homeserver owners.
([#6553](https://github.com/matrix-org/matrix-rust-sdk/pull/6553))

  Resolves:
  [GHSA-wfq4-36m3-9g42](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-wfq4-36m3-9g42)
  / [CVE-2026-45056](https://www.cve.org/CVERecord?id=CVE-2026-45056).

### Features

- [**breaking**] Change to the stable identifiers for `m.room_key_bundle`,
  `m.history_not_shared` and `m.shared_history`. We still support reading the
  unstable identifiers.
  ([#6467](https://github.com/matrix-org/matrix-rust-sdk/pull/6467))
- Add support for MSC4385.
  ([#6164](https://github.com/matrix-org/matrix-rust-sdk/pull/6164))
  - Add new method `OlmMachine::push_secret_to_verified_devices`.
  - Pushed secrets that we receive from verified devices are added to the
    secrets inbox.
- Add `Store::{store,clear}_room_pending_key_bundle`,
  `CryptoStore::get_pending_key_bundle_details_for_room` and
  `CryptoStore::get_all_rooms_pending_key_bundle`, which can be used by
  applications to track whether they are expecting an
  [MSC4268](https://github.com/matrix-org/matrix-spec-proposals/pull/4268) key
  bundle. ([#6199](https://github.com/matrix-org/matrix-rust-sdk/pull/6199)),
  ([#6233](https://github.com/matrix-org/matrix-rust-sdk/pull/6233)),
- Add MSC4388 support to the QrcodeData struct.
  ([#6089](https://github.com/matrix-org/matrix-rust-sdk/pull/6089))
- Improved logging when we are sending secrets in `GossipMachine`.
  ([#6074](https://github.com/matrix-org/matrix-rust-sdk/pull/6074))
  ([#6083](https://github.com/matrix-org/matrix-rust-sdk/pull/6083))
- Added a new field `forwarder` to `InboundGroupSession` of type
  `ForwarderData`, which stores information about the forwarder of a session
  shared in a room key bundle under
  [MSC4268](https://github.com/matrix-org/matrix-spec-proposals/pull/4268).
  ([#5980])([https://github.com/matrix-org/matrix-rust-sdk/pull/5980][https-github-com-matrix-org-matrix-rust-sdk-pull-5980])
- The `OutboundGroupSession` and `OlmMachine` now return the `EncryptionInfo`
  used when encrypting raw events.
  ([#5936](https://github.com/matrix-org/matrix-rust-sdk/pull/5936))
- Expose a new method `CryptoStore::has_downloaded_all_room_keys`, used to track
  whether the client has previously downloaded historical room keys for a given
  room from key backup prior to building an
  [MSC4268](https://github.com/matrix-org/matrix-spec-proposals/pull/4268) room
  key bundle. ([#6017](https://github.com/matrix-org/matrix-rust-sdk/pull/6017))
  ([#6044](https://github.com/matrix-org/matrix-rust-sdk/pull/6044))

### Refactor

- Re-introduce cross-process lock generation logic in `OlmMachine`
  ([#6496](https://github.com/matrix-org/matrix-rust-sdk/pull/6496))
- [**breaking**] The `MegolmV1BackupKey::encrypt` now returns a `Result`
  ([#6477](https://github.com/matrix-org/matrix-rust-sdk/pull/6477))
- [**breaking**] `CryptoStore::get_secrets_from_inbox` now returns a `Vec` of
  the secrets as strings, rather than a `Vec` of `GossippedSecret` structs.
  ([#6164](https://github.com/matrix-org/matrix-rust-sdk/pull/6164))
- [**breaking**] `store::types::Changes::sessions` now stores a `Vec` of
  `SecretsInboxItem`.
  ([#6164](https://github.com/matrix-org/matrix-rust-sdk/pull/6164))
- **breaking** The `BackupDecryptionKey::new` and `DehydratedDeviceKey::new`
  methods became infallible, they don't return a `Result` anymore.
  ([#5502](https://github.com/matrix-org/matrix-rust-sdk/pull/5502))
- [**breaking**] Remove cross-process lock generation logic from `OlmMachine`,
  which is now implemented more generally in
  `matrix_sdk_common::cross_process_lock::CrossProcessLock`.
  ([#6326](https://github.com/matrix-org/matrix-rust-sdk/pull/6326))
- [**breaking**] The `MediaEncryptionInfo` fields changed to match the new
  fields of `EncryptedFile` from Ruma. The serialized JSON format did not change
  and still matches the format of `EncryptedFile` defined in the spec, without
  the `url` field. The `DecryptorError::KeyNonceLength` variant was removed
  because the length of the key and nonce are now enforced in
  `MediaEncryptionInfo`.
  ([#6346](https://github.com/matrix-org/matrix-rust-sdk/pull/6346))
- [**breaking**] Removed `WithLocking` from `EncryptionSyncService` and replaced
  it with `CrossProcessLockConfig`.
  ([#6160](https://github.com/matrix-org/matrix-rust-sdk/pull/6160))
- [**breaking**] The QrcodeData struct has been reworked in preparation to
  support MSC4388. The fields of the QrcodeData struct are not anymore publicly
  accessible. The `mode_data()` method has been renamed to `intent_data()` and
  returns an MSC-specific struct now. The `rendezvous_url()` method has been
  removed.
  ([#6081](https://github.com/matrix-org/matrix-rust-sdk/pull/6081))
- [**breaking**] The `message-ids` feature has been removed. It was already a
  no-op and has now been eliminated entirely.
  ([#5963](https://github.com/matrix-org/matrix-rust-sdk/pull/5963))

## [0.16.1] - 2026-05-08

### Bug fixes

- Check the user ID in the `sender_device_keys` property of Olm-encrypted
to-device events to prevent sender spoofing by homeserver owners.
([#6553](https://github.com/matrix-org/matrix-rust-sdk/pull/6553))

## [0.16.0] - 2025-12-04

### Features

- When we receive an inbound Megolm session from two different sources, merge
  the two copies together to get the best of both.
  ([#5865](https://github.com/matrix-org/matrix-rust-sdk/pull/5865)
- When constructing a key bundle for history sharing, if we had received a key
  bundle ourselves, in which one or more sessions was marked as "history not
  shared", pass that on to the new user.
  ([#5820](https://github.com/matrix-org/matrix-rust-sdk/pull/5820)
- Expose new method `CryptoStore::get_withheld_sessions_by_room_id`.
  ([#5819](https://github.com/matrix-org/matrix-rust-sdk/pull/5819))
- Use new withheld code in key bundles for sessions not marked as
  `shared_history`.
  ([#5807](https://github.com/matrix-org/matrix-rust-sdk/pull/5807),
  ([#5834](https://github.com/matrix-org/matrix-rust-sdk/pull/5834))
- Improve feedback support for shared history when downloading room key
  bundles.
  ([#5737](https://github.com/matrix-org/matrix-rust-sdk/pull/5737))
  - Add `RoomKeyWithheldEntry` enum, wrapping either a received to-device
    `m.room_key.withheld` event or its content, if derived from a downloaded
    room key bundle.
  - `OlmMachine::receive_room_key_bundle` now appends withheld key information
    to the store.
  - [**breaking**] `Changes::withheld_session_info` now stores a
    `RoomKeyWithheldEntry` in each `room-id`-`session-id` entry.
  - [**breaking**] `CryptoStore::get_withheld_info` now returns
    `Result<Option<RoomKeyWithheldEntry>>`. This change also affects
    `MemoryStore`.
- [**breaking**] Add `name` fields to some of the variants of
  `store::SecretImportError` to indicate what secret was being imported when the
  error occurred.
  ([#5647](https://github.com/matrix-org/matrix-rust-sdk/pull/5647))

### Bug fixes

- Fix a bug which caused encrypted to-device messages from unknown devices to be
  ignored. ([#5763](https://github.com/matrix-org/matrix-rust-sdk/pull/5763))
- Fix a bug which caused history shared on invite to be ignored when "exclude
  insecure devices" was enabled.
  ([#5763](https://github.com/matrix-org/matrix-rust-sdk/pull/5763))
- Fix a bug introduced in 0.14.0 which meant that the serialization of the value
  returned by `OtherUserIdentity::verification_request_content` did not include
  a `msgtype` field.
  ([#5642](https://github.com/matrix-org/matrix-rust-sdk/pull/5642))

## [0.14.0] - 2025-09-04

### Features

- Log message index for Megolm sessions received over encrypted to-device
  messages. ([#5599](https://github.com/matrix-org/matrix-rust-sdk/pull/5599))
- Add `RoomSettings::encrypt_state_events` flag.
  ([#5511](https://github.com/matrix-org/matrix-rust-sdk/pull/5511))
- Make sure to accept historic room key bundles only if the sender is trusted
  enough.
  ([#5510](https://github.com/matrix-org/matrix-rust-sdk/pull/5510))
- [**breaking**]: When in "exclude insecure devices" mode, refuse to decrypt
  incoming to-device messages from unverified devices, except for some
  exceptions for certain event types. To support this, a new variant has been
  added to `ProcessedToDeviceEvent`: `UnverifiedSender`, which is returned from
  `OlmMachine::receive_sync_changes` when we are excluding insecure devices and
  the sender's device is not verified. Also, several methods now take a
  `DecryptionSettings` argument to allow controlling the processing of to-device
  events based on those settings. To recreate the previous behaviour pass in:
  `DecryptionSettings { sender_device_trust_requirement: TrustRequirement::Untrusted }`. <!-- rumdl-disable-line MD013 -->
  Affected methods are `OlmMachine::receive_sync_changes`,
  `RehydratedDevice::receive_events`, and several internal methods.
  ([#5319](https://github.com/matrix-org/matrix-rust-sdk/pull/5319))
- [**breaking**] The `Device::encrypt_event_raw` and (experimental)
  `OlmMachine::encrypt_content_for_devices` have new `share_strategy` parameters
  to ensure that the recipients are sufficiently trusted.
  ([#5457](https://github.com/matrix-org/matrix-rust-sdk/pull/5457/))

### Refactor

- [**breaking**] The `sender_key` and `device_id` fields of
  `encrypted::MegolmV1AesSha2Content` and
  `room_key_request::MegolmV1AesSha2Content` are now optional. The have been
  deprecated in Matrix 1.3 and are no longer required.
  ([#5489](https://github.com/matrix-org/matrix-rust-sdk/pull/5489))

## [0.13.0] - 2025-07-10

### Features

- [**breaking**] Add a new `VerificationLevel::MismatchedSender` to indicate
  that the sender of an event appears to have been tampered with.
  ([#5219](https://github.com/matrix-org/matrix-rust-sdk/pull/5219))

### Refactor

- [**breaking**] The `PendingChanges`, `Changes`, `StoredRoomKeyBundleData`,
  `TrackedUser`, `IdentityChanges`, `DeviceChanges`, `DeviceUpdates`,
  `IdentityUpdates`, `BackupDecryptionKey`, `DehydratedDeviceKey`,
  `RoomKeyCounts`, `BackupKeys`, `CrossSigningKeyExport`, `UserKeyQueryResult`,
  `RoomSettings`, `RoomKeyInfo`, and `RoomKeyWithheldInfo` types have been moved
  from the `store` module into a new `store/types` module.
  ([#5177](https://github.com/matrix-org/matrix-rust-sdk/pull/5177))

## [0.12.0] - 2025-06-10

### Features

- [**breaking**] The `ProcessedToDeviceEvent::Decrypted` variant now also have
  an `EncryptionInfo` field. Format changed from
  `Decrypted(Raw<AnyToDeviceEvent>)` to
  `Decrypted { raw: Raw<AnyToDeviceEvent>, encryption_info: EncryptionInfo) }`
  ([#5074](https://github.com/matrix-org/matrix-rust-sdk/pull/5074))

- [**breaking**] Move `session_id` from `EncryptionInfo` to `AlgorithmInfo` as
  it is megolm specific. Use `EncryptionInfo::session_id()` helper for quick
  access. ([#4981](https://github.com/matrix-org/matrix-rust-sdk/pull/4981))

- Send stable identifier `sender_device_keys` for MSC4147 (Including device
  keys with Olm-encrypted events).
  ([#4964](https://github.com/matrix-org/matrix-rust-sdk/pull/4964))

- Add experimental APIs for sharing encrypted room key history with new members,
  `Store::build_room_key_bundle` and `OlmMachine::share_room_key_bundle_data`.
  ([#4775](https://github.com/matrix-org/matrix-rust-sdk/pull/4775),
  [#4864](https://github.com/matrix-org/matrix-rust-sdk/pull/4864))

- Check the `sender_device_keys` field on _all_ incoming Olm-encrypted to-device
  messages and ignore any to-device messages which include the field but whose
  data is invalid (as per
  [MSC4147](https://github.com/matrix-org/matrix-spec-proposals/pull/4147)).
  ([#4922](https://github.com/matrix-org/matrix-rust-sdk/pull/4922))

- Fix bug which caused room keys to be unnecessarily rotated on every send in
  the presence of blacklisted/withheld devices in the room.
  ([#4954](https://github.com/matrix-org/matrix-rust-sdk/pull/4954))

- Fix [#2729](https://github.com/matrix-org/matrix-rust-sdk/issues/2729) which
  in rare cases can cause room key oversharing.
  ([#4975](https://github.com/matrix-org/matrix-rust-sdk/pull/4975))

- [**breaking**] `OlmMachine.receive_sync_changes` returns now a list of
  `ProcessedToDeviceEvent` instead of a list of `Raw<AnyToDeviceEvent>`. With
  variants like `Decrypted`|`UnableToDecrypt`|`PlainText`|`NotProcessed`. This
  allows for example to make the difference between an event sent in clear and
  an event successfully decrypted. For quick compatibility a helper
  `ProcessedToDeviceEvent::to_raw` allows to map back to the previous behaviour.
  ([#4935](https://github.com/matrix-org/matrix-rust-sdk/pull/4935))

## [0.11.1] - 2025-06-10

### Security fixes

- Check the sender of an event matches owner of session, preventing sender
  spoofing by homeserver owners.
  [13c1d20](https://github.com/matrix-org/matrix-rust-sdk/commit/13c1d2048286bbabf5e7bc6b015aafee98f04d55)
  (High, [CVE-2025-48937](https://www.cve.org/CVERecord?id=CVE-2025-48937),
  [GHSA-x958-rvg6-956w](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-x958-rvg6-956w)).

### Bug fixes

- Remove a wildcard enum variant import which breaks compilation if used with
  `tracing-attributes` version `0.1.29`. This is a workaround for a bug in
  `tracing-attributes`.
  ([#5190](https://github.com/matrix-org/matrix-rust-sdk/issues/5190))
  ([#5191](https://github.com/matrix-org/matrix-rust-sdk/issues/5191))
  ([#5193](https://github.com/matrix-org/matrix-rust-sdk/issues/5193))

## [0.11.0] - 2025-04-11

### Features

- [**breaking**] Add support for the shared history flag defined in
  [MSC3061](https://github.com/matrix-org/matrix-spec-proposals/pull/3061).
  The shared history flag is now respected when room keys are received as an
  `m.room_key` event as well as when they are imported from a backup or a file
  export. We also ensure to set the flag when we send out room keys. Due to
  this, a new argument to the constructor for `room_key::MegolmV1AesSha2Content`
  has been added and `PickledInboundGroupSession` has received a new
  `shared_history` field that defaults to `false.`
  ([#4700](https://github.com/matrix-org/matrix-rust-sdk/pull/4700))

- Have the `RoomIdentityProvider` return processing changes when identities
  transition to `IdentityState::Verified` too.
  ([#4670](https://github.com/matrix-org/matrix-rust-sdk/pull/4670))

## [0.10.0] - 2025-02-04

### Features

- [**breaking**] `CollectStrategy::DeviceBasedStrategy` is now split into three
  separate strategies (`AllDevices`, `ErrorOnVerifiedUserProblem`,
  `OnlyTrustedDevices`), to make the behaviour clearer.
  ([#4581](https://github.com/matrix-org/matrix-rust-sdk/pull/4581))

- Accept stable identifier `sender_device_keys` for MSC4147 (Including device
  keys with Olm-encrypted events).
  ([#4420](https://github.com/matrix-org/matrix-rust-sdk/pull/4420))

- Room keys are not shared with unsigned dehydrated devices.
  ([#4551](https://github.com/matrix-org/matrix-rust-sdk/pull/4551))

## [0.9.0] - 2024-12-18

### Features

- [**breaking**] Expose new API
  `DehydratedDevices::get_dehydrated_device_pickle_key`,
  `DehydratedDevices::save_dehydrated_device_pickle_key` and
  `DehydratedDevices::delete_dehydrated_device_pickle_key` to store/load the
  dehydrated device pickle key. This allows client to automatically rotate
  the dehydrated device to avoid one-time-keys exhaustion and to_device
  accumulation.
  `DehydratedDevices::keys_for_upload` and
  `DehydratedDevices::rehydrate` now use the `DehydratedDeviceKey` as parameter
  instead of a raw byte array. Use `DehydratedDeviceKey::from_bytes` to migrate.
  ([#4383](https://github.com/matrix-org/matrix-rust-sdk/pull/4383))

- Add extra logging in `OtherUserIdentity::pin_current_master_key` and
  `OtherUserIdentity::withdraw_verification`.
  ([#4415](https://github.com/matrix-org/matrix-rust-sdk/pull/4415))

- Added new `UtdCause` variants `WithheldForUnverifiedOrInsecureDevice` and
  `WithheldBySender`. These variants provide clearer categorization for expected
  Unable-To-Decrypt (UTD) errors when the sender either did not wish to share or
  was unable to share the room_key.
  ([#4305](https://github.com/matrix-org/matrix-rust-sdk/pull/4305))

- `UtdCause` has two new variants that replace the existing `HistoricalMessage`:
  `HistoricalMessageAndBackupIsDisabled` and
  `HistoricalMessageAndDeviceIsUnverified`. These give more detail about what
  went wrong and allow us to suggest to users what actions they can take to fix
  the problem. See the doc comments on these variants for suggested wording.
  ([#4384](https://github.com/matrix-org/matrix-rust-sdk/pull/4384))

## [0.8.0] - 2024-11-19

### Features

- Pin identity when we withdraw verification.
- Expose new method `OlmMachine::room_keys_withheld_received_stream`, to allow
  applications to receive notifications about received `m.room_key.withheld`
  events.
  ([#3660](https://github.com/matrix-org/matrix-rust-sdk/pull/3660)),
  ([#3674](https://github.com/matrix-org/matrix-rust-sdk/pull/3674))

- Expose new method `OlmMachine::clear_crypto_cache()`, with FFI bindings.
  ([#3462](https://github.com/matrix-org/matrix-rust-sdk/pull/3462))

- Expose new method `OlmMachine::upload_device_keys()`.
  ([#3457](https://github.com/matrix-org/matrix-rust-sdk/pull/3457))

- Expose new method `CryptoStore::import_room_keys`.
  ([#3448](https://github.com/matrix-org/matrix-rust-sdk/pull/3448))

- Expose new method `BackupMachine::backup_version`.
  ([#3320](https://github.com/matrix-org/matrix-rust-sdk/pull/3320))

- Add data types to parse the QR code data for the QR code login defined in.
  [MSC4108](https://github.com/matrix-org/matrix-spec-proposals/pull/4108)

- Expose new method `CryptoStore::clear_caches`.
  ([#3338](https://github.com/matrix-org/matrix-rust-sdk/pull/3338))

- Expose new method `OlmMachine::device_creation_time`.
  ([#3275](https://github.com/matrix-org/matrix-rust-sdk/pull/3275))

- Log more details about the Olm session after encryption and decryption.
  ([#3242](https://github.com/matrix-org/matrix-rust-sdk/pull/3242))

- When Olm message decryption fails, report the error code(s) from the failure.
  ([#3212](https://github.com/matrix-org/matrix-rust-sdk/pull/3212))

- Expose new methods `OlmMachine::set_room_settings` and
  `OlmMachine::get_room_settings`.
  ([#3042](https://github.com/matrix-org/matrix-rust-sdk/pull/3042))

- Add new properties `session_rotation_period` and
  `session_rotation_period_msgs` to `store::RoomSettings`.
  ([#3042](https://github.com/matrix-org/matrix-rust-sdk/pull/3042))

- Fix bug which caused `SecretStorageKey` to incorrectly reject secret storage
  keys whose metadata lacked check fields.
  ([#3046](https://github.com/matrix-org/matrix-rust-sdk/pull/3046))

- Add new API `Device::encrypt_event_raw` that allows
  to encrypt an event to a specific device.
  ([#3091](https://github.com/matrix-org/matrix-rust-sdk/pull/3091))

- Add new API `store::Store::export_room_keys_stream` that provides room
  keys on demand.

- Include event timestamps on logs from event decryption.
  ([#3194](https://github.com/matrix-org/matrix-rust-sdk/pull/3194))

### Refactor

- Fix [#4424](https://github.com/matrix-org/matrix-rust-sdk/issues/4424) Failed
  storage upgrade for "PreviouslyVerifiedButNoLonger". This bug caused errors to
  occur when loading crypto information from storage, which typically prevented
  apps from starting correctly.
  ([#4430](https://github.com/matrix-org/matrix-rust-sdk/pull/4430))

- Add new method `OlmMachine::try_decrypt_room_event`.
  ([#4116](https://github.com/matrix-org/matrix-rust-sdk/pull/4116))

- Add reason code to
  `matrix_sdk_common::deserialized_responses::UnableToDecryptInfo`.
  ([#4116](https://github.com/matrix-org/matrix-rust-sdk/pull/4116))

- [**breaking**] The `UserIdentity` struct has been renamed to
  `OtherUserIdentity`.
  ([#4036](https://github.com/matrix-org/matrix-rust-sdk/pull/4036]))

- [**breaking**] The `UserIdentities` enum has been renamed to `UserIdentity`.
  ([#4036](https://github.com/matrix-org/matrix-rust-sdk/pull/4036]))

- Change the withheld code for keys not shared due to the
  `IdentityBasedStrategy`, from `m.unauthorised` to `m.unverified`.
  ([#3985](https://github.com/matrix-org/matrix-rust-sdk/pull/3985))

- Improve logging for undecryptable Megolm events.
  ([#3989](https://github.com/matrix-org/matrix-rust-sdk/pull/3989))

- Miscellaneous improvements to logging for verification and `OwnUserIdentity`
  updates.
  ([#3949](https://github.com/matrix-org/matrix-rust-sdk/pull/3949))

- Update `SenderData` on existing inbound group sessions when we receive
  updates via `/keys/query`.
  ([#3849](https://github.com/matrix-org/matrix-rust-sdk/pull/3849))

- Add message IDs to all outgoing to-device messages encrypted by
  `matrix-sdk-crypto`. The `message-ids` feature of `matrix-sdk-crypto` and
  `matrix-sdk-base` is now a no-op.
  ([#3776](https://github.com/matrix-org/matrix-rust-sdk/pull/3776))

- Log the content of received `m.room_key.withheld` to-device events.
  ([#3591](https://github.com/matrix-org/matrix-rust-sdk/pull/3591))

- Attempt to decrypt bundled events (reactions and the latest thread reply) if
  they are found in the unsigned part of an event.
  ([#3468](https://github.com/matrix-org/matrix-rust-sdk/pull/3468))

- Sign the device keys with the user-identity (i.e. cross-signing keys) if
  we're uploading the device keys and if the cross-signing keys are available.
  This approach eliminates the need to upload signatures in a separate request,
  ensuring that other users/devices will never encounter this device without a
  signature from their user identity. Consequently, they will never see the
  device as unverified.
  ([#3453](https://github.com/matrix-org/matrix-rust-sdk/pull/3453))

- Avoid emitting entries from `identities_stream_raw` and `devices_stream` when
  we receive a `/keys/query` response which shows that no devices changed.
  ([#3442](https://github.com/matrix-org/matrix-rust-sdk/pull/3442))

- Fallback keys are rotated in a time-based manner, instead of waiting for the
  server to tell us that a fallback key got used.
  ([#3151](https://github.com/matrix-org/matrix-rust-sdk/pull/3151))

Breaking changes:

- [**breaking**] `VerificationRequestState::Transitioned` now includes a new
  field `other_device_data` of type `DeviceData`.
  ([#4153](https://github.com/matrix-org/matrix-rust-sdk/pull/4153))

- [**breaking**] `OlmMachine::decrypt_room_event` now returns a
  `DecryptedRoomEvent` type, instead of the more generic `TimelineEvent` type.

- [**breaking**] **NOTE**: this version causes changes to the format of the
  serialised data in the CryptoStore, meaning that, once upgraded, it will not
  be possible to roll back applications to earlier versions without breaking
  user sessions.

- [**breaking**] Renamed `VerificationLevel::PreviouslyVerified` to
  `VerificationLevel::VerificationViolation`.

- [**breaking**] `OlmMachine::decrypt_room_event` now takes a
  `DecryptionSettings` argument, which includes a `TrustRequirement` indicating
  the required trust level for the sending device. When it is called with
  `TrustRequirement` other than `TrustRequirement::Unverified`, it may return
  the new `MegolmError::SenderIdentityNotTrusted` variant if the sending device
  does not satisfy the required trust level.
  ([#3899](https://github.com/matrix-org/matrix-rust-sdk/pull/3899))

- [**breaking**] Change the structure of the `SenderData` enum to separate
  variants for previously-verified, unverified and verified.
  ([#3877](https://github.com/matrix-org/matrix-rust-sdk/pull/3877))

- [**breaking**] Where `EncryptionInfo` is returned it may include the new
  `PreviouslyVerified` variant of `VerificationLevel` to indicate that the user
  was previously verified and is no longer verified.
  ([#3877](https://github.com/matrix-org/matrix-rust-sdk/pull/3877))

- [**breaking**] Expose new methods `OwnUserIdentity::was_previously_verified`,
  `OwnUserIdentity::withdraw_verification`, and
  `OwnUserIdentity::has_verification_violation`, which track whether our own
  identity was previously verified.
  ([#3846](https://github.com/matrix-org/matrix-rust-sdk/pull/3846))

- [**breaking**] Add a new `error_on_verified_user_problem` property to
  `CollectStrategy::DeviceBasedStrategy`, which, when set, causes
  `OlmMachine::share_room_key` to fail with an error if any verified users on
  the recipient list have unsigned devices, or are no longer verified.

  When `CollectStrategy::IdentityBasedStrategy` is used,
  `OlmMachine::share_room_key` will fail with an error if any verified users on
  the recipient list are no longer verified, or if our own device is not
  properly cross-signed.

  Also remove `CollectStrategy::new_device_based`: callers should construct a
  `CollectStrategy::DeviceBasedStrategy` directly.

  `EncryptionSettings::new` now takes a `CollectStrategy` argument, instead of a
  list of booleans.
  ([#3810](https://github.com/matrix-org/matrix-rust-sdk/pull/3810))
  ([#3816](https://github.com/matrix-org/matrix-rust-sdk/pull/3816))
  ([#3896](https://github.com/matrix-org/matrix-rust-sdk/pull/3896))

- [**breaking**] Remove the method `OlmMachine::clear_crypto_cache()`, crypto
  stores are not supposed to have any caches anymore.

- [**breaking**] Add a `custom_account` argument to the
  `OlmMachine::with_store()` method, this allows users to learn their identity
  keys before they get access to the user and device ID.
  ([#3451](https://github.com/matrix-org/matrix-rust-sdk/pull/3451))

- [**breaking**] Add a `backup_version` argument to `CryptoStore`'s
  `inbound_group_sessions_for_backup`,
  `mark_inbound_group_sessions_as_backed_up` and `inbound_group_session_counts`
  methods. ([#3253](https://github.com/matrix-org/matrix-rust-sdk/pull/3253))

- [**breaking**] Rename the `OlmMachine::invalidate_group_session` method to
  `OlmMachine::discard_room_key`.

- [**breaking**] Move `OlmMachine::export_room_keys` to
  `matrix_sdk_crypto::store::Store`. (Call it with
  `olm_machine.store().export_room_keys(...)`.)

- [**breaking**] Add new `dehydrated` property to
  `olm::account::PickledAccount`.
  ([#3164](https://github.com/matrix-org/matrix-rust-sdk/pull/3164))

- [**breaking**] Remove deprecated `OlmMachine::import_room_keys`.
  ([#3448](https://github.com/matrix-org/matrix-rust-sdk/pull/3448))

- [**breaking**] Add the `SasState::Created` variant to differentiate the state
  between the party that sent the verification start and the party that received
  it.

- [**breaking**] Deprecate `BackupMachine::import_backed_up_room_keys`.
  ([#3448](https://github.com/matrix-org/matrix-rust-sdk/pull/3448))

## 0.7.2

### Security fixes

- Fix `UserIdentity::is_verified` to take into account our own identity
  [#d8d9dae](https://github.com/matrix-org/matrix-rust-sdk/commit/d8d9dae9d77bee48a2591b9aad9bd2fa466354cc)
  (Moderate,
  [GHSA-4qg4-cvh2-crgg](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-4qg4-cvh2-crgg)).

## 0.7.1

### Security fixes

- Don't log the private part of the backup key, introduced in
  [#71136e4](https://github.com/matrix-org/matrix-rust-sdk/commit/71136e44c03c79f80d6d1a2446673bc4d53a2067).

## 0.7.0

- Add method to mark a list of inbound group sessions as backed up:
  `CryptoStore::mark_inbound_group_sessions_as_backed_up`

- `OlmMachine::toggle_room_key_forwarding` is replaced by two separate methods:

  - `OlmMachine::set_room_key_requests_enabled`, which controls whether
    outgoing room key requests are enabled, and:

  - `OlmMachine::set_room_key_forwarding_enabled`, which controls whether we
    automatically reply to incoming room key requests.

  `OlmMachine::is_room_key_forwarding_enabled` is updated to return the setting
  of `OlmMachine::set_room_key_forwarding_enabled`, while
  `OlmMachine::are_room_key_requests_enabled` is added to return the setting of
  `OlmMachine::set_room_key_requests_enabled`.

  ([#2902](https://github.com/matrix-org/matrix-rust-sdk/pull/2902))

- Improve performance of `share_room_key`.
  ([#2862](https://github.com/matrix-org/matrix-rust-sdk/pull/2862))

- `get_missing_sessions`: Don't block waiting for `/keys/query` requests on
  blacklisted servers, and improve performance.
  ([#2845](https://github.com/matrix-org/matrix-rust-sdk/pull/2845))

- Generalize `olm::Session::encrypt` to accept any value implementing
  `Serialize` for the `value` parameter, instead of specifically
  `serde_json::Value`. Note that references to `Serialize`-implementing types
  themselves implement `Serialize`.

- Change the argument to `OlmMachine::receive_sync_changes` to be an
  `EncryptionSyncChanges` struct packing all the arguments instead of many
  single arguments. The new `next_batch_token` field there should be the
  `next_batch` value read from the latest sync response.

- Handle missing devices in `/keys/claim` responses.
  ([#2805](https://github.com/matrix-org/matrix-rust-sdk/pull/2805))

- Add the higher level decryption method `decrypt_session_data` to the
  `BackupDecryptionKey` type.

- Add a higher level method to create signatures for the backup info. The
  `OlmMachine::backup_machine()::sign_backup()` method can be used to add
  signatures to a `RoomKeyBackupInfo`.

- Remove the `backups_v1` feature, backups support is now enabled by default.
- Use the `Signatures` type as the return value for the
  `MegolmV1BackupKey::signatures()` method.

- Add two new methods to import room keys,
  `OlmMachine::store()::import_exported_room_keys()` for file exports and
  `OlmMachine::backup_machine()::import_backed_up_room_keys()` for backups. The
  `OlmMachine::import_room_keys()` method is now deprecated.

- The parameter order of `OlmMachine::encrypt_room_event_raw` and
  `OutboundGroupSession::encrypt` has changed, `content` is now last
  - The parameter type of `content` has also changed, from `serde_json::Value`
    to `&Raw<AnyMessageLikeEventContent>`

- Change the return value of `bootstrap_cross_signing` so it returns an extra
  keys upload request. The three requests must be sent in the order they
  appear in the return tuple.

- Stop logging large quantities of data about the `Store` during olm
  decryption.

- Remove spurious "Unknown outgoing secret request" warning which was logged
  for every outgoing secret request.

- Clean up the logging of to-device messages in `share_room_key`.
- Expose new `OlmMachine::get_room_event_encryption_info` method.
- Add support for secret storage.
- Add initial support for MSC3814 - dehydrated devices.
- Mark our `OwnUserIdentity` as verified if we successfully import the matching
  private keys.

- The `OlmMachine::export_cross_signing_keys()` method now returns a `Result`.
  This removes an `unwrap()` from the codebase.

- Add support for the `hkdf-hmac-sha256.v2` SAS message authentication code.
- Ensure that the correct short authentication strings are used when accepting a
  SAS verification with the `Sas::accept()` method.

- Add a new optional `message-ids` feature which adds a unique ID to the content
  of `m.room.encrypted` event contents which get sent out.

- Disable the automatic-key-forwarding feature by default.
- Add a new variant to the `VerificationRequestState` enum called
  `Transitioned`. This enum variant is used when a `VerificationRequest`
  transitions into a concrete `Verification` object. The concrete `Verification`
  object is given as associated data in the `Transitioned` enum variant.

- Replace the libolm backup encryption code with a native Rust version. This
  adds WASM support to the backups_v1 feature.

- Add new API `store::Store::room_keys_received_stream` to provide
  updates of room keys being received.

- Add new method `identities::device::Device::first_time_seen_ts`
  that allows to get a local timestamp of when the device was first seen by
  the sdk (in seconds since epoch).

- When rejecting a key-verification request over to-device messages, send the
  `m.key.verification.cancel` to the device that made the request, rather than
  broadcasting to all devices.

- Expose `VerificationRequest::time_remaining`.
- For verification-via-emojis, return the word "Aeroplane" rather than
  "Airplane", for consistency with the Matrix spec.

- Fix handling of SAS verification start events once we have shown a QR code.
- Fix a bug which could cause generated one-time-keys not to be persisted.
- Fix parsing error for `POST /_matrix/client/v3/keys/signatures/upload`
  responses generated by Synapse.

- Add new API `OlmMachine::query_keys_for_users` for generating out-of-band key
  queries.

- Rename "recovery key" to "backup decryption key" to avoid confusion with the
  secret-storage key which is also known as a recovery key.

  This affects the `matrix_sdk_crypto::store::RecoveryKey` struct itself (now
  renamed to `BackupDecryptionKey`, as well as
  `BackupMachine::save_recovery_key` (now `save_decryption_key`).

- Change the returned success value type of `BackupMachine::backup` from
  `OutgoingRequest` to `(OwnedTransactionId, KeysBackupRequest)`.

[https-github-com-matrix-org-matrix-rust-sdk-pull-5980]: https://github.com/matrix-org/matrix-rust-sdk/pull/5980

[https-github-com-matrix-org-matrix-spec-proposals-pull-3814]: https://github.com/matrix-org/matrix-spec-proposals/pull/3814
