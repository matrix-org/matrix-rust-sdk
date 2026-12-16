# Changelog

All notable changes to this project will be documented in this file.

<!-- changelog start -->

## [0.21.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.21.0) - 2026-12-17

### Added

- Add the `EventCacheStore::find_events_with_state_key_before_timestamp()`
  method, which returns the events of a room that are older than a given
  timestamp and have a given `state_key`, or no `state_key` at all, which can be
  used to select only non-state events. `EventCacheStore` implementations should
  reimplement this new method.
  ([#7562](https://github.com/matrix-org/matrix-rust-sdk/pull/7562))

### Changed

- `QueuedRequestKind::Event` and `DependentQueuedRequestKind::EditEvent` now
  have an optional `extra_content` member. Requests stored without it are still
  read. ([#7180](https://github.com/matrix-org/matrix-rust-sdk/pull/7180))
- [**breaking**] `LatestEventValue::RemoteInvite::timestamp` has been removed:
  invites are made of stripped state events, which carry no `origin_server_ts`.
  ([#7381](https://github.com/matrix-org/matrix-rust-sdk/pull/7381))
- [**breaking**] `RoomMembersUpdate::Partial` is now a struct variant with
  `user_ids` and a new `power_levels_changed` flag. It's now sent for any
  `m.room.member` event from both classic and sliding sync, for power levels
  changes, and when a member's global profile changes.
  ([#7611](https://github.com/matrix-org/matrix-rust-sdk/pull/7611))

## [0.20.1](https://github.com/matrix-org/matrix-rust-sdk/tree/0.20.1) - 2026-12-17

No significant changes.

## [0.20.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.20.0) - 2026-11-25

### Removed

- Remove `DependentQueuedRequestKind::RedactEvent`, which nothing has written
  since `RedactEventWithReason` was introduced.
  ([#6959](https://github.com/matrix-org/matrix-rust-sdk/pull/6959))
- [**breaking**] Remove `RoomInfo::fully_read_event_id`,
  `Room::fully_read_event_id` and `RoomInfoNotableUpdateReasons::FULLY_READ`:
  the `m.fully_read` marker can point to an event that isn't rendered in a
  timeline. Use `matrix_sdk_ui::timeline::Timeline::fully_read_event_id` or
  `Timeline::subscribe_fully_read_event_id` instead.
  ([#7360](https://github.com/matrix-org/matrix-rust-sdk/pull/7360))

### Added

- Add `CancellableIntoFutureExt` extension trait for wrapping an `IntoFuture` in
  a `Cancellable` future that can be canceled cooperatively.
  ([#6677](https://github.com/matrix-org/matrix-rust-sdk/pull/6677))
- Add support for sticky events
  ([MSC4354](https://github.com/matrix-org/matrix-spec-proposals/pull/4354))
  behind the `unstable-msc4354` feature. The sticky events of a room are folded
  into an in-memory map, available through `Room::sticky_events()` with
  `StickyEvents::live()` and `StickyEvents::subscribe()`.
  ([#7014](https://github.com/matrix-org/matrix-rust-sdk/pull/7014))
- `ThreadInfo` gains 2 new fields: `number_of_replies` and `latest_event`. They
  are helpful to rebuild a thread summary.
  ([#7034](https://github.com/matrix-org/matrix-rust-sdk/pull/7034))
- Added `EventCacheStore::find_events_before_timestamp` to query events older
  than a given timestamp. Results are deduplicated events in order from oldest
  to newest. ([#7040](https://github.com/matrix-org/matrix-rust-sdk/pull/7040))
- Add `QueueWedgeError::ExpiredAccessToken` for a send queue request that
  couldn't go out because the homeserver rejected the session's access token.
  ([#7140](https://github.com/matrix-org/matrix-rust-sdk/pull/7140))
- Add `MediaStore::media_sizes`, which returns the size of the stored
  representations of a set of media.
  ([#7311](https://github.com/matrix-org/matrix-rust-sdk/pull/7311))
- Add `BaseClient::receive_fetched_global_profiles` (behind the
  `unstable-msc4536` feature) and `StateStore::get_missing_global_profiles` to
  save global profiles fetched outside of a sync response, and track the
  unavailable ones.
  ([#7320](https://github.com/matrix-org/matrix-rust-sdk/pull/7320))
- Added the `StateStoreDataKey::RetentionConfiguration` and
  `StateStoreDataValue::RetentionConfiguration` variants, and the
  `RetentionConfigurationResponse` type, to persist the homeserver's message
  retention configuration
  ([MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)) in
  the state store.
  ([#7475](https://github.com/matrix-org/matrix-rust-sdk/pull/7475))

### Changed

- `Room::members` is faster for large rooms: each member's display name is
  normalized once instead of twice, and the member events and profiles are read
  from the state store concurrently instead of one after the other.
  `Room::members` and `Room::get_member` also no longer read presence events,
  which `RoomMember` never exposed. The returned members are unchanged.
  ([#7004](https://github.com/matrix-org/matrix-rust-sdk/pull/7004))
- `EventCacheStore::load_thread_info` takes a new parameter:
  `create_default_if_missing`. The method also returns an `Option<ThreadInfo>`
  instead of a non-optional.
  ([#7034](https://github.com/matrix-org/matrix-rust-sdk/pull/7034))
- Under the `unstable-msc4354` feature, `QueuedRequestKind::Event` now has an
  optional `sticky_duration` member.
  ([#7108](https://github.com/matrix-org/matrix-rust-sdk/pull/7108))
- [**breaking**] `Client::subscribe_to_ignore_user_list_changes()` subscribes to
  a `Vec<OwnedUserId>` rather than a `Vec<String>`. The strings were already
  Matrix user IDs but this change makes it obvious.
  ([#7159](https://github.com/matrix-org/matrix-rust-sdk/pull/7159))
- Make `livekit_alias` optional on RTC member events.
  ([#7335](https://github.com/matrix-org/matrix-rust-sdk/pull/7335))
- `BaseClient::activate()` now always notifies subscribers of
  `BaseClient::subscribe_to_ignore_user_list_changes()` with the ignored user
  list loaded from the store, even if it's empty.
  ([#7397](https://github.com/matrix-org/matrix-rust-sdk/pull/7397))
- `StickyEventsUpdate::removed` is now a `Vec<StickyEventRemoval>` and its
  elements additionally carry the `tombstone` event that replaced the live one,
  when the reason is `RemovalReason::Replaced`. Furthermore, the new
  `StickyEvents::unexpired` returns both live events and unexpired tombstones.
  Finally, the new `sticky::is_tracked` makes the tracking condition for sticky
  events reusable.
  ([#7508](https://github.com/matrix-org/matrix-rust-sdk/pull/7508))

### Fixed

- Add integration test to ensure all implementations of `EventCacheStore` filter
  incomplete `Event`s rather than failing immediately when handling
  `Update::PushItems` and `Update::ReplaceItem`. Additionally, update
  `MemoryStore` so that it is compliant with this behavior.
  ([#7055](https://github.com/matrix-org/matrix-rust-sdk/pull/7055))
- Restore the ignored user list from the local state store when activating the
  client, ensuring the application can access previously ignored users
  immediately after restarting, without waiting for another event update from
  the server. ([#7352](https://github.com/matrix-org/matrix-rust-sdk/pull/7352))

## [0.19.1](https://github.com/matrix-org/matrix-rust-sdk/tree/0.19.1) - 2026-09-18

No significant changes.

## [0.19.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.19.0) - 2026-09-16

### Added

- Add support for storing global user profiles received through the sliding sync
  profiles extension
  ([MSC4262](https://github.com/matrix-org/matrix-spec-proposals/pull/4262)).
  Profile updates are carried on the new `StateChanges::global_profiles` field
  so they are persisted in the same transaction as the rest of a sync, and can
  be read back with `StateStore::get_global_profile`.
  ([#6685](https://github.com/matrix-org/matrix-rust-sdk/pull/6685))
- Surface the
  [MSC4426](https://github.com/matrix-org/matrix-spec-proposals/pull/4426) user
  status and call indicator on `RoomMember`, sourced from the user's global
  profile. Read them with `RoomMember::status()` and `RoomMember::call()`.
  ([#6704](https://github.com/matrix-org/matrix-rust-sdk/pull/6704))
- Introduces `Client::set_x509_signer` and `Client::set_x509_verifier`, which
  are passed to the client's `OlmMachine` to enable experimental support for
  X.509-based cross-signing identity verification.

  Gated behind the `experimental-x509-identity-verification` feature.
  ([#6727](https://github.com/matrix-org/matrix-rust-sdk/pull/6727))
- `DependentQueuedRequestKind::FinishUpload` gained an optional
  `extra_content` field, carrying additional top-level fields to merge into the
  final media event content before sending. Old serialized values deserialize
  unchanged. ([#6812](https://github.com/matrix-org/matrix-rust-sdk/pull/6812))
- We welcome the new `ThreadInfo` type! It is similar to `RoomInfo`, but
  tailored to threads!

  This type is managed by the Event Cache (`matrix_sdk::event_cache`).
  Consequently, the `EventCacheStore` trait gains 2 new methods:

  1. `load_thread_info` to load a `ThreadInfo`,
  2. `update_thread_info` to update a `ThreadInfo`.
     ([#6893](https://github.com/matrix-org/matrix-rust-sdk/pull/6893))
- RoomInfo gained `m.room.retention` state event and provided room retention
  values on `RoomInfo::retention()`. If it's absent, that means no policy.
  ([#6905](https://github.com/matrix-org/matrix-rust-sdk/pull/6905))
- Add `Room::human_member_ids`, which returns the user IDs of the room members
  with the given memberships, without the service members declared by the
  `io.element.functional_members` state event.
  ([#6925](https://github.com/matrix-org/matrix-rust-sdk/pull/6925))
- Add `DependentQueuedRequestKind::RedactEventWithReason`, which carries the
  reason for send queue led redaction. The old variant is kept unchanged so
  existing request can drain and will be simply deleted later.
  ([#6931](https://github.com/matrix-org/matrix-rust-sdk/pull/6931))
- Add `BaseClient::own_profile_updated`, to manually merge a change to the
  user's own global profile into the store and notify subscribers.
  ([#6984](https://github.com/matrix-org/matrix-rust-sdk/pull/6984))

### Changed

- [**breaking**] `Room::heroes()` is now `async` and returns
  `Vec<RoomHeroWithProfile>` instead of `Vec<RoomHero>`. The new
  `RoomHeroWithProfile` augments `RoomHero` with the user's
  [MSC4426](https://github.com/matrix-org/matrix-spec-proposals/pull/4426)
  status and call fields, read fresh from the store on access and never
  persisted. These fields are only populated when syncing via sliding sync with
  the profiles extension enabled. `RoomHero` is unchanged and remains the type
  persisted in the room summary.
  ([#6733](https://github.com/matrix-org/matrix-rust-sdk/pull/6733))
- The `EventCacheStore::remove_room` method has been removed: it is replaced by
  `EventCacheStore::clear_all_events` which gains a new argument:
  `Option<&RoomId>`.

  Before:

  ```rust
  event_cache_store.remove_room(room_id).await?;
  ```

  After:

  ```rust
  event_cache_store.clear_all_events(Some(room_id)).await?;
  ```

  Note that `clear_all_events(None)` will remove events for all the rooms. By
  room, one must understand all events for a particular room, which includes all
  possible caches, like `RoomEventCache`, `ThreadEventCache` and
  `PinnedEventsCache`.
  ([#6749](https://github.com/matrix-org/matrix-rust-sdk/pull/6749))
- The following methods `StateStore::get_user_room_receipt_event`,
  `StateStore::get_event_room_receipt_events`, `Room::load_user_receipt` and
  `Room::load_event_receipts` take a `ReceiptThread` by reference. No known
  implementation needs an owned value.

  `RoomReadReceipts` has also been renamed to `ReadReceipts`, reusing it for
  threads as an objective.
  ([#6879](https://github.com/matrix-org/matrix-rust-sdk/pull/6879))
- The `EventCacheStore::remember_thread` method has been removed.
  ([#6893](https://github.com/matrix-org/matrix-rust-sdk/pull/6893))
- The `MediaStore::get_media_content_for_uri` method has been removed. This is
  no longer useful and was error-prone as the URI is not unique in the database:
  the tuple (uri, format) is unique though; without the format, it was not
  possible to know which content from which media to return.
  ([#6896](https://github.com/matrix-org/matrix-rust-sdk/pull/6896))

### Fixed

- Ensure any `SaveLockedStateStore` functions which may interfere with its
  implementation of `StateStore::save_changes` are synchronized using the
  underlying lock.
  ([#6547](https://github.com/matrix-org/matrix-rust-sdk/pull/6547))
- The `unicode-perl` feature flag is always enabled on the `regex` crate,
  ensuring the `RoomDisplayName` works as expected.
  ([#6718](https://github.com/matrix-org/matrix-rust-sdk/pull/6718))
- The `Client::forget_room` contained two bugs:

  1. It was removing events for the `RoomEventCache` associated to the given
     `room_id` only, missing the `ThreadEventCache`s and the
     `PinnedEventsCache`.
  2. It was removing in-store data only, missing the in-memory data!

  The patch adds an `EventCache::forget_room` methods, called by
  `Client::forget_room`, to properly clears all events.
  ([#6749](https://github.com/matrix-org/matrix-rust-sdk/pull/6749))
- The `OrderTracker` inside the Event Cache no longer gets out of sync, removing
  a panic. It was getting out of sync when the `RoomEventCache` or the
  `ThreadEventCache` was reloaded because the Event Cache cross-process lock was
  dirty. The caches were reloaded but not the `OrderTracker` which needs the
  `LinkedChunk` metadata to be re-initialised.
  ([#6757](https://github.com/matrix-org/matrix-rust-sdk/pull/6757))
- `DynEventCacheStore::test_linked_chunk_remove_item` has been updated so that
  it ensures that removing an item from a chunk shifts the indices of subsequent
  items in that chunk.
  ([#6782](https://github.com/matrix-org/matrix-rust-sdk/pull/6782))
- `EventCacheStoreIntegrationTests` were updated to ensure that implementations
  of `EventCacheStore` adhere to the following three properties.

  1. An `Event` should not exist within a `LinkedChunk` more than once - i.e.,
     it should occupy only a single `Position`.
  2. Each `Position` within a `LinkedChunk` should only be occupied by a single
     `Event`.
  3. When changes are made to the content of an `Event` in one `LinkedChunk`,
     these changes should be reflected in all `LinkedChunk`s which contain an
     instance of that `Event`.
     ([#6872](https://github.com/matrix-org/matrix-rust-sdk/pull/6872))
- Make sure `Room::subscribe_info` subscribers are notified when a room hero's
  global profile changes.
  ([#6880](https://github.com/matrix-org/matrix-rust-sdk/pull/6880))
- Only count members who joined, were invited or knocked when the ambiguity of a
  display name is computed from a `/members` response. Members who left or were
  banned kept their display name in the ambiguity map, so
  `RoomMember::name_ambiguous()` reported `true` for a name that only one active
  member used. The sync path already ignored those members, so the two paths now
  agree. ([#6903](https://github.com/matrix-org/matrix-rust-sdk/pull/6903))
- Empty room account data entries in a sliding sync response no longer produce a
  `JoinedRoomUpdate`/`LeftRoomUpdate` for their room, so a response with a
  single room update no longer triggers an event cache write for every room in
  the list. ([#7024](https://github.com/matrix-org/matrix-rust-sdk/pull/7024))

## [0.18.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.18.0) - 2026-06-02

### Added

- Add `Room::compute_joined_service_members` to compute the number of joined
  service members in a room. This is needed for calculating display names of
  `SpaceRoom`s with service members.
  ([#6561](https://github.com/matrix-org/matrix-rust-sdk/pull/6561))
- Add `RoomInfo::fully_read_event_id` and `Room::fully_read_event_id` to expose
  the user's `m.fully_read` event ID.
  ([#6569](https://github.com/matrix-org/matrix-rust-sdk/pull/6569))

### Changed

- `Client::sync_once` acquires the state store lock when processing a sync and
  response and holds it until processing has completed. This mimics the behavior
  of `SlidingSync::sync_once`.
  ([#6555](https://github.com/matrix-org/matrix-rust-sdk/pull/6555))
- [**breaking**] `RoomInfoNotableUpdateReasons` is now a `u16` to include a
  `FULLY_READ` flag to notify on changes of the `m.fully_read` marker.
  ([#6569](https://github.com/matrix-org/matrix-rust-sdk/pull/6569))

## [0.17.0] - 2026-05-08

### Bug fixes

- Filter out service members from `Room::heroes`. This _should_ be done by the
  homeservers, but some don't.
  ([#6535](https://github.com/matrix-org/matrix-rust-sdk/pull/6535))
- Room keys are now rotated whenever the client fully reloads the member list by
  making a request to `/members`, which prevents clients using keys that may
  have been shared under
  [MSC4268](https://github.com/matrix-org/matrix-spec-proposals/pull/4268) even
  if a gappy sync occurs.
  ([#6339](https://github.com/matrix-org/matrix-rust-sdk/pull/6339))

- Fix invited/knocked rooms disappearing from the room list after
  join → leave/kick → re-invite when using Sliding Sync. The SDK now always
  emits a room update so the room is surfaced correctly again.
  ([#6126](https://github.com/matrix-org/matrix-rust-sdk/pull/6126))

- [**breaking**] `BaseClient::room_info_notable_update_sender` has
  moved into `BaseStateStore`. `BaseStateStore::derive_from_other`
  and `BaseStateStore::get_or_create_room` no longer takes a
  `room_info_notable_update_sender` argument.
  ([#6130](https://github.com/matrix-org/matrix-rust-sdk/pull/6130))
- [**breaking**] New `LatestEventValue::LocalHasBeenSent` variant to represent
  a local event that has been sent successfully.
  ([#5968](https://github.com/matrix-org/matrix-rust-sdk/pull/5968))

### Features

- [**breaking**] Add `RoomSummary::active_service_members` field to act as a
  cached value that will be computed when we sync members. Rename `Room::is_dm`
  to `Room::compute_is_dm` since it will now also store the computed active
  service members count in the new cached field. `Room::active_service_members`
  is now `Room::update_active_service_members` for the same reason.
  ([#6537](https://github.com/matrix-org/matrix-rust-sdk/pull/6537))
- [**breaking**] Enforce atomic and synchronized updates to `RoomInfo`. Requires
  `StateStore::save_changes` to acquire state store lock and replaces
  `Room::set_room_info` with an atomic version, `Room::update_room_info`, which
  is also synchronized by the state store lock.
  ([#6478](https://github.com/matrix-org/matrix-rust-sdk/pull/6478))
- Add `RoomMember::is_service_member` that automatically checks the room info
  and retrieves this info.
  ([#6536](https://github.com/matrix-org/matrix-rust-sdk/pull/6536))
- [**breaking**] Add `DmRoomDefinition` enum, allowing clients to specify what a
  DM room should look like. A `Room::is_dm` method was added to check if a room
  is a DM room too, using this definition.
  ([#6490](https://github.com/matrix-org/matrix-rust-sdk/pull/6490))
- Add `Room::active_room_members`, returning a list of all the service room
  members that are active in the room.
  ([#6843](https://github.com/matrix-org/matrix-rust-sdk/pull/6483))
- Add support in the `MemoryStore`'s implementation of `EventCacheStore` for
  having duplicate events in a room, where each duplicate is in a different
  `LinkedChunk`. This is useful, e.g., when an event is in a room and a
  thread in that room.
  (#[6200](https://github.com/matrix-org/matrix-rust-sdk/pull/6200))
- Add `StateStore::upsert_thread_subscriptions()` method for bulk upserts.
  ([#5848](https://github.com/matrix-org/matrix-rust-sdk/pull/5848))
- The `LatestEventValue::LocalHasBeenSent` variant gains a new `event_id:
  OwnedEventId` field.
  ([#5977](https://github.com/matrix-org/matrix-rust-sdk/pull/5977))
- [**breaking**] `RelationalLinkedChunk::apply_updates` returns an error rather
  than panicking. This is necessary in order to ensure certain behaviors are
  disallowed. ([#6061](https://github.com/matrix-org/matrix-rust-sdk/pull/6061))
- Add `RoomInfo::active_room_call_consensus_intent()` method to get the call
  intent for the current call, based on what members are advertising.
  ([#6274](https://github.com/matrix-org/matrix-rust-sdk/pull/6274))
- Add `Room::is_call` to check for Call rooms (MSC3417)
  ([#6315](https://github.com/matrix-org/matrix-rust-sdk/pull/6315))

### Refactor

- [**breaking**] `TtlStoreValue` was moved and renamed to
  `matrix_sdk_common::ttl::TtlValue`.
  ([#6463](https://github.com/matrix-org/matrix-rust-sdk/pull/6463),
  [#6484](https://github.com/matrix-org/matrix-rust-sdk/pull/6484))
- [**breaking**] `Gap::prev_token` has been renamed to `Gap::token` since it's
  now used for both the previous batch token and the next batch token.
  ([#6236](https://github.com/matrix-org/matrix-rust-sdk/pull/6236))
- [**breaking**] Invite acceptance details are no longer stored in `RoomInfo`,
  and the accessors `RoomInfo.invite_acceptance_details()` and
  `Room::invite_acceptance_details` have been removed. Instead, equivalent
  details are stored in the Crypto store, and, provided the `e2e-encryption`
  feature is enabled, are accessible via
  `BaseClient::get_pending_key_bundle_details_for_room`.
  ([#6199](https://github.com/matrix-org/matrix-rust-sdk/pull/6199))
- [**breaking**] `once_cell` is no longer reexported from this crate. The types
  that were stabilized in the Rust standard library can be used instead in most
  cases. ([#6194](https://github.com/matrix-org/matrix-rust-sdk/pull/6194))
- [**breaking**] All the `*StoreLock` structs use a `CrossProcessLockConfig` now <!-- rumdl-disable-line MD013 -->
  instead of the previous `holder` value and so does `StoreConfig` and
  `BaseClient::clone_with_in_memory_state_store. Passing a `CrossProcessLockConfig::MultiProcess`
  will keep the same behaviour we had where the client uses the cross process
  lock and using `CrossProcessLockConfig::SingleProcess` will disable the cross process lock.
  ([#6061](https://github.com/matrix-org/matrix-rust-sdk/pull/6061))
- [**breaking**] The `StateStore::upsert_thread_subscription` method has been
  removed in favor of a bulk method `StateStore::upsert_thread_subscriptions`.
- [**breaking**] The `message-ids` feature has been removed. It was already a
  no-op and has now been eliminated entirely.
  ([#5963](https://github.com/matrix-org/matrix-rust-sdk/pull/5963))

## [0.16.1] - 2026-05-08

No notable changes in this release.

## [0.16.0] - 2025-12-04

### Security fixes

- Skip the serialization of custom join rules in the `RoomInfo` which prevented
  the processing of sync responses containing events with custom join rules.
  ([#5924](https://github.com/matrix-org/matrix-rust-sdk/pull/5924), Low,
  [CVE-2025-66622](https://www.cve.org/CVERecord?id=CVE-2025-66622),
  [GHSA-jj6p-3m75-g2p3](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-jj6p-3m75-g2p3)).

### Refactor

- [**breaking**] `ServerInfo` has been renamed to `SupportedVersionsResponse`,
  and its `well_known` field has been removed. It is also wrapped in a
  `TtlStoreValue` that handles the expiration of the data, rather than calling
  `maybe_decode()`. Its constructor has been removed since all its fields are
  now public.
  ([#5910](https://github.com/matrix-org/matrix-rust-sdk/pull/5910))
  - `StateStoreData(Key/Value)::ServerInfo` has been split into the
    `SupportedVersions` and `WellKnown` variants.
- [**breaking**] Upgrade Ruma to version 0.14.0.
  ([#5882](https://github.com/matrix-org/matrix-rust-sdk/pull/5882))
- `Client::sync_lock` has been renamed `Client::state_store_lock`.
  ([#5707](https://github.com/matrix-org/matrix-rust-sdk/pull/5707))

### Features

- [**breaking**] The `EventCacheStore::get_room_events()` method has received
  two new arguments. This allows users to load only events of a certain event
  type and events that were encrypted using a certain room key identified by its
  session ID.
  ([#5817](https://github.com/matrix-org/matrix-rust-sdk/pull/5817))
- `ComposerDraft` can now store attachments alongside text messages.
  ([#5794](https://github.com/matrix-org/matrix-rust-sdk/pull/5794))

## [0.14.1] - 2025-09-10

### Security fixes

- Fix a panic in the `RoomMember::normalized_power_level` method.
  ([#5635](https://github.com/matrix-org/matrix-rust-sdk/pull/5635)) ( Low,
  [CVE-2025-59047](https://www.cve.org/CVERecord?id=CVE-2025-59047),
  [GHSA-qhj8-q5r6-8q6j](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-qhj8-q5r6-8q6j)).

## [0.14.0] - 2025-09-04

### Features

- Add `SyncResponse::RoomUpdates::is_empty` to check if there were any room
  updates. ([#5593](https://github.com/matrix-org/matrix-rust-sdk/pull/5593))
- Add `EncryptionState::StateEncrypted` to represent rooms supporting encrypted
  state events. Feature-gated behind `experimental-encrypted-state-events`.
  ([#5523](https://github.com/matrix-org/matrix-rust-sdk/pull/5523))
- [**breaking**] The `state` field of `JoinedRoomUpdate` and `LeftRoomUpdate`
  now uses the `State` enum, depending on whether the state changes were
  received in the `state` field or the `state_after` field.
  ([#5488](https://github.com/matrix-org/matrix-rust-sdk/pull/5488))
- [**breaking**] `RoomCreateWithCreatorEventContent` has a new field
  `additional_creators` that allows to specify additional room creators beside
  the user sending the `m.room.create` event, introduced with room version 12.
  ([#5436](https://github.com/matrix-org/matrix-rust-sdk/pull/5436))
- [**breaking**] The `RoomInfo` method now remembers the inviter at the time
  when the `BaseClient::room_joined()` method was called. The caller is
  responsible to remember the inviter before a server request to join the room
  is made. The `RoomInfo::invite_accepted_at` method was removed, the
  `RoomInfo::invite_details` method returns both the timestamp and the
  inviter.
  ([#5390](https://github.com/matrix-org/matrix-rust-sdk/pull/5390))

### Refactor

- [**breaking**] The `Stripped` variants of `RawAnySyncOrStrippedTimelineEvent`,
  `RawAnySyncOrStrippedState` and `AnySyncOrStrippedState` use `StrippedState`
  instead of `AnyStrippedStateEvent`.
  ([#5473](https://github.com/matrix-org/matrix-rust-sdk/pull/5473))
- [**breaking**] The `stripped_state` field of `StateChanges` uses
  `StrippedState` instead of `AnyStrippedStateEvent`.
  ([#5473](https://github.com/matrix-org/matrix-rust-sdk/pull/5473))
- [**breaking**] `RelationalLinkedChunk::items` now takes a `RoomId` instead of
  an `&OwnedLinkedChunkId` parameter.
  ([#5445](https://github.com/matrix-org/matrix-rust-sdk/pull/5445))
- [**breaking**] Add an `IsPrefix = False` bound to the
  `get_state_event_static()`, `get_state_event_static_for_key()` and
  `get_state_events_static()`, `get_account_data_event_static()` and
  `get_room_account_data_event_static` methods of `StateStoreExt`. These methods
  only worked for events where the full event type is statically-known, and this
  is now enforced at compile-time. The matching non-`static` methods of
  `StateStore` can be used instead for event types with a variable suffix.
  ([#5444](https://github.com/matrix-org/matrix-rust-sdk/pull/5444))
- [**breaking**]
  `SyncOrStrippedState<RoomPowerLevelsEventContent>::power_levels()` takes
  `AuthorizationRules` and a list of creators, because creators can have
  infinite power levels, as introduced in room version 12.
  ([#5436](https://github.com/matrix-org/matrix-rust-sdk/pull/5436))
- [**breaking**] `RoomMember::power_level()` and
  `RoomMember::normalized_power_level()` now use `UserPowerLevel` to represent
  power levels instead of `i64` to differentiate the infinite power level of
  creators, as introduced in room version 12.
  ([#5436](https://github.com/matrix-org/matrix-rust-sdk/pull/5436))
- [**breaking**] The `creator()` methods of `Room` and `RoomInfo` have been
  renamed to `creators()` and can now return a list of user IDs, to reflect that
  a room can have several creators, as introduced in room version 12.
  ([#5436](https://github.com/matrix-org/matrix-rust-sdk/pull/5436))
- [**breaking**] `RoomInfo::room_version_or_default()` was replaced with
  `room_version_rules_or_default()`. The room version should only be used for
  display purposes. The rules contain flags for all the differences in behavior
  between all known room versions.
  ([#5337](https://github.com/matrix-org/matrix-rust-sdk/pull/5337))
- [**breaking**] `MinimalStateEvent::redact()` takes `RedactionRules` instead of
  a `RoomVersionId`.
  ([#5337](https://github.com/matrix-org/matrix-rust-sdk/pull/5337))
- [**breaking**] The `event_id` field of `PredecessorRoom` was removed, due to
  its removal in the Matrix specification with MSC4291.
  ([#5419](https://github.com/matrix-org/matrix-rust-sdk/pull/5419))

## [0.13.0] - 2025-07-10

### Features

- The `RoomInfo` now remembers when an invite was explicitly accepted when the
  `BaseClient::room_joined()` method was called. A new getter for this
  timestamp exists, the `RoomInfo::invite_accepted_at()` method returns this
  timestamp.
  ([#5333](https://github.com/matrix-org/matrix-rust-sdk/pull/5333))
- [**breaking**] The `BaseClient::new()` method now takes an additional
  `ThreadingSupport` parameter controlling whether the client is supposed to do
  extra processing for threads. Right now, it controls whether to exclude
  in-thread events from the room unread counts, but it may be expanded in the
  future to support more threading-related features.
  ([#5325](https://github.com/matrix-org/matrix-rust-sdk/pull/5325))

### Refactor

- The cached `ServerCapabilities` has been renamed to `ServerInfo` and
  additionally contains the well-known response alongside the existing server
  versions. Despite the old name, it does not contain the server capabilities.
  ([#5167](https://github.com/matrix-org/matrix-rust-sdk/pull/5167))
- `Room::join_rule` and `Room::is_public` now return an `Option` to reflect that
  the join rule state event might be missing, in which case they will return
  `None`. ([#5278](https://github.com/matrix-org/matrix-rust-sdk/pull/5278))

## [0.12.0] - 2025-06-10

No notable changes in this release.

## [0.11.0] - 2025-04-11

### Features

- [**breaking**] The `Client::subscribe_to_ignore_user_list_changes()`
  method will now only trigger whenever the ignored user list has
  changed from what was previously known, instead of triggering
  every time an ignore-user-list event has been received from sync.
  ([#4779](https://github.com/matrix-org/matrix-rust-sdk/pull/4779))
- [**breaking**] The `MediaRetentionPolicy` can now trigger regular cleanups
  with its new `cleanup_frequency` setting.
  ([#4603](https://github.com/matrix-org/matrix-rust-sdk/pull/4603))
  - `Clone` is a supertrait of `EventCacheStoreMedia`.
  - `EventCacheStoreMedia` has a new method `last_media_cleanup_time_inner`
  - There are new `'static` bounds in `MediaService` for the media cache stores
- `event_cache::store::MemoryStore` implements `Clone`.
- `BaseClient` now has a `handle_verification_events` field which is `true` by
  default and can be negated so the `NotificationClient` won't handle received
  verification events too, causing errors in the `VerificationMachine`.
- [**breaking**] `Room::is_encryption_state_synced` has been removed
  ([#4777](https://github.com/matrix-org/matrix-rust-sdk/pull/4777))
- [**breaking**] `Room::is_encrypted` is replaced by `Room::encryption_state`
  which returns a value of the new `EncryptionState` enum
  ([#4777](https://github.com/matrix-org/matrix-rust-sdk/pull/4777))

### Refactor

- [**breaking**] `BaseClient::store` is renamed `state_store`
  ([#4851](https://github.com/matrix-org/matrix-rust-sdk/pull/4851))
- [**breaking**] `BaseClient::with_store_config` is renamed `new`
  ([#4847](https://github.com/matrix-org/matrix-rust-sdk/pull/4847))
- [**breaking**] `BaseClient::set_session_metadata` is renamed
  `activate`, and `BaseClient::logged_in` is renamed `is_activated`
  ([#4850](https://github.com/matrix-org/matrix-rust-sdk/pull/4850))
- [**breaking] `DependentQueuedRequestKind::UploadFileWithThumbnail` was renamed
  to `DependentQueuedRequestKind::UploadFileOrThumbnail`. Under the
  `unstable-msc4274` feature,
  `DependentQueuedRequestKind::UploadFileOrThumbnail` and `SentMediaInfo` were
  generalized to allow chaining multiple dependent file / thumbnail uploads.
  ([#4897](https://github.com/matrix-org/matrix-rust-sdk/pull/4897))
- [**breaking**] `RoomInfo::prev_state` has been removed due to being useless.
  ([#5054](https://github.com/matrix-org/matrix-rust-sdk/pull/5054))

## [0.10.0] - 2025-02-04

### Features

- [**breaking**] `EventCacheStore` allows to control which media content is
  allowed in the media cache, and how long it should be kept, with a
  `MediaRetentionPolicy`:
  - `EventCacheStore::add_media_content()` has an extra argument,
    `ignore_policy`, which decides whether a media content should ignore the
    `MediaRetentionPolicy`. It should be stored alongside the media content.
  - `EventCacheStore` has four new methods: `media_retention_policy()`,
    `set_media_retention_policy()`, `set_ignore_media_retention_policy()` and
    `clean_up_media_cache()`.
  - `EventCacheStore` implementations should delegate media cache methods to the
    methods of the same name of `MediaService` to use the
    `MediaRetentionPolicy`. They need to implement the `EventCacheStoreMedia`
    trait that can be tested with the
    `event_cache_store_media_integration_tests!` macro.
    ([#4571](https://github.com/matrix-org/matrix-rust-sdk/pull/4571))

### Refactor

- [**breaking**] Replaced `Room::compute_display_name` with the reintroduced
  `Room::display_name()`. The new method computes a display name, or return a
  cached value from the previous successful computation. If you need a sync
  variant, consider using `Room::cached_display_name()`.
  ([#4470](https://github.com/matrix-org/matrix-rust-sdk/pull/4470))
- [**breaking**]: The reexported types `SyncTimelineEvent` and `TimelineEvent`
  have been fused into a single type `TimelineEvent`, and its field
  `push_actions` has been made `Option`al (it is set to `None` when we couldn't
  compute the push actions, because we lacked some information).
  ([#4568](https://github.com/matrix-org/matrix-rust-sdk/pull/4568))

## [0.9.0] - 2024-12-18

### Features

- Introduced support for
  [MSC4171](https://github.com/matrix-org/matrix-rust-sdk/pull/4335), enabling
  the designation of certain users as service members. These flagged users are
  excluded from the room display name calculation.
  ([#4335](https://github.com/matrix-org/matrix-rust-sdk/pull/4335))

### Bug fixes

- Fix an off-by-one error in the `ObservableMap` when the `remove()` method is
  called. Previously, items following the removed item were not shifted left by
  one position, leaving them at incorrect indices.
  ([#4346](https://github.com/matrix-org/matrix-rust-sdk/pull/4346))

## [0.8.0] - 2024-11-19

### Bug fixes

- Add more invalid characters for room aliases.
- Use the `DisplayName` struct to protect against homoglyph attacks.

### Features

- Add `BaseClient::room_key_recipient_strategy` field
- `AmbiguityCache` contains the room member's user ID.
- [**breaking**] `Media::get_thumbnail` and `MediaFormat::Thumbnail` allow to
  request an animated thumbnail They both take a `MediaThumbnailSettings`
  instead of `MediaThumbnailSize`.

- Consider knocked members to be part of the room for display name
  disambiguation.

- `Client::cross_process_store_locks_holder_name` is used everywhere:
- `StoreConfig::new()` now takes a
  `cross_process_store_locks_holder_name` argument.
- `StoreConfig` no longer implements `Default`.
- `BaseClient::new()` has been removed.
- `BaseClient::clone_with_in_memory_state_store()` now takes a
  `cross_process_store_locks_holder_name` argument.
- `BaseClient` no longer implements `Default`.
- `EventCacheStoreLock::new()` no longer takes a `key` argument.
- `BuilderStoreConfig` no longer has
  `cross_process_store_locks_holder_name` field for `Sqlite` and
  `IndexedDb`.

- Make `ObservableMap::stream` works on `wasm32-unknown-unknown`.
- Allow aborting media uploads.
- Replace the `Notification` type from Ruma in `SyncResponse` and `StateChanges`
  by a custom one.

- Introduce a `DisplayName` struct which normalizes and sanitizes
  display names.

### Refactor

- [**breaking**] Rename `DisplayName` to `RoomDisplayName`.
- Rename `AmbiguityMap` to `DisplayNameUsers`.
- Move `event_cache_store/` to `event_cache/store/` in `matrix-sdk-base`.
- Move `linked_chunk` from `matrix-sdk` to `matrix-sdk-common`.
- Move `Event` and `Gap` into `matrix_sdk_base::event_cache`.
- The ambiguity maps in `SyncResponse` are moved to `JoinedRoom` and `LeftRoom`.
- `Store::get_rooms` and `Store::get_rooms_filtered` are way faster because they
  don't acquire the lock for every room they read.

- `Store::get_rooms`, `Store::get_rooms_filtered` and `Store::get_room` are
  renamed `Store::rooms`, `Store::rooms_filtered` and `Store::room`.

- [**breaking**] `Client::get_rooms` and `Client::get_rooms_filtered` are
  renamed `Client::rooms` and `Client::rooms_filtered`.

- [**breaking**] `Client::get_stripped_rooms` has finally been removed.
- [**breaking**] The `StateStore` methods to access data in the media cache
  where moved to a separate `EventCacheStore` trait.

- [**breaking**] The `instant` module was removed, use the `ruma::time` module
  instead.

## 0.7.0

- Rename `RoomType` to `RoomState`
- Add `RoomInfo::state` accessor
- Remove `members` and `stripped_members` fields in `StateChanges`. Room member
  events are now with other state events in `state` and `stripped_state`.
- `StateStore::get_user_ids` takes a `RoomMemberships` to be able to filter the
  results by any membership state.
  - `StateStore::get_joined_user_ids` and `StateStore::get_invited_user_ids` are
    deprecated.
- `Room::members` takes a `RoomMemberships` to be able to filter the results by
  any membership state.
  - `Room::active_members` and `Room::joined_members` are deprecated.
- `RoomMember` has new methods:
  - `can_ban`
  - `can_invite`
  - `can_kick`
  - `can_redact`
  - `can_send_message`
  - `can_send_state`
  - `can_trigger_room_notification`
- Move `StateStore::get_member_event` to `StateStoreExt`
- `StateStore::get_stripped_room_infos` is deprecated. All room infos should now
  be returned by `get_room_infos`.
- `BaseClient::get_stripped_rooms` is deprecated. Use `get_rooms_filtered` with
  `RoomStateFilter::INVITED` instead.
- Add methods to `StateStore` to be able to retrieve data in batch
  - `get_state_events_for_keys`
  - `get_profiles`
  - `get_presence_events`
  - `get_users_with_display_names`
- Move `Session`, `SessionTokens` and associated methods to the `matrix-sdk`
  crate.
- Add `Room::subscribe_info`

## 0.5.1

### Bug fixes

- #664: Fix regression with push rules being applied to the own user_id only
  instead of all but the own user_id

## 0.5.0
