# Changelog

All notable changes to this project will be documented in this file.

<!-- changelog start -->

## [0.21.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.21.0) - 2026-12-17

### Removed

- The `with_msc4388_support()` methods of `LoginWithGeneratedQrCode` and
  `GrantLoginWithGeneratedQrCode`, which were behind the `unstable-msc4388`
  feature, have been removed, because the variant of the generated QR code is
  now chosen automatically.
  ([#7420](https://github.com/matrix-org/matrix-rust-sdk/pull/7420))
- [**breaking**] `Room::subscribe_to_members_changes()` has been removed in
  favour of `Room::room_member_updates_sender`, which now reports the same
  changes. ([#7611](https://github.com/matrix-org/matrix-rust-sdk/pull/7611))

### Added

- Add `OAuth::login_with_device_code()` to log in with the OAuth 2.0 Device
  Authorization Grant
  ([RFC 8628](https://datatracker.ietf.org/doc/html/rfc8628)), for clients that
  cannot open a browser such as bots, bridges or command-line applications. It
  returns a `DeviceCodeLogin` with the verification URI and user code to show to
  the user, and `DeviceCodeLogin::finish()` waits for the user's approval and
  loads the session like other OAuth 2.0 logins. It does not require the
  `e2e-encryption` feature. Consequently, `DeviceAuthorizationOAuthError` moved
  to `authentication::oauth::error` and is still re-exported from
  `authentication::oauth::qrcode`, and the new `DeviceCodeLoginError` describes
  the failures of this login method.
  ([#7278](https://github.com/matrix-org/matrix-rust-sdk/pull/7278))
- Add `OAuth::check_qr_login_support()` and
  `OAuth::check_qr_grant_login_support()` to check which modes of QR code login,
  scanning or generating a QR code, this client supports to log in or to grant a
  login to a new client, respectively. They return a new `QrCodeLoginSupport`
  enum, or an error if the support can't be fetched from the servers.
  ([#7420](https://github.com/matrix-org/matrix-rust-sdk/pull/7420))
- Added support for the stable `/rtc/transports` discovery endpoint. It is
  preferred over the unstable endpoint whenever the homeserver advertises
  support for `org.matrix.msc4143.stable`. `Client::fetch_rtc_transports` now
  returns `None` when the homeserver does not support transport discovery
  (**breaking change**).
  ([#7477](https://github.com/matrix-org/matrix-rust-sdk/pull/7477))
- Add `Client::fetch_presence`, which fetches a user's presence state, status
  message, and last activity from the homeserver.
  ([#7534](https://github.com/matrix-org/matrix-rust-sdk/pull/7534))
- Add `Media::get_cached_media_content()`, which returns a media file's content
  from the media store without fetching it from the network.
  ([#7546](https://github.com/matrix-org/matrix-rust-sdk/pull/7546))
- Added `Room::subscribe_to_members_changes` as a simple substitution for the
  lack of a reactive room members API. It yields whenever the room's members may
  have changed: a membership or power level change, or a change of a member's
  global profile.
  ([#7555](https://github.com/matrix-org/matrix-rust-sdk/pull/7555))
- Add `Client::find_expired_events()`, which returns the IDs of the non-state
  events in the event cache that have expired according to the effective message
  retention policy
  ([MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)) of
  their room, combining the room's `m.room.retention` state event with the
  homeserver's retention limits. State events are never considered expired, and
  nothing is returned if the homeserver doesn't support MSC1763.
  ([#7562](https://github.com/matrix-org/matrix-rust-sdk/pull/7562))
- Adds `Client::report_user`, which reports a user to the homeserver admins.
  ([#7579](https://github.com/matrix-org/matrix-rust-sdk/pull/7579))
- Support for progress updates during media downloads was added, involving the
  following few changes:

  The behaviour of `SendRequest::with_send_progress_observable` and
  `SendRequest::subscribe_to_send_progress` was altered. The request no longer
  contains an observer by default; `subscribe_to_send_progress` now takes
  `&mut self` so it can add one to the request if it was not provided by the
  caller. Other request types with these methods have been changed in the same
  way. (**breaking change**)

  New `SendRequest::with_recv_progress_observable` and
  `SendRequest::subscribe_to_recv_progress` methods allow callers to receive
  download progress updates in addition to upload progress updates.

  The methods of `trait MediaFetcher` now contain an optional `progress`
  parameter to enable callers to receive media download progress updates.
  (**breaking change**)

  `Media::get_media_file` and `Media::get_media_content` now return named types
  that allow callers to subscribe to progress updates. These types both
  implement `IntoFuture`, so this is only a **minor breaking change** (unless
  you were doing something funky with the return value your code should continue
  to work).

  The `SharedObservable` and `Subscriber` types from the `eyeball` crate, used
  in various places in the SDK, are now re-exported from the `matrix-sdk` crate.
  ([#7593](https://github.com/matrix-org/matrix-rust-sdk/pull/7593))
- Add `Client::get_mutual_rooms`, which gets the rooms the current user shares
  with another user from `GET /_matrix/client/v1/mutual_rooms`, one batch per
  call. The homeserver must advertise Matrix 1.19 or the
  `uk.half-shot.msc2666.query_mutual_rooms.stable` feature.
  ([#7594](https://github.com/matrix-org/matrix-rust-sdk/pull/7594))
- Add `BackPaginationOutcome::from_network`, telling whether a back-pagination
  hit the network, rather than only loading events from the store.
  ([#7620](https://github.com/matrix-org/matrix-rust-sdk/pull/7620))

### Changed

- Arrays in the extra content of an event are now merged item by item into the
  event's own arrays, like objects are merged field by field. The event's own
  fields still take precedence.
  ([#7180](https://github.com/matrix-org/matrix-rust-sdk/pull/7180))
- When generating a QR code to log in or to grant a login, the MSC4388 variant
  is now used automatically if the `unstable-msc4388` feature is enabled and the
  homeserver supports it, otherwise the MSC4108 variant is used. If the support
  for MSC4388 can't be checked, the MSC4108 variant is only used if the
  homeserver advertises support for it, otherwise the error is returned.
  ([#7420](https://github.com/matrix-org/matrix-rust-sdk/pull/7420))
- [**breaking**] `SlidingSyncMode::Selective` now has a single `range` instead
  of `ranges`, as stable MSC4186 allows one range per list.
  `SlidingSyncSelectiveModeBuilder::add_range` is renamed `range`, and
  `SlidingSyncSelectiveModeBuilder::add_ranges` and `sliding_sync::Ranges` are
  removed. ([#7522](https://github.com/matrix-org/matrix-rust-sdk/pull/7522))
- [**breaking**] `CrossSigningResetHandle::auth()` now returns a `bool`
  indicating whether the call completed the cross-signing reset.

  `IdentityResetHandle::reset()` uses it to keep the key backup and recovery
  intact when the reset was cancelled or completed by a concurrent call.
  ([#7551](https://github.com/matrix-org/matrix-rust-sdk/pull/7551))
- `Client::has_encrypted_rooms` uses the stable sliding sync endpoint when the
  sliding sync version is `Version::Stable`.
  ([#7571](https://github.com/matrix-org/matrix-rust-sdk/pull/7571))
- [**breaking**] Dehydrated device support (MSC3814) is now behind the
  `unstable-msc3814` feature flag. Enable it to keep using
  `Encryption::dehydrated_devices()` and the `encryption::dehydrated_devices`
  module. ([#7582](https://github.com/matrix-org/matrix-rust-sdk/pull/7582))
- The key that encrypts a dehydrated device is now called the "dehydration key"
  in the documentation instead of the pickle key.

  This is done to bring the wording in line with [MSC3814]. No public names
  have been changed.

  [MSC3814]: [https://github.com/matrix-org/matrix-spec-proposals/pull/3814][https-github-com-matrix-org-matrix-spec-proposals-pull-3814] ([#7616](https://github.com/matrix-org/matrix-rust-sdk/pull/7616))
- The dehydration key is now pushed to other devices when it is reset. For the
  the key to be pushed to or received by another device, it must be cross-signed
  and belong to the same user.

  This is an experimental feature gated behind the `unstable-msc3814` feature
  flag. ([#7617](https://github.com/matrix-org/matrix-rust-sdk/pull/7617))

- Added `Client::push_secret_to_verified_devices`, a helper method that can be
  used to claim Olm sessions prior to performing a secret push.

  This is an experimental method gated behind the `experimental-push-secrets`
  feature flag.
  ([#7617](https://github.com/matrix-org/matrix-rust-sdk/pull/7617))

### Fixed

- Editing an event while it is still in the send queue no longer drops the extra
  content it was queued with (see `SendEvent::with_extra_content`). The send
  queue now keeps the extra content apart from the event's content, and merges
  it when the event is sent.
  ([#7180](https://github.com/matrix-org/matrix-rust-sdk/pull/7180))
- Invites no longer get a synthesised `now()` timestamp, which bunched every
  invite at login time in the room list.
  ([#7381](https://github.com/matrix-org/matrix-rust-sdk/pull/7381))
- `OAuth::msc_4388_rendezvous_server_supported()` now returns `Ok(false)` rather
  than an error when the homeserver responds with an `M_UNRECOGNIZED` error
  code, which servers can send with a status code other than 404 for an endpoint
  that they don't implement.
  ([#7420](https://github.com/matrix-org/matrix-rust-sdk/pull/7420))
- Fix an error when accessing the event cache of a previously forgotten room by
  removing its underlying cache state along with its caches.
  ([#7511](https://github.com/matrix-org/matrix-rust-sdk/pull/7511))
- The HTTP client now sends HTTP/2 keep-alive pings, so a connection that became
  dead after a network change is detected and dropped within ~15 seconds,
  instead of blocking all requests until the OS times out the socket, which
  could take several minutes
  ([#7542](https://github.com/matrix-org/matrix-rust-sdk/issues/7542)).
  ([#7548](https://github.com/matrix-org/matrix-rust-sdk/pull/7548))
- `Recovery::reset_identity()` now resets cross-signing before deleting the key
  backup and recovery, so cancelling or failing the authentication required for
  the cross-signing reset no longer leaves the user without a backup.
  ([#7551](https://github.com/matrix-org/matrix-rust-sdk/pull/7551))
- `handle_unknown_token_error` now checks whether the rejected token matches the
  current one before attempting a refresh.
  ([#7576](https://github.com/matrix-org/matrix-rust-sdk/pull/7576))
- Back-paginations now skip empty chunks reloaded from the store, instead of
  returning no events.

  Only network paginations count towards the search backfill's per-room batch
  cap which used to get stuck on rooms with more stored chunks than its cap,
  never reaching the network.
  ([#7620](https://github.com/matrix-org/matrix-rust-sdk/pull/7620))

## [0.20.1](https://github.com/matrix-org/matrix-rust-sdk/tree/0.20.1) - 2026-12-17

### Security

- MATRIXSEC-2026-1896 (Critical,
  [GHSA-5wm5-prvm-whmh](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-5wm5-prvm-whmh))
- MATRIXSEC-2026-1901 (Moderate,
  [GHSA-pmx6-3xfv-mh87](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-pmx6-3xfv-mh87))

## [0.20.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.20.0) - 2026-11-25

### Added

- Add `RoomSendQueue::edit_with_attachment()`, which replaces the attachment of
  a message the current user sent, or adds one to a message which had none. The
  new attachment is uploaded through the send queue like `send_attachment()`
  does, then an `m.replace` edit carrying it is sent.
  ([#6921](https://github.com/matrix-org/matrix-rust-sdk/pull/6921))
- Added a public API for delayed events
  ([MSC4140](https://github.com/matrix-org/matrix-spec-proposals/pull/4140)),
  using the dedicated `/delayed_event` endpoint: `into_delayed` turns a
  `Room::send_raw` or `Room::send_state_event_raw` call into a delayed send, and
  `Client::update_delayed_event` cancels / restarts / sends a scheduled event.
  With the `unstable-msc4354` feature, a delayed message-like event can also be
  made sticky by calling `with_sticky_duration` before `into_delayed`.
  ([#6973](https://github.com/matrix-org/matrix-rust-sdk/pull/6973))
- Added `Room::subscribe_to_state_events`, a stream that yields the full current
  list of state events of a given type in this room.
  ([#6979](https://github.com/matrix-org/matrix-rust-sdk/pull/6979))
- Added `Client::subscribe_to_custom_to_device_messages`, a stream of the custom
  to-device messages received by this client, optionally restricted to a list of
  event types, yielded as `ToDeviceMessage`s carrying the decrypted event and,
  for a message that arrived encrypted, its `EncryptionInfo`.
  ([#6980](https://github.com/matrix-org/matrix-rust-sdk/pull/6980))
- Add support for the sticky events sliding sync extension
  ([MSC4480](https://github.com/matrix-org/matrix-spec-proposals/pull/4480))
  behind the `unstable-msc4354` feature, enabled with
  `SlidingSyncBuilder::with_sticky_events_extension()`.
  ([#7014](https://github.com/matrix-org/matrix-rust-sdk/pull/7014))
- `EventCache::thread_info` is a new method to retrieve the `ThreadInfo` of a
  particular thread in a particular room.
  ([#7034](https://github.com/matrix-org/matrix-rust-sdk/pull/7034))
- A reaction or redaction that failed to send can be retried with
  `SendHandle::unwedge()`, on the handle returned when it was queued.
  ([#7039](https://github.com/matrix-org/matrix-rust-sdk/pull/7039))
- `OAuthCrossSigningResetInfo` has a new `as_auth_data()` function to create
  UIAA `AuthData` for passing to a reset handle's `auth()` function.
  ([#7054](https://github.com/matrix-org/matrix-rust-sdk/pull/7054))
- Added `MediaFetcher::get_media_content_with_config`. With this, you can
  retrieve the content of some `MediaSource` providing a custom `RequestConfig`
  to handle retries or timeouts. Also implemented it for `DefaultMediaFetcher`.
  ([#7061](https://github.com/matrix-org/matrix-rust-sdk/pull/7061))
- In the send queue code, added `SendHandle::transaction_id` which exposes the
  underlying `TransactionId` used for sending the associated event.
  ([#7069](https://github.com/matrix-org/matrix-rust-sdk/pull/7069))
- `RoomSendQueue::send` and `RoomSendQueue::send_raw` now optionally support
  sending the event as sticky via the `with_sticky_duration` builder function on
  the returned future.
  ([#7108](https://github.com/matrix-org/matrix-rust-sdk/pull/7108))
- `HttpError` when sending a request that will cause a retry will be logged and
  display the 'retry after' time.
  ([#7128](https://github.com/matrix-org/matrix-rust-sdk/pull/7128))
- Add `GalleryConfig::extra_content` and `GalleryItemInfo::extra_content` for
  custom gallery and item fields.
  ([#7154](https://github.com/matrix-org/matrix-rust-sdk/pull/7154))
- Added support for the MSC4388 variant of the QR code login. The feature can be
  enabled using the `unstable-msc4388` feature flag.
  ([#7186](https://github.com/matrix-org/matrix-rust-sdk/pull/7186))
- Added `Client::wait_for_sync()`, which returns a future that'll complete
  whenever a sync response has been processed by the client. Works with both
  sync v2 and simplified slidying sync.
  ([#7242](https://github.com/matrix-org/matrix-rust-sdk/pull/7242))
- The preexisting, private `WeakClient` struct is now public. This weak
  reference to a `Client` is useful when spawning a background task that
  shouldn't keep the `Client` alive. It can be created with
  `Client::downgrade(&self)`.
  ([#7244](https://github.com/matrix-org/matrix-rust-sdk/pull/7244))
- Add `Client::has_encrypted_rooms`, which reports whether the user has joined
  at least one encrypted room (ignoring spaces, invites, knocks and left rooms).

  This method consults the local cache first, falling back to asking the
  homeserver directly if it lacks this information locally, up to a
  caller-supplied timeout.

  This lets clients show a less alarming identity reset warning to users who
  have no encrypted chats.
  ([#7266](https://github.com/matrix-org/matrix-rust-sdk/pull/7266))
- `EventCache::run_search_backfill` now first indexes the events already saved
  in the event cache store, once, filling in search indexes that missed events
  or were recreated. `StoreSizes` also gained a `search_index` field: the disk
  size of the search index, as returned by `Client::get_store_sizes`.
  ([#7268](https://github.com/matrix-org/matrix-rust-sdk/pull/7268))
- The widget driver now supports the `org.matrix.msc4533.rtc_livekit_get_token`
  and `org.matrix.msc4533.rtc_livekit_delegate_delayed_leave` widget actions and
  capabilities from
  [MSC4533](https://github.com/matrix-org/matrix-spec-proposals/pull/4533),
  which proxy the homeserver's `/rtc/livekit/get_token` and
  `/rtc/livekit/delegate_delayed_leave` endpoints
  ([MSC4195](https://github.com/matrix-org/matrix-spec-proposals/pull/4195)) to
  the widget. `Capabilities` gained the `rtc_livekit_get_token` and
  `rtc_livekit_delegate_delayed_leave` fields.
  ([#7279](https://github.com/matrix-org/matrix-rust-sdk/pull/7279))
- Add `ClientBuilder::with_event_cache()` to enable/disable the `EventCache` and
  the `LatestEvents`. It reduces memory usage in processes that don't need it,
  e.g. a notification service extension. Clients created with
  `Client::notification_client` inherit this setting from their parent.
  ([#7282](https://github.com/matrix-org/matrix-rust-sdk/pull/7282))
- `SyncSettings` now have a new boolean field `throttle_sync_loop`, true by
  default (to mimic the previous behavior). When this flag is set, then all the
  sync v2 loops will be throttled to handle at most one sync response per
  second. The involved methods are:

  - `Client::sync()`
  - `Client::sync_with_callback()`
  - `Client::sync_with_result_callback()`
  - `Client::sync_stream()`

  ([#7298](https://github.com/matrix-org/matrix-rust-sdk/pull/7298))
- `OAuthSession` now implements `Serialize` and `Deserialize`, so an OAuth 2.0
  session can be persisted and restored with `OAuth::restore_session()`, like
  `MatrixSession` for the Matrix authentication API. The fields of its `user`
  are flattened. For tests, the `whoami` mock gained `ok_with_user_id()`, to
  answer with a given user ID.
  ([#7316](https://github.com/matrix-org/matrix-rust-sdk/pull/7316))
- Add `Room::fetch_missing_global_profiles_in_background` to fetch the missing
  global profiles of a room's joined members using
  [MSC4536](https://github.com/matrix-org/matrix-spec-proposals/pull/4536),
  behind the `unstable-msc4536` feature.
  ([#7320](https://github.com/matrix-org/matrix-rust-sdk/pull/7320))
- Added `Client::observe_total_unread_notifications`, a stream of the total
  unread notification count across joined rooms. It returns the current value
  right away, then recomputes it at most once every `min_interval` when rooms
  change, emitting only when the count differs.
  ([#7337](https://github.com/matrix-org/matrix-rust-sdk/pull/7337))
- Add support for configuring, fetching and observing room invite permissions
  using `m.invite_permission_config`. See the
  [Matrix specification](https://spec.matrix.org/v1.19/client-server-api/#minvite_permission_config).
  ([#7373](https://github.com/matrix-org/matrix-rust-sdk/pull/7373))
- Added `Client::media_metrics` and `Room::media_metrics`, returning the number
  of media events and the size of their cached representations, grouped by media
  type. ([#7375](https://github.com/matrix-org/matrix-rust-sdk/pull/7375))
- Add `SearchIndex::clear`, to delete all the room indexes from memory and disk,
  while keeping the other files in the search index directory.
  ([#7388](https://github.com/matrix-org/matrix-rust-sdk/pull/7388))
- `RoomKeyImportError` can now be exposed through UniFFI when the `uniffi`
  feature is enabled. It is registered as a flat error, so bindings can return
  it directly and foreign code receives the variant together with its error
  message. ([#7399](https://github.com/matrix-org/matrix-rust-sdk/pull/7399))
- Added the Circle
  ([MSC4546](https://github.com/matrix-org/matrix-spec-proposals/pull/4546))
  video info, gated behind the `unstable-msc4546` feature.
  ([#7402](https://github.com/matrix-org/matrix-rust-sdk/pull/7402))
- Add `Client::rtc_livekit_get_token` and
  `Client::rtc_livekit_delegate_delayed_leave`, which call the homeserver's
  `/rtc/livekit/get_token` and `/rtc/livekit/delegate_delayed_leave` endpoints
  as per
  ([MSC4195](https://github.com/matrix-org/matrix-spec-proposals/pull/4195)).
  ([#7428](https://github.com/matrix-org/matrix-rust-sdk/pull/7428))
- The homeserver's message retention configuration
  ([MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)) is
  now cached in the `Client` with a TTL of 6 hours, and persisted in the state
  store so it is available after a restart without connectivity. Added
  `Client::retention_configuration()` to get it from the cache, refreshing it if
  it is missing or has expired, and
  `Client::subscribe_to_retention_configuration()` to observe its changes.

  Also added `MatrixMockServer::mock_get_retention_configuration()` to mock the
  endpoint in tests.
  ([#7475](https://github.com/matrix-org/matrix-rust-sdk/pull/7475))
- Add `sliding_sync::Version::Stable` for the stable version of MSC4186, with
  `VersionBuilder::Stable` and `VersionBuilder::DiscoverStable`.
  `VersionBuilder::Discover` picks the stable version if the homeserver
  advertises it, the unstable one otherwise, and fails with
  `VersionBuilderError::NoVersionIsSet` if neither is advertised.
  `Client::available_sliding_sync_versions` now reports the stable version too.
  Requests are still sent to the unstable endpoint.
  ([#7479](https://github.com/matrix-org/matrix-rust-sdk/pull/7479))
- Added `Room::subscribe_to_effective_retention()` to observe the effective
  message retention policy of a room
  ([MSC1763](https://github.com/matrix-org/matrix-spec-proposals/pull/1763)),
  returning a stream of `Option<RoomRetentionEventContent>`.
  ([#7501](https://github.com/matrix-org/matrix-rust-sdk/pull/7501))
- Expose `HttpSettings` and `HttpClient` on non-wasm targets, so an HTTP client
  can be created outside of a `Client` while sharing its configuration and
  behaviour. `HttpClient::with_settings()` builds one from `HttpSettings`
  (proxy, user agent, TLS verification and root certificates) and a default
  `RequestConfig`, which also provides its timeouts. `HttpClient::send_raw()`
  sends an arbitrary HTTP request and returns the body of the response, using
  the same retries with exponential backoff and concurrent request limits as the
  Matrix API requests.
  ([#7515](https://github.com/matrix-org/matrix-rust-sdk/pull/7515))
- Use the stable `/rtc/livekit/get_token` and
  `/rtc/livekit/delegate_delayed_leave` endpoints as per
  [MSC4195](https://github.com/matrix-org/matrix-spec-proposals/pull/4195) if
  the homeserver advertises the `org.matrix.msc4195.stable` feature.
  ([#7527](https://github.com/matrix-org/matrix-rust-sdk/pull/7527))
- Add `Account::set_image_pack_enabled_globally()`, which enables or disables an
  [image pack](https://spec.matrix.org/v1.19/client-server-api/#image-packs) in
  all the rooms through the `m.image_pack.rooms` account data.
  ([#7553](https://github.com/matrix-org/matrix-rust-sdk/pull/7553))
- Populate the search index through the
  `EventCache::run_search_backfill(SearchBackfillStrategy)` which sweeps every
  room down to a 3-month floor, front-loaded by recency.
  ([#6842](https://github.com/matrix-org/matrix-rust-sdk/pull/6842))
- Allow sending events as sticky as per
  [MSC4354](https://github.com/matrix-org/matrix-spec-proposals/pull/4354).
  Stickiness is enabled via `SendMessageLikeEvent::with_sticky_duration`.
  Whether or not the homeserver actually supports sticky events can be checked
  with `Client::supports_sticky_events`.
  ([#7106](https://github.com/matrix-org/matrix-rust-sdk/pull/7106))
- Support sticky events
  ([MSC4354](https://github.com/matrix-org/matrix-spec-proposals/pull/4354)) in
  the widget driver as per
  [MSC4407](https://github.com/matrix-org/matrix-spec-proposals/pull/4407),
  behind the `unstable-msc4354` feature flag. `Capabilities` gained
  `send_sticky_event` and `receive_sticky_event`. This requires the client to
  sync with simplified sliding sync.
  ([#7508](https://github.com/matrix-org/matrix-rust-sdk/pull/7508))

### Changed

- [**breaking**] `LoginWithQrCode`, `LoginWithGeneratedQrCode`,
  `GrantLoginWithScannedQrCode` and `GrantLoginWithGeneratedQrCode` no longer
  borrow from the `Client` and QR code data, so they can be moved into spawned
  tasks, e.g. when cancelling them cooperatively with
  `CancellableIntoFutureExt::cancellable`.
  ([#6677](https://github.com/matrix-org/matrix-rust-sdk/pull/6677))
- The `event_cache::RoomEventCacheUpdate` enum gains a new `UpdateThreadSummary`
  variant. In the same vain, the `event_cache::ThreadEventCacheUpdate` enum
  gains a new `UpdateSummary` variant. The `ThreadSummary` is not optional. Both
  variants represent an update about a `ThreadSummary` as the name suggests.
  ([#7034](https://github.com/matrix-org/matrix-rust-sdk/pull/7034))
- [**breaking**] The `auth` parameter of `CrossSigningResetHandle::auth` and
  `IdentityResetHandle::auth` is now required.
  ([#7054](https://github.com/matrix-org/matrix-rust-sdk/pull/7054))
- `SendReactionHandle` and `SendRedactionHandle` have been removed: `SendHandle`
  covers reactions and redactions too. `RoomSendQueue::redact()`,
  `SendHandle::react()` and the `React` and `Redaction` variants of
  `LocalEchoContent` now all hand out a plain `SendHandle`.
  ([#7103](https://github.com/matrix-org/matrix-rust-sdk/pull/7103))
- [**breaking**] `RoomSendQueue::send_raw` now returns a `SendRawEvent` future.
  ([#7108](https://github.com/matrix-org/matrix-rust-sdk/pull/7108))
- [**breaking**] Introduce a `MessageDecodeError` enum and move the `Utf8` and
  `Json` error variants from `SecureChannelError` into it.
  ([#7123](https://github.com/matrix-org/matrix-rust-sdk/pull/7123))
- [**breaking**] Introduce a `DecryptionError` enum and move the `EciesError`
  under it. ([#7124](https://github.com/matrix-org/matrix-rust-sdk/pull/7124))
- The OAuth 2.0 login flows now request the stable `urn:matrix:client:api:*` and
  `urn:matrix:client:device:<device_id>` scopes (introduced in Matrix v1.15),
  instead of the unstable `urn:matrix:org.matrix.msc2967.client:*` variants.
  ([#7134](https://github.com/matrix-org/matrix-rust-sdk/pull/7134))
- [**breaking**] `Client::subscribe_to_ignore_user_list_changes()` subscribes to
  a `Vec<OwnedUserId>` rather than a `Vec<String>`. The strings were already
  Matrix user IDs but this change makes it obvious.
  ([#7159](https://github.com/matrix-org/matrix-rust-sdk/pull/7159))
- The `EventCache` is now always enabled. Before, one had to call
  `EventCache::subscribe` to enable it. The `EventCache::subscribe` and the
  `EventCache::has_subscribed` methods have been removed. Consequently, the
  `EventCacheError::NotSubscribedYet` variant has been removed too.
  ([#7170](https://github.com/matrix-org/matrix-rust-sdk/pull/7170))
- [**breaking**] `CrossSigningResetAuthType::Uiaa` now holds a
  `UiaaCrossSigningResetInfo`, which guarantees a UIAA `session()` and exposes
  the full `UiaaInfo` via `auth_info()`, plus an `as_password_auth_data()`
  helper. ([#7259](https://github.com/matrix-org/matrix-rust-sdk/pull/7259))
- [**breaking**] Message search results are now sorted by timestamp, newest
  first, instead of by relevance score. `SearchResult::events`,
  `Room::search_messages` and `GlobalSearchBuilder::build` now yield the event's
  `MilliSecondsSinceUnixEpoch` timestamp in place of the `f32` score.
  ([#7260](https://github.com/matrix-org/matrix-rust-sdk/pull/7260))
- [**breaking**] `Client::event_cache` now returns an `Option<&EventCache>` if
  the `EventCache` has been disabled. Also, `Client::latest_events` also returns
  an `Option<&LatestEvents>` since it depends on the `EventCache`. Finally,
  `Room::event_cache` has been removed to simplify the API.
  ([#7282](https://github.com/matrix-org/matrix-rust-sdk/pull/7282))
- Upgrades rustl to
  [`0.23.46`](https://github.com/rustls/rustls/releases/tag/v%2F0.23.46), which
  contains several security fixes.
  ([#7288](https://github.com/matrix-org/matrix-rust-sdk/pull/7288))
- A global search now opens the search indexes of the rooms concurrently, on
  blocking threads, instead of one by one while searching, which makes the first
  global search much faster for accounts with many rooms.
  ([#7304](https://github.com/matrix-org/matrix-rust-sdk/pull/7304))
- [**breaking**] `Room::send_state_event_raw` now always returns a
  `SendRawStateEvent`, even without the `experimental-encrypted-state-events`
  feature (instead of the result -event_id- directly), so a custom
  `RequestConfig` can be set with `SendRawStateEvent::with_request_config`.
  ([#7312](https://github.com/matrix-org/matrix-rust-sdk/pull/7312))
- `encryption::recovery::futures::*` and
  `encryption::secret_storage::futures::CreateStore` have a new `with_key`
  method that can be used to create secret storage with a pre-generated key,
  rather than only being able to generate the key while enabling recovery.
  ([#7329](https://github.com/matrix-org/matrix-rust-sdk/pull/7329))
- `Encryption::reset_cross_signing()` no longer writes the new cross-signing
  identity to the crypto store before the server has accepted it.

  The new identity is now generated up front, uploaded, and only persisted once
  the `/keys/device_signing/upload` request succeeds, including when the upload
  is gated behind user-interactive authentication and completed later through
  `CrossSigningResetHandle::auth()`. Cancelling or abandoning the reset now
  leaves the account in its original state, and
  `CrossSigningResetHandle::auth()` can be safely retried if committing the new
  identity or uploading the device signatures fails part-way.

  This is a partial fix for the identity-reset half of
  [element-hq/element-meta#3344](https://github.com/element-hq/element-meta/issues/3344).
  ([#7341](https://github.com/matrix-org/matrix-rust-sdk/pull/7341))
- [**breaking**] `OAuth::msc_4388_rendezvous_server_supported()` is now only
  available when the `unstable-msc4388` feature is enabled. The
  `unstable-msc4388` feature of Ruma is also no longer enabled unconditionally;
  it is now enabled by the SDK's `unstable-msc4388` feature.
  ([#7416](https://github.com/matrix-org/matrix-rust-sdk/pull/7416))
- [**breaking**] `Client::get_retention_configuration()` has been renamed to
  `Client::fetch_retention_configuration()`. It always makes a request to the
  homeserver, and now also updates the cached retention configuration.
  - [**breaking**] `Room::effective_retention()` takes a new
    `can_refresh_global_configuration` parameter and uses the cached homeserver
    retention configuration. If the parameter is `false`, no request is made and
    the cached value is used even if it has expired, returning `None` if it was
    never fetched.

  ([#7475](https://github.com/matrix-org/matrix-rust-sdk/pull/7475))
- [**breaking**] `sliding_sync::Version::Native`, `VersionBuilder::Native`,
  `VersionBuilder::DiscoverNative` and
  `VersionBuilderError::NativeVersionIsUnset` are renamed to
  `Version::Unstable`, `VersionBuilder::Unstable`,
  `VersionBuilder::DiscoverUnstable` and
  `VersionBuilderError::UnstableVersionIsUnset`, as they refer to the unstable
  version of MSC4186.
  ([#7479](https://github.com/matrix-org/matrix-rust-sdk/pull/7479))
- [**breaking**] `Client::fetch_retention_configuration()` and
  `Client::retention_configuration()` now return an `Option`, which is `None`
  instead of an error when the homeserver doesn't implement the endpoint.
  ([#7502](https://github.com/matrix-org/matrix-rust-sdk/pull/7502))
- [**breaking**] `Client::http_client()` now returns the `HttpClient` used by
  the `Client`, including its `RequestConfig` retry and concurrency limits,
  instead of the underlying `reqwest::Client`. Use the new `HttpClient::raw()`
  to get the `reqwest::Client`.
  ([#7541](https://github.com/matrix-org/matrix-rust-sdk/pull/7541))

### Fixed

- Sliding sync connections with the E2EE extension now send the outgoing E2EE
  requests right after handling a sync response, instead of waiting for the next
  sync request. This fixes SAS verification stalling for up to a long-poll
  timeout per step.
  ([#6753](https://github.com/matrix-org/matrix-rust-sdk/pull/6753))
- When native authentication is used, any failure of
  `POST /_matrix/client/v3/refresh` signed the user out, including a timeout or
  a 5xx from a proxy sitting in front of the homeserver. Only a client-error
  response now broadcasts `SessionChange::UnknownToken`, matching the OAuth 2.0
  path, which signs the user out solely on `invalid_grant`.
  ([#7038](https://github.com/matrix-org/matrix-rust-sdk/pull/7038))
- An unrecoverable send error no longer disables the room's send queue. The
  failed request is wedged, which already blocks the room's queue while
  preserving ordering, so unwedging or aborting it is now enough to get the
  queue going again; previously the client also had to call
  `RoomSendQueue::set_enabled(true)`.
  ([#7039](https://github.com/matrix-org/matrix-rust-sdk/pull/7039))
- Unread counts are now recomputed when a back-pagination loads a read receipt's
  target event from the local store, not just when it is fetched from the
  network. Previously a room kept a stale count until an unrelated sync
  recomputed it, whether the target sat in a never-loaded chunk or in one
  unloaded after a limited sync.
  ([#7048](https://github.com/matrix-org/matrix-rust-sdk/pull/7048))
- The inlined HTML script that extracts and renders Mermaid diagrams in the
  rustdoc has been included in the published crate source. Previously they were
  not, and the script was referenced in the rustdoc with a path relative to the
  monorepo root, which failed to resolve when individual crates are published,
  thus breaking rustdoc build on docs.rs.
  ([#7058](https://github.com/matrix-org/matrix-rust-sdk/pull/7058))
- Remove outdated `to_device` token when switching from sync v3 to Sliding Sync
  on synapse. ([#7135](https://github.com/matrix-org/matrix-rust-sdk/pull/7135))
- A send queue request no longer wedges when refreshing the access token fails
  for an undefinitive reason, such as a transport failure or a server 500. Only
  a refresh token the server actually rejects marks the request as unrecoverable
  and anything else leaves it queued to be sent again. A request the send queue
  wedged because the homeserver rejected the access token is now unwedged as
  soon as the session has a working one again.
  ([#7140](https://github.com/matrix-org/matrix-rust-sdk/pull/7140))
- A thread reply that arrives bundled inside an undecryptable thread root is now
  decrypted as soon as it is saved, given that it previously failed to decrypt
  for an unknown reason and we now have the key.
  ([#7146](https://github.com/matrix-org/matrix-rust-sdk/pull/7146))
- [**breaking**] `QrAuthMessage::LoginProtocol` now carries a
  `LoginProtocolData`, so an `m.login.protocol` message for an unsupported
  protocol is answered with an `unsupported_protocol` failure instead of failing
  to deserialize. Over MSC4388 channels the device authorization grant fields
  are now sent next to the `protocol` field, as in the latest MSC4108, and a
  device authorization grant nested in a `device_authorization_grant` field is
  rejected as an unexpected message.
  `QrAuthMessage::authorization_grant_login_protocol()` is no longer public.
  ([#7157](https://github.com/matrix-org/matrix-rust-sdk/pull/7157))
- [**breaking**] The `homeserver` field of `QrAuthMessage::LoginFailure` and
  `QRCodeLoginError::LoginFailure` is now an `Option<String>` instead of an
  `Option<Url>`. MSC4108 defines this field as a server name, such as
  `matrix.org`, so an `m.login.failure` message carrying a server name
  previously failed to deserialize. Both server names and homeserver URLs, as
  sent by older implementations, are now accepted, and either can be passed to
  `ClientBuilder::server_name_or_homeserver_url()`.
  ([#7158](https://github.com/matrix-org/matrix-rust-sdk/pull/7158))
- Editing the caption of a queued media event or gallery no longer drops the
  custom fields added with `extra_content`, including those of the gallery's
  items. When the media is already being sent, the follow-up edit keeps them in
  its `m.new_content`. The local echo keeps them too.
  ([#7169](https://github.com/matrix-org/matrix-rust-sdk/pull/7169))
- `utils::is_room_alias_format_valid` now accepts valid room aliases whose
  server name has a port or is an IPv6 literal, such as `#room:example.org:8448`
  or `#room:[::1]`. Previously, it rejected any alias that contained more than
  one `:`. ([#7197](https://github.com/matrix-org/matrix-rust-sdk/pull/7197))
- `Client::total_unread_notifications` no longer counts joined spaces and old
  room versions whose successor is joined, left or banned. Room lists hide these
  rooms, so their notifications couldn't be cleared and kept the badge stuck.
  ([#7203](https://github.com/matrix-org/matrix-rust-sdk/pull/7203))
- The `EventCache` receives its `RoomUpdates` directly from the sync response
  flow, instead of via the `Client::subscribe_to_all_room_updates` channel.

  Receiving `RoomUpdates` via `Client::subscribe_to_all_room_updates` poses
  several problems. First off, this entire workflow is async, making things
  harder to debug. Second, if the `EventCache` fails at some point, it will not
  make the sync flow to fail. So in the case of Sliding Sync, the `pos` value is
  persisted as if no problem happened. In this particular example, for the
  end-user, the experience is terrible as messages can be missing! Now, if it
  fails, it makes the entire sync response flow to fail.
  ([#7204](https://github.com/matrix-org/matrix-rust-sdk/pull/7204))
- `Media::get_media_file()` no longer kills the app on 32-bit Android 8 to 10
  devices. It reopened its temporary file with `NamedTempFile::reopen()`, which
  calls the `statx` system call on 32-bit platforms since `tempfile` 3.24.0, and
  the seccomp filter of these Android versions terminates any app using it.
  ([#7228](https://github.com/matrix-org/matrix-rust-sdk/pull/7228))
- The send queue no longer wedges a reaction the server rejects with
  `M_DUPLICATE_ANNOTATION`, which happens when the same reaction was already
  sent, for example from another device while this one was offline. The reaction
  is dropped instead, so it no longer blocks every later message in the room.
  ([#7236](https://github.com/matrix-org/matrix-rust-sdk/pull/7236))
- Don't consider most HTTP error codes (400-600) retryable. Instead, a small
  subset of them will be considered retryable and the rest permanent failures.
  ([#7237](https://github.com/matrix-org/matrix-rust-sdk/pull/7237))
- When granting a login with a generated QR code using MSC4388, the existing
  device now sends its access token when creating the rendezvous session.
  Previously, this failed on homeservers that only allow authenticated users to
  create rendezvous sessions, even though
  `msc_4388_rendezvous_server_supported()` had reported support.
  ([#7239](https://github.com/matrix-org/matrix-rust-sdk/pull/7239))
- QR code login using the MSC4388 variant now always exchanges the
  `m.login.protocols` message, and the new device logs in to the homeserver it
  names. This is incompatible with previous SDK versions when the existing
  device generated the QR code.
  ([#7241](https://github.com/matrix-org/matrix-rust-sdk/pull/7241))
- When granting a QR code login using the MSC4388 variant, the login is aborted
  early with the new `QRCodeGrantLoginError::NoSupportedProtocols` error if the
  authorization server doesn't support the device authorization grant.
  ([#7249](https://github.com/matrix-org/matrix-rust-sdk/pull/7249))
- Don't take into account push actions of redacted events in
  `ReadReceipts::process_event`.
  ([#7258](https://github.com/matrix-org/matrix-rust-sdk/pull/7258))
- Prevent a memory leak by avoiding a reference cycle to `Client` instances in
  the `LatestEvents` submodule (`listen_to_updates_task`).
  ([#7263](https://github.com/matrix-org/matrix-rust-sdk/pull/7263))
- When granting a QR code login, `m.login.protocol_accepted` is now sent to the
  new device before `GrantLoginProgress::WaitingForAuth` is emitted, instead of
  after the `ContinuationMessageSender` is confirmed. Previously the new device
  did not show its user code or poll for the access token until the existing
  device had resumed and confirmed.
  ([#7267](https://github.com/matrix-org/matrix-rust-sdk/pull/7267))
- The search indexer no longer drops events when many rooms are updated at once
  (e.g. a large sync), which left those messages unsearchable.
  ([#7268](https://github.com/matrix-org/matrix-rust-sdk/pull/7268))
- An HTTP-date `Retry-After` value on rate-limited responses is now respected
  when retrying a request, instead of falling back to the exponential backoff.
  ([#7271](https://github.com/matrix-org/matrix-rust-sdk/pull/7271))
- The event cache now shrinks a room back to its last chunk after a background
  back-pagination (read receipts, latest events, search backfill) when nothing
  is subscribed to it, instead of keeping every paginated event in memory.

  Cancelling the creation of a room's or a thread's event cache no longer leaves
  it half-created, which made every later attempt fail with
  `CacheStateAlreadyExists`.
  ([#7313](https://github.com/matrix-org/matrix-rust-sdk/pull/7313))
- Automatic back-pagination no longer runs for spaces, which have no messages to
  find, nor for rooms the user hasn't joined.
  ([#7314](https://github.com/matrix-org/matrix-rust-sdk/pull/7314))
- When looking for the latest event using `Builder::new_remote`, we will try to
  back paginate in the store events too for up to 10 chunks.

  This fixes an issue uncovered when shrinking the linked chunk for a room after
  it's been automatically back paginated, which in turn triggered a selection of
  new latest events for the room: however, since the code only supported
  searching for this latest event candidate in the in-memory events, and we just
  shrunk that, sometimes this just-selected event was missing because it wasn't
  in this first chunk, which triggered another automatic back pagination
  attempt, in a loop of back pagination -> latest event selection -> back
  pagination, etc.
  ([#7318](https://github.com/matrix-org/matrix-rust-sdk/pull/7318))
- A session that bootstraps or resets cross-signing now sees
  `Encryption::verification_state()` become `Verified` as soon as the signatures
  are uploaded, instead of staying `Unverified` until the next sync. The state
  also stays `Unknown`, rather than briefly reporting `Unverified`, while our
  own identity isn't known yet.
  ([#7325](https://github.com/matrix-org/matrix-rust-sdk/pull/7325))
- `Encryption::has_devices_to_verify_against` no longer counts the current
  device. Previously, a cross-signed device would count itself, so the method
  could return `true` even when the user had no other devices.
  ([#7328](https://github.com/matrix-org/matrix-rust-sdk/pull/7328))
- Drop events with no event type before they reach the cache.

  This prevents a divergence between the in-memory events and the stored events
  in the cache, which led to some operations replacing or removing the wrong
  items. ([#7371](https://github.com/matrix-org/matrix-rust-sdk/pull/7371))
- When the `EventCache` fails to handle a room update (e.g. `JoinedRoomUpdate`),
  it no longer ignores the error. Errors are forwarded to the caller. It will
  stop the sync flow, and thus, in the case of Sliding Sync for example, will
  forbid the `pos` value to be persisted.

  This fix has raised another problem with the `NotificationClient`:
  `EventCache` and `LatestEvents` were cloned from the original parent `Client`.
  This is no longer the case: `NotificationClient` always has `EventCache` and
  `LatestEvents` disabled.
  ([#7374](https://github.com/matrix-org/matrix-rust-sdk/pull/7374))
- When either `RoomEventCacheState` or `ThreadEventCacheState` shrink their
  linked chunk to its first chunk, sometimes this operation can fail: we guard
  against this, so this is not problematic. However, when this happens and the
  metadata _can_ be loaded, that metadata will be kept, and trying to use this
  cache will try using a newly created empty chunk with the stale metadata of a
  previously existing chunk that's no longer there, and that ends up causing the
  panic:

  ```text
  internal error: entered unreachable code: Inserting new chunk with no previous nor next chunk identifiers is impossible
  ```

  The fix seems to be to just discard the stale metadata, which will be
  re-created for the empty linked chunk anyway.
  ([#7389](https://github.com/matrix-org/matrix-rust-sdk/pull/7389))
- The search index is now fed by its own unbounded channel instead of
  subscribing to the event cache's linked chunk update broadcast channel. Under
  bursts of updates, the indexer could lag behind that channel and skip updates,
  leaving their events unindexed for good.

  Events that were unable to decrypt when received, and got decrypted later on,
  are now indexed for search.
  ([#7390](https://github.com/matrix-org/matrix-rust-sdk/pull/7390))
- The event cache no longer clears all rooms when the client is activated (e.g.
  when restoring a session) with a non-empty ignored user list in the store.
  Loading the stored ignored user list was mistaken for the user ignoring or
  unignoring someone.
  ([#7397](https://github.com/matrix-org/matrix-rust-sdk/pull/7397))
- Fix Megolm session not being invalidated when a user kicks or bans another
  room member themselves.

  All membership events sent by the current user were ignored, which allowed the
  existing session to remain valid after another member was removed from the
  room. ([#7411](https://github.com/matrix-org/matrix-rust-sdk/pull/7411))
- Fix the wasm build when the unstable-msc4426 feature is enabled
  ([#7429](https://github.com/matrix-org/matrix-rust-sdk/pull/7429))
- `Client::create_room` no longer retries its request, since room creation is
  not idempotent and retrying could create duplicate rooms.
  ([#7453](https://github.com/matrix-org/matrix-rust-sdk/pull/7453))
- Events related to a thread root are now included in the threaded timeline if
  they were received during sync.
  ([#7464](https://github.com/matrix-org/matrix-rust-sdk/pull/7464))
- Forgetting a room no longer empties the event caches of other rooms.
  ([#7467](https://github.com/matrix-org/matrix-rust-sdk/pull/7467))
- The event cache could send timeline `VectorDiff`s out of order when the send
  queue, a sync, or a back-pagination from disk changed the same room or thread
  concurrently, leading subscribers such as the timeline to show an event twice
  or to remove the wrong one. Timeline diffs are now always sent while the event
  cache state lock is held.
  ([#7468](https://github.com/matrix-org/matrix-rust-sdk/pull/7468))
- Room keys received from the `OlmMachine` are now collected in a dedicated task
  while the event cache's redecryptor (R2D2) is busy, and processed once it
  becomes available.

  Previously, a busy redecryptor - for example, one working through a large
  batch of events - could lag behind the room key broadcast channel and miss
  keys, leaving events in the timeline undecrypted even though their keys had
  arrived. ([#7476](https://github.com/matrix-org/matrix-rust-sdk/pull/7476))
- Unread counts for threads are now recomputed when a back-pagination loads a
  read receipt's target event from the local store.
  ([#7478](https://github.com/matrix-org/matrix-rust-sdk/pull/7478))
- Only report the current own `beacon_info` from
  `Client::observe_own_beacon_info_updates`, and stop `LiveLocationsObserver`
  from briefly dropping or replacing a share when older `beacon_info` events are
  replayed in a sync timeline.
  ([#7487](https://github.com/matrix-org/matrix-rust-sdk/pull/7487))

## [0.19.1](https://github.com/matrix-org/matrix-rust-sdk/tree/0.19.1) - 2026-09-18

### Fixed

- The inlined HTML script that extracts and renders Mermaid diagrams in the
  rustdoc has been included in the published crate source. Previously they were
  not, and the script was referenced in the rustdoc with a path relative to the
  monorepo root, which failed to resolve when individual crates are published,
  thus breaking rustdoc build on docs.rs.
  ([#7058](https://github.com/matrix-org/matrix-rust-sdk/pulls/7058))

## [0.19.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.19.0) - 2026-09-16

### Removed

- `EventCache::save_events` has been removed. This API was ideal to create
  deadlocks in the Event Cache if not used with special care. Moreover, it
  breaks the isolation between components and was violating the clear separation
  of responsibility between components.

  The implications are the following: `Room::messages`, `Room::event`,
  `Room::event_with_context` and `Room::relations` no longer save fetched events
  in the Event Cache.
  ([#6629](https://github.com/matrix-org/matrix-rust-sdk/pull/6629))

### Added

- The `ThreadEventCache` has a persistent storage! All events received from the
  server can now be found locally without reaching the server anymore, which
  means: thread offline support!

  Moreover, `ThreadEventCache` contains more events, like edits and redactions!
  Previously, these events were located in the `RoomEventCache` for technical
  reasons. This is now solved and works as expected.
  ([#6517](https://github.com/matrix-org/matrix-rust-sdk/pull/6517))
- The pinned-events cache, aka `PinnedEventsCache`, now understands annotations,
  aka reactions! All annotations to a pinned-event are now part of the
  pinned-events cache, making it possible to display the reactions live.

  At the same time, pinned-events are now deduplicated, along with all the
  related events, like edits, annotations etc.
  ([#6568](https://github.com/matrix-org/matrix-rust-sdk/pull/6568))
- Add `Encryption::dehydrated_devices()`, a high-level [MSC3814]
  dehydrated-device manager that wraps the crypto-crate primitives: probe
  support, create, rehydrate, delete, weekly rotation, a Secret Storage round
  trip for the pickle key, and a lifecycle state stream. `MatrixMockServer`
  gains `mock_*` helpers for the four MSC3814 endpoints.

  [MSC3814]: [https://github.com/matrix-org/matrix-spec-proposals/pull/3814][https-github-com-matrix-org-matrix-spec-proposals-pull-3814] ([#6606](https://github.com/matrix-org/matrix-rust-sdk/pull/6606))
- Added `Account::set_status`, `Account::clear_status`, `Account::set_call`, and
  `Account::clear_call` to write [MSC4426] user-status profile fields
  (`m.status` and `m.call`). All four are gated behind the new
  `unstable-msc4426` feature.
  ([#6616](https://github.com/matrix-org/matrix-rust-sdk/pull/6616))
- Create a `MediaFetcher` trait that allows us to replace the existing
  `DefaultMediaFetcher` with any other implementation when building a `Client`.
  ([#6625](https://github.com/matrix-org/matrix-rust-sdk/pull/6625))
- R2D2 (aka `event_cache::Redecryptor`) no longer decrypts an already decrypted
  event. It was taking its job too seriously. Can't blame it, but it was
  creating unnecessary update in the Event Cache and to all the listeners
  (Latest Event, Search, Timeline etc.).
  ([#6629](https://github.com/matrix-org/matrix-rust-sdk/pull/6629))
- Global message search results are now sorted by full-text search relevance
  score, interleaving results from different rooms by relevance rather than
  grouping them per room.
  ([#6645](https://github.com/matrix-org/matrix-rust-sdk/pull/6645))
- Add `SlidingSync::set_room_subscriptions` for updating room subscriptions
  non-destructively. This is similar to
  `SlidingSync::reset_and_add_room_subscriptions` but doesn't clear and then
  recreate all subscriptions. Instead, it removes existing subscriptions for
  rooms that are not resubscribed and adds new subscriptions for resubscribed
  rooms that don't already exist. Unlike
  `SlidingSync::reset_and_add_room_subscriptions`, this method does not mark
  members as unsynced.
  ([#6652](https://github.com/matrix-org/matrix-rust-sdk/pull/6652))
- Add client-owned presence configuration that can optionally send an immediate
  presence update. Generated sync requests use the client presence by default,
  which starts as unavailable, while classic sync settings can still override it
  per request.
  ([#6672](https://github.com/matrix-org/matrix-rust-sdk/pull/6672))
- `ThreadEventCache` auto-shrinks when no more subscribers are alive.
  Subscribers are returned by [`ThreadEventCache::subscribe`]. When the last
  subscriber is dropped, it means no external API are listening to this cache,
  and thus it shrinks to its last chunk of events, to save memory. This
  behaviour was already present for `RoomEventCache`.
  ([#6690](https://github.com/matrix-org/matrix-rust-sdk/pull/6690))
- Added a new top-level `Error` variant, `SignatureError` representing errors
  that occurred signing or verifying cryptographic data.
  ([#6715](https://github.com/matrix-org/matrix-rust-sdk/pull/6715))
- `ClientBuilder::with_x509_signer` and `ClientBuilder::with_x509_verifier` now
  allow configuring an X.509 signer and verifier for experimental X.509-based
  cross-signing identity verification.

  Gated behind the `experimental-x509-identity-verification` feature.
  ([#6727](https://github.com/matrix-org/matrix-rust-sdk/pull/6727))
- The new `EventCache::forget_room` method properly forget a specific room. It
  is different from `EventCache::clear_all_events` where (i) it's for a
  particular room instead of all rooms, (ii) it forgets the room, i.e. it's
  deleted from the Event Cache entirely instead of being cleared only.

  If you want to forget the room client-wise, look at `Client::forget_room`
  (which calls `EventCache::forget_room` at the time of writing).
  ([#6749](https://github.com/matrix-org/matrix-rust-sdk/pull/6749))
- Add `Client::subscribe_to_own_profile`, returning a stream of the current
  user's global profile. It emits the currently stored value and re-emits
  whenever the profile changes during sync, or an empty profile when none is
  stored. **Note:** Without the Profiles sliding sync extension enabled only an
  empty profile will be emitted and no updates will be published.
  ([#6760](https://github.com/matrix-org/matrix-rust-sdk/pull/6760))
- Add `Client::rtc_transports` that queries the RTC transport advertised by the
  homeserver using the new authenticated `GET /_matrix/client/v1/rtc/transports`
  API. The value is cached for 1 day, and it is possible to force refresh with
  `Client::refresh_rtc_transports`, or to by-pass cache with
  `Client::fetch_rtc_transports`. [**breaking**] `Client::rtc_foci` has been
  deprecated and should only be used as a fallback for homeservers that do not
  support the new API (see `Client::well_known_rtc_transports`).
  ([#6789](https://github.com/matrix-org/matrix-rust-sdk/pull/6789))
- Add support for
  [MSC4515](https://github.com/matrix-org/matrix-spec-proposals/pull/4515) and
  RTC transport discovery for widgets.
  ([#6791](https://github.com/matrix-org/matrix-rust-sdk/pull/6791))
- `AttachmentConfig` gained an `extra_content` field and `RoomSendQueue::send()`
  now returns a builder-style future with `with_extra_content()`, allowing
  additional top-level fields to be included in an event's content — e.g.
  vendor-prefixed keys that server-side push rules can match on (in lieu of
  [MSC3664](https://github.com/matrix-org/matrix-spec-proposals/pull/3664)).
  Extra fields never override the fields of the event itself. Supported by the
  send queue and the direct `Room::send_attachment` path.
  ([#6812](https://github.com/matrix-org/matrix-rust-sdk/pull/6812))
- Added `Client::enable_automatic_call_status(bool)` an opt-in auto-sync that
  mirrors this device's MatrixRTC participation into the [MSC4426] `m.call`
  profile field. Gated behind the `unstable-msc4426` feature.

  Also adds `Room::is_device_in_active_room_call(user_id, device_id)` for
  device-scoped participation checks.
  ([#6825](https://github.com/matrix-org/matrix-rust-sdk/pull/6825))
- Propagate the current tracing `Span` into the E2EE setup task.
  ([#6833](https://github.com/matrix-org/matrix-rust-sdk/pull/6833))
- The event cache gained a shared `BackPaginationQueue`
  (`EventCache::back_pagination_queue`): a single background executor that runs
  back-pagination requests from every use case by `Priority`, with a bounded
  in-flight number (`EventCacheConfig::max_concurrent_back_paginations`) and one
  run per room at a time. Enable it with
  `ClientBuilder::with_enable_automatic_back_pagination(true)`.
  ([#6838](https://github.com/matrix-org/matrix-rust-sdk/pull/6838))
- Add `Client::disable_well_known_lookup`, which disables every
  `/.well-known/matrix/client` request performed by the client, for users that
  must not emit any request to the well-known URI of their domain. When
  disabled, `Client::tile_server` returns `None`,
  `Client::well_known_rtc_transports` returns an empty list, and
  `Client::discover_rtc_transports` doesn't fall back to the well-known foci.

  Add `ClientBuilder::disable_well_known_lookup`, which controls the initial
  value of the `Client::disable_well_known_lookup` flag and additionally
  disables any homeserver discovery performed by `ClientBuilder::build`. If
  `true`, the homeserver must then be given with
  `ClientBuilder::homeserver_url`. `ClientBuilder::server_name` and
  `ClientBuilder::username` can only be resolved through the well-known, so
  `ClientBuilder::build` fails with the new
  `ClientBuildError::WellKnownLookupDisabled` variant if they are called.

  Add `Client::discover_rtc_transports`, which returns the MatrixRTC transports
  advertised by the homeserver (MSC4519), with a fallback to the well-known
  `m.rtc_foci` as long as well-known lookup is allowed by the client. Transports
  are exposed as the new `RtcTransport` enum, with a `LiveKit` variant and a
  `Custom` variant carrying the raw JSON for transport types the SDK doesn't
  know about.
  ([#6845](https://github.com/matrix-org/matrix-rust-sdk/pull/6845))
- Added the `msc_4388_rendezvous_server_supported()` method to check if the
  homeserver supports MSC4388 for the QR code login.
  ([#6871](https://github.com/matrix-org/matrix-rust-sdk/pull/6871))
- `ThreadEventCache` now applies new redactions and saves bundled latest thread
  events for events coming from the pagination, or that have been redecrypted
  (by the `Redecryptor`).
  ([#6888](https://github.com/matrix-org/matrix-rust-sdk/pull/6888))
- `ThreadEventCache` gains 4 new methods:

  1. `read_receipts` to get the `ReadReceipts` associated to the `ThreadInfo`,
  2. `num_unread_messages` to get the number of unread messages (alias of
     `read_receipts().await?.num_unread`),
  3. `num_unread_notifications` to get the number of unread notifications (alias
     of `read_receipts().await?.num_notifications`),
  4. `num_unread_mentions` to get the number of unread mentions (alias of
     `read_receipts().await?.num_mentions`).
     ([#6893](https://github.com/matrix-org/matrix-rust-sdk/pull/6893))
- Added `Room::retention()` to retrieve the current retention policy and
  `RoomPrivacySettings::update_room_retention()` to set new values.

  Leverages Ruma's `unstable-msc1763` feature flag.
  ([#6905](https://github.com/matrix-org/matrix-rust-sdk/pull/6905))
- Added `Client::get_retention_configuration` to retrieve the server level
  retention policy and per room overrides so a client can determine whether the
  server enforces any retention policy constraints.
  ([#6908](https://github.com/matrix-org/matrix-rust-sdk/pull/6908))
- `Media::get_media_preview()` returns the OpenGraph-like data a homeserver
  generates for a URL. It uses the authenticated
  `/_matrix/client/v1/media/preview_url` endpoint when the homeserver supports
  it, and falls back to the deprecated `/_matrix/media/v3/preview_url`
  otherwise. ([#6918](https://github.com/matrix-org/matrix-rust-sdk/pull/6918))
- Added `Room::effective_retention()` to return the final retention policy for a
  room combining server-wide policy with room-specific. Clients can use this
  value to determine message retention.
  ([#6919](https://github.com/matrix-org/matrix-rust-sdk/pull/6919))
- Add `Room::human_member_ids` and `Room::human_member_ids_no_sync`, which
  return the user IDs of the room members with the given memberships, without
  the service members declared by the `io.element.functional_members` state
  event. This is a convenient way to find the other party of a direct message.
  ([#6925](https://github.com/matrix-org/matrix-rust-sdk/pull/6925))
- `SendHandle::abort_with_reason()` aborts a queued send like
  `SendHandle::abort()`, and attaches a reason to the redaction that
  materializes the abort when the event had already been sent by the time the
  abort was processed. The reason is persisted with the pending redaction, so it
  survives restarts like the rest of the send queue.
  ([#6931](https://github.com/matrix-org/matrix-rust-sdk/pull/6931))
- `ThreadEventCache` gains a new method: `subscribe_to_thread_info` to subscribe
  to updates of the `ThreadInfo`. This is very similar to
  `Room::subscribe_info`.
  ([#6993](https://github.com/matrix-org/matrix-rust-sdk/pull/6993))
- Add `Client::total_unread_notifications`, returning the sum of the client-side
  computed unread notification counts across all joined rooms, counting rooms
  marked as unread by hand as one each.
  ([#7002](https://github.com/matrix-org/matrix-rust-sdk/pull/7002))
- Add `Client::send_encrypted_to_device` (behind the
  `experimental-send-custom-to-device` feature) to Olm-encrypt a custom
  to-device message and send it to a set of recipient devices.
  ([#6981](https://github.com/matrix-org/matrix-rust-sdk/pulls/6981))

### Changed

- `RoomEventCacheUpdate::AddEphemeralEvents` becomes
  `RoomEventCacheUpdate::AddReadReceipt`. It no longer contains an
  `events: Vec<Raw<AnySyncEphemeralRoomEvent>>` but a single
  `event: ReceiptEventContent`.

  In the same vein, `ThreadEventCacheUpdate` is introduced! Thus,
  `ThreadEventCache::subscribe` no longer returns a
  `Subscriber<TimelineVectorDiffs>` but a `Subscriber<ThreadEventCacheUpdate>`.
  The `TimelineVectorDiffs` can be found in
  `ThreadEventCacheUpdate::UpdateTimelineEvents`, just like its sibling type
  `RoomEventCacheUpdate`.
  ([#6038](https://github.com/matrix-org/matrix-rust-sdk/pull/6038))
- The thread cache, aka `ThreadEventCache`, has been extracted from the room
  cache, aka `RoomEventCache`. To get a thread cache, please use the
  `EventCache::thread()` method.

  The `RoomEventCache::thread_pagination` and `subscribe_to_thread` methods have
  been removed.

  Before:

  ```rust
  let room_cache = event_cache.for_room(room_id).await?;
  let thread_pagination = room_cache.thread_pagination(thread_id).await?;
  let thread_subscriber = room_cache.subscribe_to_thread(thread_id)?;
  ```

  After:

  ```rust
  let thread_cache = event_cache.thread(room_id, thread_id).await?;
  let thread_pagination = thread_cache.pagination(); // no async, no error!
  let thread_subscriber = thread_cache.subscribe().await?;
  ```

  Also, the `EventCache::for_room` method has been renamed `room`.
  ([#6517](https://github.com/matrix-org/matrix-rust-sdk/pull/6517))
- The pinned-events cache, aka `PinnedEventsCache`, has been extracted from the
  room cache, aka `RoomEventCache`. To get a pinned-events cache, please use the
  `EventCache::pinned_events()` method.

  The `RoomEventCache::subscribe_to_pinned_events` method have been removed and
  replaced by `PinnedEventsCache::subscribe`.

  Before:

  ```rust
  let room_cache = event_cache.room(room_id).await?;
  let pinned_events_subscriber = room_cache.subscribe_to_pinned_events()?;
  ```

  After:

  ```rust
  let pinned_events_cache = event_cache.pinned_events(room_id).await?;
  let pinned_events_subscriber = pinned_events_cache.subscribe().await?;
  ``` ([#6568](https://github.com/matrix-org/matrix-rust-sdk/pull/6568))
- The event-focused cache, aka `EventFocusedCache`, has been extracted from the
  room cache, aka `RoomEventCache`. To get an event-focused cache, please use
  the `EventCache::event_focused()` method.

  The `RoomEventCache::get_or_create_event_focused_cache` and
  `get_event_focused_cache` methods have been removed.

  Before:

  ```rust
  let room_cache = event_cache.for_room(room_id).await?;
  let event_focused_cache = room_cache.get_or_create_event_focused_cache(thread_mode, number_of_initial_events).await?;
  ```

  After:

  ```rust
  let event_focused_cache = event_cache.event_focused(room_id, event_id, thread_mode, number_of_initial_events).await?;
  ``` ([#6603](https://github.com/matrix-org/matrix-rust-sdk/pull/6603))
- The `EventCacheStore::clear_all_linked_chunks` trait method has been renamed
  `clear_all_events` to express its intent better.
  ([#6629](https://github.com/matrix-org/matrix-rust-sdk/pull/6629))
- [**breaking**] The message search helpers now expose their results as
  `Stream`s of pages instead of bespoke iterators. `Room::search_messages`
  returns a stream of pages of `(score, event_id)` pairs (use the new
  `Room::search_messages_events` for full `TimelineEvent`s), and
  `GlobalSearchBuilder::build`/`build_events` replace the removed
  `RoomSearchIterator`/`GlobalSearchIterator` types.
  ([#6645](https://github.com/matrix-org/matrix-rust-sdk/pull/6645))
- Put `ClientInner::MediaFetcher` behind a `RwLock` so it can be replaced at any
  time from any thread, without having a mutable `ClientInner` reference around.
  ([#6689](https://github.com/matrix-org/matrix-rust-sdk/pull/6689))
- The `event_cache::RoomEventCacheSubscriber` type has been renamed to
  `event_cache::Subscriber<RoomEventCacheUpdate>`. The type has been made
  generic to be reused by `ThreadEventCache`. The behaviour is exactly the same
  as it keeps `Deref` and `DerefMut` to `tokio::sync::mpsc::Receiver`.
  ([#6690](https://github.com/matrix-org/matrix-rust-sdk/pull/6690))
- Index media, stickers, polls and more message types. Move message parsing
  responsibility outside the search crate and into the main SDK one.
  ([#6710](https://github.com/matrix-org/matrix-rust-sdk/pull/6710))
- [**breaking**] `GrantLoginProgress::WaitingForAuth` now has a
  `continuation_sender: ContinuationMessageSender` field. Applications must call
  `continuation_sender.confirm()` once the verification URI has been opened in
  the browser and the application is ready to proceed, or
  `continuation_sender.cancel()` to abort; previously it proceeded automatically
  as soon as this state was reached. This lets applications that suspend or
  navigate away while the verification URI is open to resume the process
  explicitly.

  [**breaking**] `qrcode::CheckCodeSenderError` has been renamed to
  `qrcode::SenderError`, since it is now shared with
  `ContinuationMessageSender`.
  ([#6711](https://github.com/matrix-org/matrix-rust-sdk/pull/6711))
- [**breaking**] `RoomPreview::heroes` is now `Option<Vec<RoomHeroWithProfile>>`
  instead of `Option<Vec<RoomHero>>`, exposing each hero's status and call
  fields from their global profile. These fields are only populated when syncing
  via sliding sync with the profiles extension enabled.
  ([#6733](https://github.com/matrix-org/matrix-rust-sdk/pull/6733))
- Methods that delete key backup versions, such as resetting your cryptographic
  identity now iteratively delete all server-side key backup versions.
  ([#6744](https://github.com/matrix-org/matrix-rust-sdk/pull/6744))
- [**breaking**] `QRCodeGrantLoginError::UnexpectedMessage`'s `received` field
  type and `ClientBuildError::AutoDiscovery`'s inner type are now `Box`ed to
  reduce the error enums' sizes.
  ([#6763](https://github.com/matrix-org/matrix-rust-sdk/pull/6763))
- To-device messages forwarded to widgets now include the MSC3819 `encrypted`
  boolean in their `data`, indicating whether the original to-device message was
  received encrypted.
  ([MSC3819](https://github.com/matrix-org/matrix-spec-proposals/pull/3819))
  ([#6795](https://github.com/matrix-org/matrix-rust-sdk/pull/6795))
- **breaking** The check code in the QR code auth is now represented as an `u8`
  directly instead of the `CheckCode` struct.
  ([#6819](https://github.com/matrix-org/matrix-rust-sdk/pull/6819))
- Subscribing to an already subscribed room now refreshes its settings, e.g. its
  `timeline_limit`, instead of silently keeping the previous ones.
  ([#6828](https://github.com/matrix-org/matrix-rust-sdk/pull/6828))
- [**breaking**] Background back-pagination is now driven by the shared
  `BackPaginationQueue` instead of a per-room credit system.
  ([#6838](https://github.com/matrix-org/matrix-rust-sdk/pull/6838))
- The latest event of a room is now computed with automatic back-pagination:
  when no suitable candidate is in memory, the room's history is back-paginated
  until a candidate is found or the start of the timeline is reached. Requires
  `ClientBuilder::with_enable_automatic_back_pagination(true)`.
  ([#6840](https://github.com/matrix-org/matrix-rust-sdk/pull/6840))
- The send queue now sends requests strictly in the order they were queued, in
  a given room: a request that failed with an unrecoverable error (and got
  marked as wedged) blocks all the subsequent requests in the same room from
  being sent, until it's either retried with `SendHandle::unwedge()` or removed
  with `SendHandle::abort()`. Previously, a wedged request was skipped over,
  causing later messages to be sent before it, i.e. out of order.
  - A failed media upload's send error is now reflected on the media event's
    local echo returned by `RoomSendQueue::subscribe()`, instead of the echo
    claiming the media is still being sent.
  - An HTTP 520 status code (a non-standard "unknown server error", returned by
    Cloudflare and other reverse proxies) is now considered a transient error
    again, like the other 5xx status codes: requests failing with it will be
    retried, and the send queue treats it as a recoverable error (keeping the
    failed request in the queue) instead of wedging the request.

  ([#6843](https://github.com/matrix-org/matrix-rust-sdk/pull/6843))
- Widget's `get_rtc_transports` action is now using the
  `Client::discover_rtc_transports` API that checks the new authenticated
  `GET /_matrix/client/v1/rtc/transports` API, and falls back to the
  `.well-known/matrix/client` lookup if allowed by the client. Previously it was
  never falling back to the well-known lookup.
  ([#6845](https://github.com/matrix-org/matrix-rust-sdk/pull/6845))
- Fix the `[patch]` declaration of the Ruma forked repo, which was not working.
  Also remove not working patches for `tracing` crates, and bump them to their
  latest versions.
  ([#6874](https://github.com/matrix-org/matrix-rust-sdk/pull/6874))
- The room subscription methods of `SlidingSync` are renamed after what they do
  to the set of subscriptions: `subscribe_to_rooms` becomes
  `add_room_subscriptions`, `unsubscribe_to_rooms` becomes
  `remove_room_subscriptions`, `resubscribe_to_rooms` becomes
  `set_room_subscriptions`, and `clear_and_subscribe_to_rooms` becomes
  `reset_and_add_room_subscriptions`.
  ([#6927](https://github.com/matrix-org/matrix-rust-sdk/pull/6927))
- `Account` automatically updates the local copy of the user's global profile
  after updating (to act as a local echo). Requires support for global profile
  syncing. ([#6984](https://github.com/matrix-org/matrix-rust-sdk/pull/6984))
- Fix flakiness in the cross-process store lock tests. Dropping a guard does not
  release the lock at once: the lease-renewal task publishes the release on its
  next tick. The tests now acquire with `spin_lock_store`, which retries with a
  backoff, instead of a single attempt after a fixed sleep. Each run also gets
  its own temporary directory for the sqlite database, instead of a predictable
  shared path under the system temporary directory that carried state into the
  next run. ([#6899](https://github.com/matrix-org/matrix-rust-sdk/pull/6899))

### Fixed

- The `ThreadSummary` of a `ThreadEventCache` is computed by using the
  `latest_events` internal API, making it understand more events and delivering
  a more accurate result. This is still not perfect and complete but at least
  it's one step in the right direction!
  ([#6517](https://github.com/matrix-org/matrix-rust-sdk/pull/6517))
- Resolve the room alias to a room id before evaluating pre-join info. This
  resolves the asymmetry when using `join_room_by_id_or_alias`, ensuring
  possibly crucial invite handling is handled correctly.
  ([#6618](https://github.com/matrix-org/matrix-rust-sdk/pull/6618))
- The Event Cache has now a unique state for all the caches for all the rooms.
  It fixes numerous bugs but the most notable one is: when a cache has to be
  reloaded because its state has been invalidated, **all** the other caches are
  now reloaded at the same time. Previously, the invalidation was correctly
  detected, then a single cache was reloaded, and the invalidation was marked as
  done, thus the other caches couldn't detect it and reload accordingly. It was
  creating an inconsistency in the data.
  ([#6629](https://github.com/matrix-org/matrix-rust-sdk/pull/6629))
- Prevent deadlocks when waking up the thread subscription catch-up task.
  ([#6667](https://github.com/matrix-org/matrix-rust-sdk/pull/6667))
- Ensure a `VectorDiff` is not emitted to subscribers when an event cache is
  shrunk because no subscribers is listening to it. If there is no subscribers,
  it's useless to send it anyway, and if in the future, a race happens and a
  subscriber exists, it must not receive this diff.

  At the same time, the way the subscribers are tracked and counted have been
  revisited to use less space in memory and use less atomic operations.
  ([#6684](https://github.com/matrix-org/matrix-rust-sdk/pull/6684))
- It is now possible to prevent `matrix-sdk` from pulling in `aws-lc-rs` as a
  transitive dependency by deactivating the newly introduced `rustls-aws-lc-rs`
  default feature. This is a breaking change for downstream users relying on
  `matrix-sdk` without default features, who now have to explicitly enable
  `rustls-aws-lc-rs` or register a rustls provider explicitly.
  ([#6705](https://github.com/matrix-org/matrix-rust-sdk/pull/6705))
- `CrossSigningResetHandle::auth` now uses the common timeout helper (from
  `matrix-sdk-base`) instead of `tokio::time` directly.
  ([#6719](https://github.com/matrix-org/matrix-rust-sdk/pull/6719))
- Export SupportedPathBuilder and SupportedAuthScheme Client::send uses these in
  it's trait bounds, but because they were private it wasn't possible to write
  dependent code that is generic over request types.
  ([#6734](https://github.com/matrix-org/matrix-rust-sdk/pull/6734))
- Replace `tokio::time::sleep` with `matrix_sdk_common::sleep::sleep` to ensure
  QRCode auth compiles to WebAssembly.
  ([#6743](https://github.com/matrix-org/matrix-rust-sdk/pull/6743))
- `EventCache::clear_all_rooms` no longer recreates an empty `LinkedChunk` per
  cache (`RoomEventCache`, `ThreadEventCache` etc.). The `LinkedChunk`'s first
  chunk being now created lazily, it ensures `clear_all_rooms` can be used to
  clear _or_ to forget data.
  ([#6752](https://github.com/matrix-org/matrix-rust-sdk/pull/6752))
- The correct semantics for one-time key counts are now used when sync v2 is
  being used. This bug could have previously led to no one-time keys being
  uploaded to the homeserver.
  ([#6780](https://github.com/matrix-org/matrix-rust-sdk/pull/6780))
- `SlidingSync::set_room_subscriptions` now cancels in-flight requests whenever
  the set of room subscriptions changes. It used to do so only when a
  subscription was added and another one was removed in the same call, so a
  first-time subscription or a singular removal was not sent until the current
  long poll expired, up to 30s later.
  ([#6828](https://github.com/matrix-org/matrix-rust-sdk/pull/6828))
- The `LatestEventValue` of a room is no longer left unchanged when it moves
  between local states, e.g. when a second local event is queued, when the send
  queue wedges (`LocalIsSending` to `LocalCannotBeSent`), or when a send is
  retried. These values have no event ID, and were incorrectly considered equal
  to each other.
  ([#6836](https://github.com/matrix-org/matrix-rust-sdk/pull/6836))
- Fix homeserver switching during QR code login when using rendezvous servers
  that advertise a valid `.well-known` configuration.
  ([#6846](https://github.com/matrix-org/matrix-rust-sdk/pull/6846))
- The window in which an app can be signed out by another process rotating the
  OAuth 2.0 refresh token has been narrowed. The refresh now fetches the
  authorization server metadata before it reads the token, so a rotation during
  that request no longer makes the app send a stale token. Being suspended
  during the token exchange can still produce a sign-out.
  ([#6860](https://github.com/matrix-org/matrix-rust-sdk/pull/6860))
- A rare deadlock has been fixed in
  `event_cache::caches::aggregator::aggregate_timeline_for_threads`.

  When aggregating the timeline for each thread, we are doing look ups in the
  room cache, and in the thread caches. Every time we do a look up with
  `find_event`, we are acquiring a read lock over the state. Because look up in
  the room cache can happen frequently, we were acquiring a read lock over the
  state for the room cache for the entire lifetime of the
  `aggregate_timeline_for_threads` function. However, in some situations, it
  could lead to a deadlock.

  Imagine task T1 is running `handle_joined_room_update` (which runs
  `aggregate_timeline_for_threads`): a read lock over the room state is acquired
  (L1), and the read lock over a thread state must be acquired for another look
  up (L2). Before L2 is acquired, task T2 is running a different part of the
  code, like a pagination, and waits to acquire a write lock (L3). It waits
  because L1 is still alive and L3 needs an exclusive access. Now, L2 enters the
  game and cannot be acquired because L3 is waiting. So we have:

  - L1 is acquired but not released,
  - L1 is waiting on L3 to release itself,
  - L2 is waiting on L1,
  - L3 is waiting on L2.

  This is a deadlock.

  The fix consists of acquiring a read lock over (all) the states once, to then
  project the read lock guard to the room and to each thread. This way, L1 is
  now a combination of L1 and L3. L2 will always wait on L1 to be released.

  ([#6869](https://github.com/matrix-org/matrix-rust-sdk/pull/6869))
- `Media::get_media_content` now deterministically returns the content of a
  local media (i.e. a media sent by the user not yet received from the server).
  ([#6896](https://github.com/matrix-org/matrix-rust-sdk/pull/6896))
- `SlidingSync::reset_and_add_room_subscriptions` now cancels the in-flight
  request when it removes the last subscriptions. Called with an empty list of
  rooms, it used to clear the subscriptions without cancelling the request, so
  the server kept sending the rooms until the current long poll expired, up to
  30s later. ([#6932](https://github.com/matrix-org/matrix-rust-sdk/pull/6932))
- When a sync contained more than one read receipts, only the first one was
  taken into account. Multiple problems arose from this, e.g. (i) perhaps the
  first selected receipt is not the correct one (`RoomEventCache` only cares
  about the `Main` or `Unthreaded` for example, and should ignore the `Thread`
  ones), (ii) or more simply the other read receipts were totally ignored! This
  is now fixed: ephemeral events are triaged similarly to timeline events,
  inside `event_cache::aggregator`.
  ([#6938](https://github.com/matrix-org/matrix-rust-sdk/pull/6938))
- Deduplicate thread-subscription catch-up tokens to prevent duplicate catch-up
  requests. ([#6955](https://github.com/matrix-org/matrix-rust-sdk/pull/6955))
- Fix unpinning an event not updating the pinned events timeline through
  `pinned_event_listener_task`.

  Adding a pinned event updated the list, clearing it also did, but removing one
  or several items from it, as long as it wasn't empty, didn't.
  ([#6991](https://github.com/matrix-org/matrix-rust-sdk/pull/6991))
- Local medias (as in attachments pending in the send queue) are always cached
  with `MediaFormat::File`, be it the file itself or its thumbnail, so
  requesting one with `MediaFormat::Thumbnail` was failing since the format
  started being taken into account.
  ([#6996](https://github.com/matrix-org/matrix-rust-sdk/pull/6996))
- Restore checksums for UniFFI functions.

  They were removed to work around an issue where the checksums were incorrectly
  computed first for some 32bit ARM devices and then for some 64bit ones. That
  issue is now fixed so we should restore the checksums.
  ([#7046](https://github.com/matrix-org/matrix-rust-sdk/pull/7046))

## [0.18.0](https://github.com/matrix-org/matrix-rust-sdk/tree/0.18.0) - 2026-06-02

### Added

- Add `Client::tile_server` and a `TileServerInfo` struct to expose the
  homeserver-advertised map tile server (`tile_server` field of the matrix
  client well-known,
  [MSC3488](https://github.com/matrix-org/matrix-spec-proposals/pull/3488)).
  Returns `None` when the homeserver hasn't advertised one or the well-known is
  unavailable.
  ([#6610](https://github.com/matrix-org/matrix-rust-sdk/pull/6610))

### Changed

- [**breaking**] `RumaApiError` is now a type alias for `UiaaResponse`, because
  they have similar variants containing the same data. The `ClientApi` variant
  is now `MatrixError`, and the `Uiaa` variant is `AuthResponse`.
  ([#6574](https://github.com/matrix-org/matrix-rust-sdk/pull/6574))
- [**breaking**] `Pusher::set` now takes an `append: bool` parameter, forwarded
  to the homeserver on `POST /_matrix/client/v3/pushers/set`. Pass `true` to
  keep an existing pusher with the same `app_id` and `pushkey` registered for
  other users (e.g. multi-profile clients on a single device); pass `false` to
  preserve the previous default behaviour.
  ([#6600](https://github.com/matrix-org/matrix-rust-sdk/pull/6600))

### Fixed

- Upgrade Ruma to 0.16.0, fixing a deserialization issue for
  `m.key.verification.accept` events.
  ([#6628](https://github.com/matrix-org/matrix-rust-sdk/pull/6628))
- A cyclic reference of `Client` has been detected in
  `ThreadSubscriptionCatchup`, preventing `Client` to drop correctly. This is
  now fixed, removing a memory leak about `Client`.
  ([#6594](https://github.com/matrix-org/matrix-rust-sdk/pull/6594))
- Fix a panic due to non-deterministic sorting of pinned events.
  ([#6595](https://github.com/matrix-org/matrix-rust-sdk/pull/6595))

## [0.17.0] - 2026-05-08

### Security fixes

- Reject invalid edits as candidates for the latest event.
  ([#6454](https://github.com/matrix-org/matrix-rust-sdk/pull/6454), Moderate,
  [CVE-2026-45057](https://www.cve.org/CVERecord?id=CVE-2026-45057),
  [GHSA-h97m-27fx-42rx](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-h97m-27fx-42rx))

### Features

- [**breaking**] `Room::is_dm` was renamed to `Room::compute_is_dm` to match its
  behavior, since it'll now compute and cache the result. A new _synchronous_
  `Room::is_dm` function was added which centralizes the logic of checking if
  something is a DM based on that cached value and the provided
  `DmRoomDefinition`. `Room::sync_members` will also now compute active service
  members. ([#6537](https://github.com/matrix-org/matrix-rust-sdk/pull/6537))
- [**breaking**] Enforce atomic and synchronized updates to `RoomInfo`. Requires
  `StateStore::save_changes` to acquire state store lock and replaces
  `Room::set_room_info` with an atomic version, `Room::update_room_info`, which
  is also synchronized by the state store lock.
  ([#6478](https://github.com/matrix-org/matrix-rust-sdk/pull/6478))
- Added `beacon` and `beacon_info` fields to `RoomPowerLevelChanges`, allowing
  callers to read and update the power levels required to send beacon (live
  location) message events and beacon info state events respectively.
  ([#6540](https://github.com/matrix-org/matrix-rust-sdk/pull/6540))
- Added `DmRoomDefinition` as a parameter of `ClientBuilder` so we can specify
  it when creating a Client. Also added a `Room::is_dm` method and added some
  logic to use the new DM definitions in `Client::get_dm_rooms` and when using
  message search.
  ([#6490](https://github.com/matrix-org/matrix-rust-sdk/pull/6490))
- Sharing encrypted history on room invite, per
  [MSC4268](https://github.com/matrix-org/matrix-spec-proposals/pull/4268) is
  now enabled by default (though can still be disabled via
  `ClientBuilder::with_enable_share_history_on_invite`).
  ([#6497](https://github.com/matrix-org/matrix-rust-sdk/pull/6497))
- Add `Client::get_dm_rooms` function to get an iterator with the DMs for the
  provided user id.
  ([#6487](https://github.com/matrix-org/matrix-rust-sdk/pull/6487))
- Support the stable `m.key_backup` prefix for MSC4287: Sharing key backup
  preference between clients.
  ([#6410](https://github.com/matrix-org/matrix-rust-sdk/pull/6410))
- Add new high-level search helpers in `matrix_sdk_ui::search` to perform
  searches for messages in a room or across all rooms.
  ([#6394](https://github.com/matrix-org/matrix-rust-sdk/pull/6394))
- Latest Event does not emit an update when it computes the same value as the
  previous Latest Event.
  ([#6396](https://github.com/matrix-org/matrix-rust-sdk/pull/6396))
- Add support for pushing the backup key to other clients, and receiving a
  pushed backup key from other clients
  ([MSC4385](https://github.com/matrix-org/matrix-spec-proposals/pull/4385)),
  gated behind the `experimental-push-secrets` feature.
  ([#6432](https://github.com/matrix-org/matrix-rust-sdk/pull/6432))
- Add `room_versions()` & `account_moderation()` to `HomeserverCapabilities`.
  ([#6413](https://github.com/matrix-org/matrix-rust-sdk/pull/6413))
- Enable sending redaction events through the send queue via
  `RoomSendQueue::redact`. This includes local echoes for redaction events
  through the new `LocalEchoContent::Redaction` variant.
  ([#6250](https://github.com/matrix-org/matrix-rust-sdk/pull/6250))
- [**breaking**] Remove support for `native-tls` and remove all feature
  flags for selecting TLS backend, as `rustls` is the now the only supported
  TLS backend.
  ([#6409](https://github.com/matrix-org/matrix-rust-sdk/pull/6409))
- [**breaking**] Added `HomeserverCapabilities` and
  `Client::homeserver_capabilities()` to get the capabilities of the homeserver.
  This replaces `Client::get_capabilities()`.
  ([#6371](https://github.com/matrix-org/matrix-rust-sdk/pull/6371))
- [**breaking**] `matrix_sdk::error::Error` has a new variant `Timeout` which
  occurs when a cross-signing reset does not succeed after some period of time.
  ([#6325](https://github.com/matrix-org/matrix-rust-sdk/pull/6325))
- The `beacon_info` start event
  ([MSC3672](https://github.com/matrix-org/matrix-spec-proposals/pull/3672)) is
  now included when computing the latest event for a room, so live location
  sharing sessions can be surfaced as a room's most recent activity.
  ([#6295](https://github.com/matrix-org/matrix-rust-sdk/pull/6295))
- [**breaking**] The `EventCacheError` is now `Clone`able, which implied marking
  a few other error types as `Clone`able, and wrapping a few other error
  variants with `Arc`.
  ([#6305](https://github.com/matrix-org/matrix-rust-sdk/pull/6305))
- [**breaking**]: The unread count computation has now moved from the sliding
  sync processing, to the event cache. As a result, it is necessary to enable
  the event cache if you want to keep a precise unread counts, using
  `Client::event_cache().subscribe()`. The unread counts will now also be
  available even if you used a previous version of sync (v2), as long as you've
  enabled the event cache beforehand.
  ([#6253](https://github.com/matrix-org/matrix-rust-sdk/pull/6253))
- [**breaking**] `room::reply::Event` has a new field `add_mentions` which is
  passed forward in `room::reply::make_reply_event`.
  ([#6270](https://github.com/matrix-org/matrix-rust-sdk/pull/6270))
- Add `Recovery::recover_and_fix_backup` to automatically fix key storage backup
  if the private backup decryption key is missing, invalid or inconsistent with
  the public key.
  ([#6252](https://github.com/matrix-org/matrix-rust-sdk/pull/6252))
- Attempt to import stored room key bundles for rooms awaiting bundles at
  client startup.
  ([#6215](https://github.com/matrix-org/matrix-rust-sdk/pull/6215))
- Add `OAuth::cached_server_metadata()` that caches the authorization server
  metadata for a while.
  ([#6217](https://github.com/matrix-org/matrix-rust-sdk/pull/6217))
- Add `QRCodeGrantLoginError::SecureChannel` for secure channel errors
  ([#6141](https://github.com/matrix-org/matrix-rust-sdk/pull/6141)
- Add `QRCodeGrantLoginError::UnexpectedMessage` for protocol message errors
  ([#6141](https://github.com/matrix-org/matrix-rust-sdk/pull/6141)
- Add `QRCodeGrantLoginError::LoginFailure` for login failure errors received
  from the other device
  ([#6141](https://github.com/matrix-org/matrix-rust-sdk/pull/6141)
- Add `QRCodeGrantLoginError::DeviceNotFound` for when the requested device was
  not returned by the homeserver
  ([#6141](https://github.com/matrix-org/matrix-rust-sdk/pull/6141)
- Add `Client::subscribe_to_duplicate_key_upload_errors` for listening to
  duplicate key upload errors from `/keys/upload`.
  ([#6135](https://github.com/matrix-org/matrix-rust-sdk/pull/6135/))
- Add `Room::pin_event` and `Room::unpin_event`, which allow pinning and
  unpinning events from a room. These were extracted from the `matrix_sdk_ui`
  crate, with no changes in functionality.
  ([#6106](https://github.com/matrix-org/matrix-rust-sdk/pull/6106))
- `LatestEventValue::RemoteInvite` is added to handle a Latest Event for invite
  room. ([#6056](https://github.com/matrix-org/matrix-rust-sdk/pull/6056))
- Add `Room::set_own_member_display_name` to set the current user's display name
  within only the one single room (can be used for /myroomnick functionality).
  [#5981](https://github.com/matrix-org/matrix-rust-sdk/pull/5981)
- Sending `MessageLike` and `RawMessageLike` events through a `Room` now returns
  the used `EncryptionInfo`, if any.
  ([#5936](https://github.com/matrix-org/matrix-rust-sdk/pull/5936))
- [**breaking**]: The new Latest Event API replaces the old API. All the
  `new_` prefixes have been removed, thus `Room::new_latest_event` becomes
  and overwrites the `Room::latest_event` value. The new Latest Event values
  stored in `RoomInfo` are also erased once during the first update of the
  SDK. The new values will be re-calculated. The following types or functions
  are removed: `PossibleLatestEvent`, `is_suitable_for_latest_event`, and
  `LatestEvent` (replaced by `LatestEventValue`). See the documentation of
  `matrix_sdk::latest_event` to learn about the new API.
  ([#5624](https://github.com/matrix-org/matrix-rust-sdk/pull/5624/))
- Expose a new method `RoomEventCache::find_event_relations` for loading
  events relating to a specific event ID from the cache.
  ([#5930](https://github.com/matrix-org/matrix-rust-sdk/pull/5930/))
- Replace in-memory stores with IndexedDB implementations when initializing
  `Client` with `BuilderStoreConfig::IndexedDb`.
  ([#5946](https://github.com/matrix-org/matrix-rust-sdk/pull/5946))
- Call: Add support for the new Intents for voice only calls
  `Intent.StartCallDmVoice` and `Intent.JoinExistingDmVoice`.
  ([#6003](https://github.com/matrix-org/matrix-rust-sdk/pull/6003))
- Add `SlidingSync::unsubscribe_to_rooms` and
  `SlidingSync::clear_and_subscribe_to_rooms`.
  ([#6012](https://github.com/matrix-org/matrix-rust-sdk/pull/6012))
- [**breaking**] Sliding Sync has a new `PollTimeout` type, used by
  `SlidingSyncBuilder::requires_timeout`.
  ([#6005](https://github.com/matrix-org/matrix-rust-sdk/pull/6005))
- Inviting a user to a room with `Client::enable_share_history_on_invite` set
  to true will now trigger a download of all historical keys for the room in
  question from the client's key backup.
  ([#6017](https://github.com/matrix-org/matrix-rust-sdk/pull/6017))
- Add widget partial support for MSC4039. Allows widgets to download
  non-encrypted files from the content repository (like avatars).
  ([#6354](https://github.com/matrix-org/matrix-rust-sdk/pull/6354))

### Breaking changes

- [**breaking**] `LiveLocationShares` has been renamed to
  `LiveLocationsObserver` and `Room::live_location_shares` to
  `Room::live_locations_observer`.
  ([#6446](https://github.com/matrix-org/matrix-rust-sdk/pull/6446))

- `Room::observe_live_location_shares` has been replaced by
  `Room::live_locations_observer`. The new API returns a `LiveLocationsObserver`
  struct with a `subscribe()` method that provides an initial snapshot
  (`Vector<LiveLocationShare>`) and a batched stream of `VectorDiff` updates,
  instead of emitting individual `LiveLocationShare` items as beacon events
  arrive. The initial snapshot is loaded from the event cache on creation,
  includes the own user's shares (previously excluded), and properly handles
  share start/stop by listening to beacon_info state events.
  ([#6385](https://github.com/matrix-org/matrix-rust-sdk/pull/6385))

### Bugfix

- Add the `session` key in `OAuthCrossSigningResetInfo`, allowing to provide
  `AuthData::OAuth` in `CrossSigningResetHandle::auth()`, to match the behavior
  described in the Matrix spec.
  ([#6525](https://github.com/matrix-org/matrix-rust-sdk/pull/6525))
- When threads are enabled, a focused event timeline is used and the focused
  event is not part of a thread, hide other threaded events by default like it
  happens on the live focus timeline.
  ([#6519](https://github.com/matrix-org/matrix-rust-sdk/pull/6519))
- Add a recursion limit attribute that raises it from the default value of 128
  to 256. ([#6489](https://github.com/matrix-org/matrix-rust-sdk/pull/6489))
- Fix an infinite loop when loading pinned events from the storage.
  ([#6453](https://github.com/matrix-org/matrix-rust-sdk/pull/6453))
- `beacon_info` stop events (`live: false`,
  [MSC3672](https://github.com/matrix-org/matrix-spec-proposals/pull/3672)) are
  now also eligible as the latest event for a room, preventing the live location
  sharing item from disappearing from the room list summary once the session
  ends. ([#6373](https://github.com/matrix-org/matrix-rust-sdk/pull/6373))
- Android: add back custom certificates and disabling SSL verification options
  in `ClientBuilder` using the previous `webkpi` verifier instead of platform
  verifier, otherwise these features will fail.
  ([#6328](https://github.com/matrix-org/matrix-rust-sdk/pull/6328))
- Room keys are now rotated whenever the client receives an `m.room.member`
  event not belonging to the current user with non-`join` membership in order to
  prevent
  [MSC4268](https://github.com/matrix-org/matrix-spec-proposals/pull/4268) from
  leaking room keys in an unintuitive manner.
  ([#6292](https://github.com/matrix-org/matrix-rust-sdk/pull/6292))
  ([#6457](https://github.com/matrix-org/matrix-rust-sdk/pull/6457))
- Only share historic room keys on invite if the current room history is shared.
  ([#6275](https://github.com/matrix-org/matrix-rust-sdk/pull/6275))
- The event cache's thread subscriptions background task won't enable if the
  server doesn't advertise support for the experimental thread subscription
  feature. In the past, this would result in sending spurious requests that
  aren't supported by the user's homeserver.
  ([#6245](https://github.com/matrix-org/matrix-rust-sdk/pull/6245))
- Handle race between send queue update and remote echo in latest event
  computation.
  ([#6220](https://github.com/matrix-org/matrix-rust-sdk/pull/6220))
- Return `QRCodeGrantLoginError::DeviceNotFound` instead of
  `QRCodeGrantLoginError::DeviceIDAlreadyInUse` for when the new device is not
  returned by the homeserver.
  ([#6141](https://github.com/matrix-org/matrix-rust-sdk/pull/6141)
- Latest Event is correctly computed when multiple edits exist for the same
  event candidate.
  ([#6096](https://github.com/matrix-org/matrix-rust-sdk/pull/6096))
- Restrict which `m.room.member` can be a `LatestEventValue` candidate by
  relying on `MembershipChange` for more control.
  ([#6143](https://github.com/matrix-org/matrix-rust-sdk/pull/6143))
- Add manual WAL checkpoints when opening Sqlite DBs and when vacuuming them,
  since the WAL files aren't automatically shrinking.
  ([#6004](https://github.com/matrix-org/matrix-rust-sdk/pull/6004))
- Use the server name extracted from the user id in
  `Client::fetch_client_well_known` as a fallback value. Otherwise, sometimes
  the server name is not available and we can't reload the well-known contents.
  ([#5996](https://github.com/matrix-org/matrix-rust-sdk/pull/5996))
- Latest Event is lazier: a `RoomLatestEvents` can be registered even if its
  associated `RoomEventCache` isn't created yet.
  ([#5947](https://github.com/matrix-org/matrix-rust-sdk/pull/5947))
- Allow granting of QR login to a new client whose device ID is not a base64
  encoded Curve25519 public key.
  ([#5940](https://github.com/matrix-org/matrix-rust-sdk/pull/5940))
- Remove an unwrap in `SlidingSync::send_sync_request` when an asynchronous task
  panics or is canceled.
  ([#6316](https://github.com/matrix-org/matrix-rust-sdk/pull/6316))

### Refactor

- [**breaking**] Upgrade Ruma to 0.15.1.
  ([#6503](https://github.com/matrix-org/matrix-rust-sdk/pull/6503))
- Revert back to determining lock dirtiness in
  `Encryption::{spin_lock_store, try_lock_once_store}` through logic defined in
  `OlmMachine`, rather than `CrossProcessLock`.
  ([#6496](https://github.com/matrix-org/matrix-rust-sdk/pull/6496))
- [**breaking**] Update `Encryption::{spin_lock_store, try_lock_once_store}` so
  that lock dirtiness is determined entirely by `CrossProcessLock`, rather than
  logic defined by `OlmMachine`. Also enforce that lock generation is opaque by
  removing `CrossProcessLockStoreGuardWithGeneration`.
  ([#6326](https://github.com/matrix-org/matrix-rust-sdk/pull/6326))
- [**breaking**] The `EventCache` now owns pagination tasks, and will run them
  to completion, even if a manual caller stopped polling the called future.
  ([#6304](https://github.com/matrix-org/matrix-rust-sdk/pull/6304))
- [**breaking**] `RoomEventCache::thread_pagination` is now async and fallible.
  ([#6280](https://github.com/matrix-org/matrix-rust-sdk/pull/6280))
- [**breaking**] The `UrlOrQuery` enum was moved from the
  `authentication::oauth` module to the `utils` module. It can also be converted
  from a `QueryString`.
  ([#6224](https://github.com/matrix-org/matrix-rust-sdk/pull/6224))
- [**breaking**] `MatrixAuth::login_with_sso_callback()` takes a `UrlOrQuery`
  instead of a `Url`, to make it more convenient to use with
  `LocalServerBuilder` / `LocalServerRedirectHandle`.
  ([#6224](https://github.com/matrix-org/matrix-rust-sdk/pull/6224))
- [**breaking**] `Room::report_content()` no longer takes a `score` argument,
  because it was removed from the Matrix specification. The
  `ReportedContentScore` type was removed too.
  ([#6256](https://github.com/matrix-org/matrix-rust-sdk/pull/6256))
- [**breaking**] `Client::enabled_thread_subscriptions()` is now async and
  fallible, as it will check for both static enablement of the thread
  subscription feature as well as dynamically checking that the user's
  homeserver supports it.
- [**breaking**] `SessionChange::UnknownToken` is now a tuple variant containing
  an `UnknownTokenErrorData`.
  ([#6241](https://github.com/matrix-org/matrix-rust-sdk/pull/6241))
- [**breaking**] `EventCacheError::BackPaginationError` has been renamed
  `PaginationError`.
  ([#6239](https://github.com/matrix-org/matrix-rust-sdk/pull/6239))
- [**breaking**] The functions on the `OAuth` API to access the account
  management URL and its actions were removed. The methods available on the
  `AuthorizationServerMetadata` should be used instead.
  ([#6217](https://github.com/matrix-org/matrix-rust-sdk/pull/6217))
- [**breaking**] `QRCodeGrantLoginError::UnableToCreateDevice` has been removed
  ([#6141](https://github.com/matrix-org/matrix-rust-sdk/pull/6141)
- The `RoomEventCache::paginate_thread_backwards` method is replaced by
  `RoomEventCache::thread_pagination` which returns a new `ThreadPagination`
  type, similar to `RoomPagination`.
  ([#6174](https://github.com/matrix-org/matrix-rust-sdk/pull/6174))

  Before:

  ```rust
  room_event_cache.paginate_thread_backwards(thread_id, 42).await
  ```

  After:

  ```rust
  room_event_cache.thread_pagination(thread_id).run_backwards_once(42).await
  ```

- `RoomPaginationStatus` is renamed to `PaginationStatus`.
  ([#6174](https://github.com/matrix-org/matrix-rust-sdk/pull/6174/))
- [**breaking**] Replaced `ClientBuilder::cross_process_store_locks_holder_name`
  with `ClientBuilder::cross_process_store_config` to allow specifying the
  configuration for the cross-process lock and whether it should act as a no-op
  (client used in a single process) or we should keep the previous behavior
  (client used in multiple processes).
  ([#6160](https://github.com/matrix-org/matrix-rust-sdk/pull/6160))

## [0.16.1] - 2026-05-08

- Add a recursion limit attribute that raises it from the default value of 128
  to 256. ([#6489](https://github.com/matrix-org/matrix-rust-sdk/pull/6489))
- Reject invalid edits as candidates for the latest event.
  ([#6454](https://github.com/matrix-org/matrix-rust-sdk/pull/6454))

## [0.16.0] - 2025-12-04

### Features

- Add `Client::get_store_sizes()` so to query the size of the existing stores,
  if available.
  ([#5911](https://github.com/matrix-org/matrix-rust-sdk/pull/5911))
- Add `QRCodeLoginError::NotFound` for non-existing / expired rendezvous
  sessions ([#5898](https://github.com/matrix-org/matrix-rust-sdk/pull/5898))
- Add `QRCodeGrantLoginError::NotFound` for non-existing / expired rendezvous
  sessions ([#5898](https://github.com/matrix-org/matrix-rust-sdk/pull/5898))
- Improve logging around key history bundles when joining a room.
  ([#5866](https://github.com/matrix-org/matrix-rust-sdk/pull/5866))
- Expose the power level required to modify `m.space.child` on
  `room::power_levels::RoomPowerLevelChanges`.
  ([#5857](https://github.com/matrix-org/matrix-rust-sdk/pull/5857))
- Add the `Client::server_versions_cached()` method.
  ([#5853](https://github.com/matrix-org/matrix-rust-sdk/pull/5853))
- Extend `authentication::oauth::OAuth::grant_login_with_qr_code` to support
  granting login by scanning a QR code on the existing device.
  ([#5818](https://github.com/matrix-org/matrix-rust-sdk/pull/5818))
- Add a new `RequestConfig::skip_auth()` option. This is useful to ensure that
  certain request won't ever include an authorization header.
  ([#5822](https://github.com/matrix-org/matrix-rust-sdk/pull/5822))
- Add support for extended profile fields with
  `Account::fetch_profile_field_of()`,
  `Account::fetch_profile_field_of_static()`, `Account::set_profile_field()` and
  `Account::delete_profile_field()`.
  ([#5771](https://github.com/matrix-org/matrix-rust-sdk/pull/5771))
- [**breaking**] Remove the `matrix-sdk-crypto` re-export.
  ([#5769](https://github.com/matrix-org/matrix-rust-sdk/pull/5769))
- Allow `Client::get_dm_room()` to be called without the `e2e-encryption` crate
  feature. ([#5787](https://github.com/matrix-org/matrix-rust-sdk/pull/5787))
- [**breaking**] Add
  `encryption::secret_storage::SecretStorageError::ImportError` to indicate an
  error that occurred when importing a secret from secret storage.
  ([#5647](https://github.com/matrix-org/matrix-rust-sdk/pull/5647))
- [**breaking**] Add
  `authentication::oauth::qrcode::login::LoginProgress::SyncingSecrets` to
  indicate that secrets are being synced between the two devices.
  ([#5760](https://github.com/matrix-org/matrix-rust-sdk/pull/5760))
- Add `authentication::oauth::OAuth::grant_login_with_qr_code` to reciprocate a
  login by generating a QR code on the existing device.
  ([#5801](https://github.com/matrix-org/matrix-rust-sdk/pull/5801))
- [**breaking**] `OAuth::login_with_qr_code` now returns a builder that allows
  performing the flow with either the current device scanning or generating the
  QR code. Additionally, new errors `SecureChannelError::CannotReceiveCheckCode`
  and `QRCodeLoginError::ServerReset` were added.
  ([#5711](https://github.com/matrix-org/matrix-rust-sdk/pull/5711))
- [**breaking**] `ThreadedEventsLoader::new` now takes optional `tokens`
  parameter to customise where the pagination begins
  ([#5678](https://github.com/matrix-org/matrix-rust-sdk/pull/5678).
- Make `PaginationTokens` `pub`, as well as its `previous` and `next` tokens so
  they can be assigned from other files
  ([#5678](https://github.com/matrix-org/matrix-rust-sdk/pull/5678).
- Add new API to decline calls
  ([MSC4310](https://github.com/matrix-org/matrix-spec-proposals/pull/4310)):
  `Room::make_decline_call_event` and `Room::subscribe_to_call_decline_events`
  ([#5614](https://github.com/matrix-org/matrix-rust-sdk/pull/5614))
- Use `StateStore::upsert_thread_subscriptions()` to bulk process thread
  subscription updates received via the sync response or from the MSC4308
  companion endpoint.
  ([#5848](https://github.com/matrix-org/matrix-rust-sdk/pull/5848))

### Refactor

- [**breaking**]: `Client::server_vendor_info()` requires to enable the
  `federation-api` feature.
  ([#5912](https://github.com/matrix-org/matrix-rust-sdk/pull/5912))
- [**breaking**]: `Client::reset_server_info()` has been split into
  `reset_supported_versions()` and `reset_well_known()`.
  ([#5910](https://github.com/matrix-org/matrix-rust-sdk/pull/5910))
- [**breaking**]: `Client::send()` has extra bounds where
  `Request::Authentication: AuthScheme<Input<'a> = SendAccessToken<'a>>` and
  `Request::PathBuilder: SupportedPathBuilder`. This method should still work
  for any request to the Client-Server API. This allows to drop the
  `HttpError::NotClientRequest` error in favor of a compile-time error.
  ([#5781](https://github.com/matrix-org/matrix-rust-sdk/pull/5781),
  [#5789](https://github.com/matrix-org/matrix-rust-sdk/pull/5789),
  [#5815](https://github.com/matrix-org/matrix-rust-sdk/pull/5815))
- [**breaking**]: The `waveform` field was moved from `AttachmentInfo::Voice` to
  `BaseAudioInfo`, allowing to set it for any audio message. Its format also
  changed, and it is now a list of `f32` between 0 and 1.
  ([#5732](https://github.com/matrix-org/matrix-rust-sdk/pull/5732))
- [**breaking**] The `caption` and `formatted_caption` fields and methods of
  `AttachmentConfig`, `GalleryConfig` and `GalleryItemInfo` have been merged
  into a single field that uses `TextMessageEventContent`.
  ([#5733](https://github.com/matrix-org/matrix-rust-sdk/pull/5733))
- The Matrix SDK crate now uses the 2024 edition of Rust.
  ([#5677](https://github.com/matrix-org/matrix-rust-sdk/pull/5677))
- [**breaking**] Make `LoginProgress::EstablishingSecureChannel` generic in
  order to reuse it for the currently missing QR login flow.
  ([#5750](https://github.com/matrix-org/matrix-rust-sdk/pull/5750))
- [**breaking**] The `new_virtual_element_call_widget` now uses a `props` and a
  `config` parameter instead of only `props`. This splits the configuration of
  the widget into required properties ("widget_id", "parent_url"...) so the
  widget can work and optional config parameters ("skip_lobby", "header",
  "..."). The config option should in most cases only provide the `"intent"`
  property. All other config options will then be chosen by EC based on platform
  - `intent`.

  Before:

  ```rust
  new_virtual_element_call_widget(
    VirtualElementCallWidgetProperties {
      widget_id: "my_widget_id", // required property
      skip_lobby: Some(true), // optional configuration
      preload: Some(true), // optional configuration
      // ...
    }
  )
  ```

  Now:

  ```rust
  new_virtual_element_call_widget(
    VirtualElementCallWidgetProperties {
      widget_id: "my_widget_id", // required property
      // ... only required properties
    },
    VirtualElementCallWidgetConfig {
      intend: Intend.StartCallDM, // defines the default values for all other configuration
      skip_lobby: Some(false), // overwrite a specific default value
      ..VirtualElementCallWidgetConfig::default() // set all other config options to `None`. Use defaults from intent.
    }
  )
  ```

  ([#5560](https://github.com/matrix-org/matrix-rust-sdk/pull/5560))

### Bugfix

- A new local `LatestEventValue` was always created as `LocalIsSending`. It
  must be created as `LocalCannotBeSent` if a previous local `LatestEventValue`
  exists and is `LocalCannotBeSent`.
  ([#5908](https://github.com/matrix-org/matrix-rust-sdk/pull/5908))
- Switch QR login implementation from `std::time::Instant` to
  `ruma::time::Instant` which is compatible with Wasm.
  ([#5889](https://github.com/matrix-org/matrix-rust-sdk/pull/5889))

## [0.14.0] - 2025-09-04

### Features

- `Client::fetch_thread_subscriptions` implements support for the companion
  endpoint of the experimental MSC4308, allowing to fetch thread subscriptions
  for a given range, as specified by the MSC.
  ([#5590](https://github.com/matrix-org/matrix-rust-sdk/pull/5590))
- Add a `Client::joined_space_rooms` method that allows retrieving the list of
  joined spaces.
  ([#5592](https://github.com/matrix-org/matrix-rust-sdk/pull/5592))
- `Room::enable_encryption` and
  `Room::enable_encryption_with_state_event_encryption` will poll the encryption
  state for up to 3 seconds, rather than checking once after a single sync has
  completed. ([#5559](https://github.com/matrix-org/matrix-rust-sdk/pull/5559))
- Add `Room::enable_encryption_with_state` to enable E2E encryption with
  encrypted state event support, gated behind the
  `experimental-encrypted-state-events` feature.
  ([#5557](https://github.com/matrix-org/matrix-rust-sdk/pull/5557))
- Add `ignore_timeout_on_first_sync` to the `SyncSettings`, which should allow
  to have a quicker first response when using one of the `sync`,
  `sync_with_callback`, `sync_with_result_callback` or `sync_stream` methods on
  `Client`, if the response is empty.
  ([#5481](https://github.com/matrix-org/matrix-rust-sdk/pull/5481))
- The methods to use the `/v3/sync` endpoint set the `use_state_after` field,
  which means that, if the server supports it, the response will contain the
  state changes between the last sync and the end of the timeline.
  ([#5488](https://github.com/matrix-org/matrix-rust-sdk/pull/5488))
- Add experimental support for
  [MSC4306](https://github.com/matrix-org/matrix-spec-proposals/pull/4306), with
  the `Room::fetch_thread_subscription()`, `Room::subscribe_thread()` and
  `Room::unsubscribe_thread()` methods.
  ([#5439](https://github.com/matrix-org/matrix-rust-sdk/pull/5439))
- [**breaking**] `RoomMemberRole` has a new `Creator` variant, that
  differentiates room creators with infinite power levels, as introduced in room
  version 12.
  ([#5436](https://github.com/matrix-org/matrix-rust-sdk/pull/5436))
- Add `Account::fetch_account_data_static` to fetch account data from the server
  with a statically-known type, with a signature similar to
  `Account::account_data`.
  ([#5424](https://github.com/matrix-org/matrix-rust-sdk/pull/5424))
- Add support to accept historic room key bundles that arrive out of order, i.e.
  the bundle arrives after the invite has already been accepted.
  ([#5322](https://github.com/matrix-org/matrix-rust-sdk/pull/5322))
- [**breaking**] `OAuth::login` now allows requesting additional scopes for the
  authorization code grant.
  ([#5395](https://github.com/matrix-org/matrix-rust-sdk/pull/5395))

### Refactor

- [**breaking**] Upgrade ruma to 0.13.0
  ([#5623](https://github.com/matrix-org/matrix-rust-sdk/pull/5623))
- [**breaking**] `SyncSettings` token is now `SyncToken` enum type which has
  default behaviour of `SyncToken::ReusePrevious` token. This breaks
  `Client::sync_once`. For old behaviour, set the token to `SyncToken::NoToken`
  with the usual `SyncSettings::token` setter.
  ([#5522](https://github.com/matrix-org/matrix-rust-sdk/pull/5522))
- [**breaking**] Change the upload_encrypted_file and make it clone the client
  instead of owning it. The lifetime of the `UploadEncryptedFile` request
  returned by `Client::upload_encrypted_file()` only depends on the request
  lifetime now.
  ([#5470](https://github.com/matrix-org/matrix-rust-sdk/pull/5470))
- [**breaking**] Add an `IsPrefix = False` bound to the `account_data()` and
  `fetch_account_data_static()` methods of `Account`. These methods only worked
  for events where the full event type is statically-known, and this is now
  enforced at compile-time. `account_data_raw()` and `fetch_account_data()`
  respectively can be used instead for event types with a variable suffix.
  ([#5444](https://github.com/matrix-org/matrix-rust-sdk/pull/5444))
- [**breaking**] `RoomMemberRole::suggested_role_for_power_level()` and
  `RoomMemberRole::suggested_power_level()` now use `UserPowerLevel` to
  represent power levels instead of `i64` to differentiate the infinite power
  level of creators, as introduced in room version 12.
  ([#5436](https://github.com/matrix-org/matrix-rust-sdk/pull/5436))
- [**breaking**] The `reason` argument of `Room::report_room()` is now required,
  due to a clarification in the spec.
  ([#5337](https://github.com/matrix-org/matrix-rust-sdk/pull/5337))
- [**breaking**] The `join_rule` field of `RoomPreview` is now a
  `JoinRuleSummary`. It has the same variants as `SpaceRoomJoinRule` but
  contains as summary of the allow rules for the restricted variants.
  ([#5337](https://github.com/matrix-org/matrix-rust-sdk/pull/5337))
- [**breaking**] The MSRV has been bumped to Rust 1.88.
  ([#5431](https://github.com/matrix-org/matrix-rust-sdk/pull/5431))
- [**breaking**] `Room::send_call_notification` and
  `Room::send_call_notification_if_needed` have been removed, since the event
  type they send is outdated, and `Client` is not actually supposed to be able
  to join MatrixRTC sessions (yet). In practice, users of these methods probably
  already rely on another MatrixRTC implementation to participate in sessions,
  and such an implementation should be capable of sending notifications itself.
  ([#5452](https://github.com/matrix-org/matrix-rust-sdk/pull/5452))

### Bugfix

- The event handlers APIs now properly support events whose type is not fully
  statically-known. Before, those events would never trigger an event handler.
  ([#5444](https://github.com/matrix-org/matrix-rust-sdk/pull/5444))
- All HTTP requests now have a default `read_timeout` of 60s, which means
  they'll disconnect if the connection stalls.
`RequestConfig::timeout` is now optional and can be disabled on a per-request
basis. This will be done for the requests used to download media, so they don't
get cancelled after the default 30s timeout for no good reason.
([#5437](https://github.com/matrix-org/matrix-rust-sdk/pull/5437))

## [0.13.0] - 2025-07-10

### Security fixes

- Fix SQL injection vulnerability in `EventCache`
  ([d0c0100](https://github.com/matrix-org/matrix-rust-sdk/commit/d0c01006e4808db5eb96ad5c496416f284d8bd3c),
  Moderate, [CVE-2025-53549](https://www.cve.org/CVERecord?id=CVE-2025-53549),
  [GHSA-275g-g844-73jh](https://github.com/matrix-org/matrix-rust-sdk/security/advisories/GHSA-275g-g844-73jh))

### Bug fixes

- `Room.leave()` will now attempt to leave all reachable predecessors too.
  ([#5381](https://github.com/matrix-org/matrix-rust-sdk/pull/5381))
- When joining a room via `Client::join_room_by_id()`, if the client has
  `enable_share_history_on_invite` enabled, we will correctly check for received
  room key bundles. Previously this was only done when calling `Room::join`.
  ([#5043](https://github.com/matrix-org/matrix-rust-sdk/pull/5043))
- `m.room.avatar` has been added as required state for sliding sync until
  [the existing backend issue](https://github.com/element-hq/synapse/issues/18598)
causing deleted room avatars to not be flagged is fixed.
([#5293](https://github.com/matrix-org/matrix-rust-sdk/pull/5293))

### Features

- Add `Client::supported_versions()`, which returns the results of both
  `Client::server_versions()` and `Client::unstable_features()` with a single
  call. ([#5357](https://github.com/matrix-org/matrix-rust-sdk/pull/5357))
- `WidgetDriver::send_to_device` Now supports sending encrypted to-device
  messages. ([#5252](https://github.com/matrix-org/matrix-rust-sdk/pull/5252))
- `Client::add_event_handler`: Set `Option<EncryptionInfo>` in
  `EventHandlerData` for to-device messages. If the to-device message was
  encrypted, the `EncryptionInfo` will be set. If it is `None` the message was
  sent in clear.
  ([#5099](https://github.com/matrix-org/matrix-rust-sdk/pull/5099))
- `EventCache::subscribe_to_room_generic_updates` is added to subscribe to _all_
  room updates without having to subscribe to all rooms individually
  ([#5247](https://github.com/matrix-org/matrix-rust-sdk/pull/5247))
- [**breaking**] The element call widget URL configuration struct uses the new
  `header` url parameter instead of the now deprecated `hideHeader` parameter.
  This is only compatible with EC v0.13.0 or newer.
- [**breaking**] `RoomEventCacheGenericUpdate` gains a new `Clear` variant, and
  sees its `TimelineUpdated` variant being renamed to `UpdateTimeline`.
  ([#5363](https://github.com/matrix-org/matrix-rust-sdk/pull/5363/))
- [**breaking**]: The element call widget URL configuration struct uses the new
  `header` url parameter instead of the now deprecated `hideHeader` parameter.
  This is only compatible with EC v0.13.0 or newer.
- [**breaking**]: The experimental `Encryption::encrypt_and_send_raw_to_device`
  function now takes a `share_strategy` parameter, and will not send to devices
  that do not satisfy the given share strategy.
  ([#5457](https://github.com/matrix-org/matrix-rust-sdk/pull/5457/))

### Refactor

- [**breaking**]: `Client::unstable_features()` returns a
  `BTreeSet<FeatureFlag>`, containing only the features whose value was set to
  true in the response to the `/versions` endpoint.
  ([#5357](https://github.com/matrix-org/matrix-rust-sdk/pull/5357))
- [**breaking**]: The family of `Room::can_user_*` methods has been removed. The
  same functionality can be accessed using the `RoomPowerLevels::user_can_*`
  family of methods. The `RoomPowerLevels` object can be accessed using the
  `Room::power_levels()` method.
  ([#5250](https://github.com/matrix-org/matrix-rust-sdk/pull/5250/))
- `ClientServerCapabilities` has been renamed to `ClientServerInfo`. Alongside
  this, `Client::reset_server_info` is now `Client::reset_server_info` and
  `Client::fetch_server_capabilities` is now `Client::fetch_server_versions`,
  returning the server versions response directly.
  ([#5167](https://github.com/matrix-org/matrix-rust-sdk/pull/5167))
- `RoomEventCacheListener` is renamed `RoomEventCacheSubscriber`
  ([#5269](https://github.com/matrix-org/matrix-rust-sdk/pull/5269))
- `RoomPreview::join_rule` is now optional, and will be set to `None` if the
  join rule state event is missing for a given room.
  ([#5278](https://github.com/matrix-org/matrix-rust-sdk/pull/5278))

## [0.12.0] - 2025-06-10

### Features

- `Client::send_call_notification_if_needed` now returns `Result<bool>` instead
  of `Result<()>` so we can check if the event was sent.
  ([#5171](https://github.com/matrix-org/matrix-rust-sdk/pull/5171))
- Added `SendMediaUploadRequest` wrapper for `SendRequest`, which checks the
  size of the request to upload making sure it doesn't exceed the
  `m.upload.size` value that can be fetched through
  `Client::load_or_fetch_max_upload_size`.
  ([#5119](https://github.com/matrix-org/matrix-rust-sdk/pull/5119))
- Add `ClientBuilder::with_enable_share_history_on_invite` to enable
  experimental support for sharing encrypted room history on invite, per
  [MSC4268](https://github.com/matrix-org/matrix-spec-proposals/pull/4268).
  ([#5141](https://github.com/matrix-org/matrix-rust-sdk/pull/5141))
- `Room::list_threads()` is a new method to list all the threads in a room.
  ([#4973](https://github.com/matrix-org/matrix-rust-sdk/pull/4973))
- `Room::relations()` is a new method to list all the events related to another
  event ("relations"), with additional filters for relation type or relation
  type + event type.
  ([#4973](https://github.com/matrix-org/matrix-rust-sdk/pull/4973))
- The `EventCache`'s persistent storage has been enabled by default. This means
  that all the events received by sync or back-paginations will be stored, in
  memory or on disk, by default, as soon as `EventCache::subscribe()` has been
  called (which happens automatically if you're using the
  `matrix_sdk_ui::Timeline`). This offers offline access and super quick
  back-paginations (when the cache has been filled) whenever the event cache is
  enabled. It's also not possible to disable the persistent storage anymore.
  Note that by default, the event cache store uses an in-memory store, so the
  events will be lost when the process exits. To store the events on disk, you
  need to use the sqlite event cache store.
  ([#4308](https://github.com/matrix-org/matrix-rust-sdk/pull/4308))
- `Room::set_unread_flag()` now sets the stable `m.marked_unread` room account
  data, which was stabilized in Matrix 1.12. `Room::is_marked_unread()` also
  ignores the unstable `com.famedly.marked_unread` room account data if the
  stable variant is present.
  ([#5034](https://github.com/matrix-org/matrix-rust-sdk/pull/5034))
- `Encryption::encrypt_and_send_raw_to_device`: Introduced as an experimental
  method for sending custom encrypted to-device events. This feature is gated
  behind the `experimental-send-custom-to-device` flag, as it remains under
  active development and may undergo changes.
  ([4998](https://github.com/matrix-org/matrix-rust-sdk/pull/4998))
- `Room::send_single_receipt()` and `Room::send_multiple_receipts()` now also
  unset the unread flag of the room if an unthreaded read receipt is sent.
  ([#5055](https://github.com/matrix-org/matrix-rust-sdk/pull/5055))
- `Client::is_user_ignored(&UserId)` can be used to check if a user is currently
  ignored. ([#5081](https://github.com/matrix-org/matrix-rust-sdk/pull/5081))
- `RoomSendQueue::send_gallery` has been added to allow sending MSC4274-style
  media galleries via the send queue under the `unstable-msc4274` feature.
  ([#4977](https://github.com/matrix-org/matrix-rust-sdk/pull/4977))

### Bug fixes

- A invited DM room joined with `Client::join_room_by_id()` or
  `Client::join_room_by_id_or_alias()` will now be correctly marked as a DM.
  ([#5043](https://github.com/matrix-org/matrix-rust-sdk/pull/5043))
- API responses with an HTTP status code `520` won't be retried anymore, as this
  is used by some proxies (including Cloudflare) to warn that an unknown error
  has happened in the actual server.
  ([#5105](https://github.com/matrix-org/matrix-rust-sdk/pull/5105))

### Refactor

- Support for the deprecated `GET /auth_issuer` endpoint was removed in the
  `OAuth` API. Only the `GET /auth_metadata` endpoint is used now.
  ([#5302](https://github.com/matrix-org/matrix-rust-sdk/pull/5302))
- `Room::push_context()` has been renamed into
  `Room::push_condition_room_ctx()`. The newer `Room::push_context` now returns
  a `matrix_sdk::Room::PushContext`, which can be used to compute the push
  actions for any event.
  ([#4962](https://github.com/matrix-org/matrix-rust-sdk/pull/4962))
- `Room::decrypt_event()` now requires an extra `matrix_sdk::Room::PushContext`
  parameter to compute the push notifications for the decrypted event.
  ([#4962](https://github.com/matrix-org/matrix-rust-sdk/pull/4962))
- `SlidingSyncRoom` has been removed. With it, the `SlidingSync::get_room`,
  `get_all_rooms`, `get_rooms`, `get_number_of_rooms`, and
  `FrozenSlidingSync` methods and type have been removed.
  ([#5047](https://github.com/matrix-org/matrix-rust-sdk/pull/5047))
- `Room::set_unread_flag()` is now a no-op if the unread flag already has the
  wanted value.
  ([#5055](https://github.com/matrix-org/matrix-rust-sdk/pull/5055))

## [0.11.0] - 2025-04-11

### Features

- `Room::load_or_fetch_event()` is a new method that will find an event in the
  event cache (if enabled), or using network like `Room::event()` does.
  ([#4837](https://github.com/matrix-org/matrix-rust-sdk/pull/4837))
- [**breaking**]: The element call widget URL configuration struct
  (`VirtualElementCallWidgetOptions`) and URL generation have changed.
  - It supports the new fields: `hide_screensharing`, `posthog_api_host`,
    `posthog_api_key`,
  `rageshake_submit_url`, `sentry_dsn`, `sentry_environment`.
  - The widget URL will no longer automatically add `/room` to the base domain.
    For backward compatibility
  the app itself would need to add `/room` to the `element_call_url`.
  - And replaced:
    - `analytics_id` -> `posthog_user_id` (The widget URL query parameters will
      include `analytics_id` & `posthog_user_id` for backward compatibility)
    - `skip_lobby` -> `intent` (`Intent.StartCall`, `Intent.JoinExisting`.
      The widget URL query parameters will include `skip_lobby` if `intent` is
      `Intent.StartCall` for backward compatibility)
  - `VirtualElementCallWidgetOptions` now implements `Default`.
  ([#4822](https://github.com/matrix-org/matrix-rust-sdk/pull/4822))
- [**breaking**]: The `RoomPagination::run_backwards` method has been removed
  and replaced by two
simpler methods:
  - `RoomPagination::run_backwards_until()`, which will retrigger
    back-paginations until a certain number of events have been received (and
    retry if the timeline has been reset in the background).
  - `RoomPagination::run_backwards_once()`, which will run a single
    back-pagination (and retry if
  the timeline has been reset in the background).
  ([#4689](https://github.com/matrix-org/matrix-rust-sdk/pull/4689))
- [**breaking**]: The `OAuth::account_management_url` method now caches the
  result of a call, subsequent calls to the method will not contact the server
  for a while, instead the cached URI will be returned. If caching of this URI
  is not desirable, the `OAuth::fetch_account_management_url` method can be
  used. ([#4663](https://github.com/matrix-org/matrix-rust-sdk/pull/4663))
- The `MediaRetentionPolicy` can now trigger regular cleanups with its new
  `cleanup_frequency` setting.
  ([#4603](https://github.com/matrix-org/matrix-rust-sdk/pull/4603))
- [**breaking**] The HTTP client only allows TLS 1.2 or newer, as recommended by
  [BCP 195](https://datatracker.ietf.org/doc/bcp195/).
  ([#4647](https://github.com/matrix-org/matrix-rust-sdk/pull/4647))
- Add `Room::report_room` api.
  ([#4713](https://github.com/matrix-org/matrix-rust-sdk/pull/4713))
- `Client::notification_client` will create a copy of the existing `Client`,
  but now it'll make sure it doesn't handle any verification events to
  avoid an issue with these events being received and processed twice if
  `NotificationProcessSetup` was `SingleSetup`.
- [**breaking**] `Room::is_encrypted` is replaced by
  `Room::latest_encryption_state` which returns a value of the new
  `EncryptionState` enum; another `Room::encryption_state` non-async and
  infallible method is added to get the `EncryptionState` without calling
  `Room::request_encryption_state`. This latter method is also now public.
  ([#4777](https://github.com/matrix-org/matrix-rust-sdk/pull/4777)). One can
  safely replace:

  ```rust
  room.is_encrypted().await?
  ```

  by

  ```rust
  room.latest_encryption_state().await?.is_encrypted()
  ```

- `LocalServerBuilder`, behind the `local-server` feature, can be used to spawn
  a server when the end-user needs to be redirected to an address on localhost.
  It was used for `SsoLoginBuilder` and can now be used in other cases, like for
  login with the OAuth 2.0 API.
  ([#4804](https://github.com/matrix-org/matrix-rust-sdk/pull/4804)
- The `OAuth` api is no longer gated behind the `experimental-oidc` cargo
  feature.
  ([#4830](https://github.com/matrix-org/matrix-rust-sdk/pull/4830))
- Re-export `SqliteStoreConfig` and add
  `ClientBuilder::sqlite_store_with_config_and_cache_path` to configure the
  SQLite store with the new `SqliteStoreConfig` structure
  ([#4870](https://github.com/matrix-org/matrix-rust-sdk/pull/4870))
- Add `Client::logout()` that allows to log out regardless of the `AuthApi` that
  is used for the session.
  ([#4886](https://github.com/matrix-org/matrix-rust-sdk/pull/4886))

### Bug fixes

- Ensure all known secrets are removed from secret storage when invoking the
  `Recovery::disable()` method. While the server is not guaranteed to delete
  these secrets, making an attempt to remove them is considered good practice.
  Note that all secrets are uploaded to the server in an encrypted form.
  ([#4629](https://github.com/matrix-org/matrix-rust-sdk/pull/4629))
- Most of the features in the `OAuth` API should now work under WASM
  ([#4830](https://github.com/matrix-org/matrix-rust-sdk/pull/4830))

### Refactor

- [**breaking**] Switched from the unmaintained backoff crate to the
  [backon](https://docs.rs/backon/1.5.0/backon/) crate. As part of this change,
  the `RequestConfig::retry_limit` method was renamed to
  `RequestConfig::max_retry_time` and the parameter for the method was updated
  from a `u64` to a `usize`.
  ([#4916](https://github.com/matrix-org/matrix-rust-sdk/pull/4916))
- [**breaking**] We now require Rust 1.85 as the minimum supported Rust version
  to compile. Yay for async closures!
  ([#4745](https://github.com/matrix-org/matrix-rust-sdk/pull/4745))
- [**breaking**] The `server_url` and `server_response` methods of
  `SsoLoginBuilder` are replaced by `server_builder()`, which allows more
  fine-grained settings for the server.
  ([#4804](https://github.com/matrix-org/matrix-rust-sdk/pull/4804)
- [**breaking**]: `OidcSessionTokens` and `MatrixSessionTokens` have been merged
  into `SessionTokens`. Methods to get and watch session tokens are now
  available directly on `Client`.
  `(MatrixAuth/Oidc)::session_tokens_stream()`, can be replaced by
  `Client::subscribe_to_session_changes()` and then calling
  `Client::session_tokens()` on a `SessionChange::TokenRefreshed`.
  ([#4772](https://github.com/matrix-org/matrix-rust-sdk/pull/4772))
- [**breaking**] `Oidc::url_for_oidc()` doesn't take the
  `VerifiedClientMetadata` to register as an argument, the one in
  `OidcRegistrations` is used instead. However it now takes the redirect URI to
  use, instead of always using the first one in the client metadata.
  ([#4771](https://github.com/matrix-org/matrix-rust-sdk/pull/4771))
- [**breaking**] The `server_url` and `server_response` methods of
  `SsoLoginBuilder` are replaced by `server_builder()`, which allows more
  fine-grained settings for the server.
- [**breaking**]: Rename the `Oidc` API to `OAuth`, since it's using almost
  exclusively OAuth 2.0 rather than OpenID Connect.
  ([#4805](https://github.com/matrix-org/matrix-rust-sdk/pull/4805))
  - The `oidc` module was renamed to `oauth`.
  - `Client::oidc()` was renamed to `Client::oauth()` and the `AuthApi::Oidc`
    variant was renamed to `AuthApi::OAuth`.
  - `OidcSession` was renamed to `OAuthSession` and the `AuthSession::Oidc`
    variant was renamed to `AuthSession::OAuth`.
  - `OidcAuthCodeUrlBuilder` and `OidcAuthorizationData` were renamed to
    `OAuthAuthCodeUrlBuilder` and `OAuthAuthorizationData`.
  - `OidcError` was renamed to `OAuthError` and the `RefreshTokenError::Oidc`
    variant was renamed to `RefreshTokenError::OAuth`.
  - `Oidc::provider_metadata()` was renamed to `OAuth::server_metadata()`.
- [**breaking**]: `OAuth::finish_login()` must always be called, instead of
  `OAuth::finish_authorization()`
  ([#4817](https://github.com/matrix-org/matrix-rust-sdk/pull/4817))
  - `OAuth::abort_authorization()` was renamed to `OAuth::abort_login()`.
  - `OAuth::finish_login()` can be called several times for the same session,
    but it will return an error if it is called with a new session.
  - `OAuthError::MissingDeviceId` was removed, it cannot occur anymore.
- [**breaking**] `OidcRegistrations` was renamed to `OAuthRegistrationStore`.
  ([#4814](https://github.com/matrix-org/matrix-rust-sdk/pull/4814))
  - `OidcRegistrationsError` was renamed to `OAuthRegistrationStoreError`.
  - The `registrations` module was renamed and is now private.
    `OAuthRegistrationStore` and `ClientId` are exported from `oauth`, and
    `OAuthRegistrationStoreError` is exported from `oauth::error`.
  - All the methods of `OAuthRegistrationStore` are now `async` and return a
    `Result`: errors when reading the file are no longer ignored, and blocking
    I/O is performed in a separate thread.
  - `OAuthRegistrationStore::new()` takes a `PathBuf` instead of a `Path`.
  - `OAuthRegistrationStore::new()` no longer takes a `static_registrations`
    parameter. It should be provided if needed with
    `OAuthRegistrationStore::with_static_registrations()`.
- [**breaking**] Allow to use any registration method with `OAuth::login()` and
  `OAuth::login_with_qr_code()`.
  ([#4827](https://github.com/matrix-org/matrix-rust-sdk/pull/4827))
  - `OAuth::login` takes an optional `ClientRegistrationData` to be able to
    register and login with a single function call.
  - `OAuth::url_for_oidc()` was removed, it can be replaced by a call to
    `OAuth::login()`.
  - `OAuth::login_with_qr_code()` takes an optional `ClientRegistrationData`
    instead of the client metadata.
  - `OAuth::finish_login` takes a `UrlOrQuery` instead of an
    `AuthorizationCode`. The deserialization of the query string will occur
    inside the method and eventual errors will be handled.
  - `OAuth::login_with_oidc_callback()` was removed, it can be replaced by a
    call to `OAuth::finish_login()`.
  - `AuthorizationResponse`, `AuthorizationCode` and `AuthorizationError` are
    now private.
- [**breaking**] - `OAuth::account_management_url()` and
  `OAuth::fetch_account_management_url()` don't take an action anymore but
  return an `AccountManagementUrlBuilder`. The final URL can be obtained with
  `AccountManagementUrlBuilder::build()`.
  ([#4831](https://github.com/matrix-org/matrix-rust-sdk/pull/4831))
- [**breaking**] `Client::store` is renamed `state_store`
  ([#4851](https://github.com/matrix-org/matrix-rust-sdk/pull/4851))
- [**breaking**] The parameters `event_id` and `enforce_thread` on
  [`Room::make_reply_event()`] have been wrapped in a `reply` struct parameter.
  ([#4880](https://github.com/matrix-org/matrix-rust-sdk/pull/4880/))
- [**breaking**]: The `Oidc` API was updated to match the latest version of the
  next-gen auth MSCs. The most notable change is that these MSCs are now based
  on OAuth 2.0 rather then OpenID Connect. To reflect that, most types have been
  renamed, with the `Oidc` prefix changed to `OAuth`. The API has also been
  cleaned up, it is now simpler and has fewer methods while keeping most of the
  available features. Here is a detailed list of changes:
  - Rename the `Oidc` API to `OAuth`, since it's using almost exclusively OAuth
    2.0 rather than OpenID Connect.
    ([#4805](https://github.com/matrix-org/matrix-rust-sdk/pull/4805))
    - The `oidc` module was renamed to `oauth`.
    - `Client::oidc()` was renamed to `Client::oauth()` and the `AuthApi::Oidc`
      variant was renamed to `AuthApi::OAuth`.
    - `OidcSession` was renamed to `OAuthSession` and the `AuthSession::Oidc`
      variant was renamed to `AuthSession::OAuth`.
    - `OidcAuthCodeUrlBuilder` and `OidcAuthorizationData` were renamed to
      `OAuthAuthCodeUrlBuilder` and `OAuthAuthorizationData`.
    - `OidcError` was renamed to `OAuthError` and the `RefreshTokenError::Oidc`
      variant was renamed to `RefreshTokenError::OAuth`.
    - `Oidc::provider_metadata()` was renamed to `OAuth::server_metadata()`.
  - The `authentication::qrcode` module was moved inside
    `authentication::oauth`, because it is only available through the `OAuth`
    API. ([#4687](https://github.com/matrix-org/matrix-rust-sdk/pull/4687/))
  - The `OAuth` API only supports public clients, i.e. clients
    without a secret.
    ([#4634](https://github.com/matrix-org/matrix-rust-sdk/pull/4634))
    - `OAuth::restore_registered_client()` takes a `ClientId` instead of
      `ClientCredentials`
    - `OAuth::restore_registered_client()` must NOT be called after
      `OAuth::register_client()` anymore.
  - `Oidc::authorize_scope()` was removed because it has no use
    case anymore, according to the latest version of
    [MSC2967](https://github.com/matrix-org/matrix-spec-proposals/pull/2967).
    ([#4664](https://github.com/matrix-org/matrix-rust-sdk/pull/4664))
  - The `OAuth` API uses the `GET /auth_metadata` endpoint from the latest
    version of
    [MSC2965](https://github.com/matrix-org/matrix-spec-proposals/pull/2965) by
    default. The previous `GET /auth_issuer` endpoint is still supported as a
    fallback for now.
    ([#4673](https://github.com/matrix-org/matrix-rust-sdk/pull/4673))
    - It is not possible to provide a custom issuer anymore:
      `Oidc::given_provider_metadata()` was removed, and the parameter was
      removed from `OAuth::register_client()`.
    - `Oidc::fetch_authentication_issuer()` was removed. To check if the
      homeserver supports OAuth 2.0, use `OAuth::server_metadata()`.
    - `OAuth::server_metadata()` returns an `OAuthDiscoveryError`. It has a
      `NotSupported` variant and an `is_not_supported()` method to check if the
      error is due to the server not supporting OAuth 2.0.
    - `OAuthError::MissingAuthenticationIssuer` was removed.
  - The behavior of `OAuth::logout()` is now aligned with
    [MSC4254](https://github.com/matrix-org/matrix-spec-proposals/pull/4254)
    ([#4674](https://github.com/matrix-org/matrix-rust-sdk/pull/4674))
    - Support for
      [RP-Initiated Logout](https://openid.net/specs/openid-connect-rpinitiated-1_0.html)
      was removed, so it doesn't return an `OidcEndSessionUrlBuilder` anymore.
    - Only one request is made to revoke the access token, since the server is
      supposed to revoke both the access token and the associated refresh token
      when the request is made.
  - Remove most of the parameter methods of `OAuthAuthCodeUrlBuilder`, since
    they were parameters defined in OpenID Connect. Only the `prompt` and
    `user_id_hint` parameters are still supported.
    ([#4699](https://github.com/matrix-org/matrix-rust-sdk/pull/4699))
  - Remove support for ID tokens in the `OAuth` API.
    ([#4726](https://github.com/matrix-org/matrix-rust-sdk/pull/4726))
    - `OAuth::restore_registered_client()` doesn't take a
      `VerifiedClientMetadata` anymore.
    - `Oidc::latest_id_token()` and `Oidc::client_metadata()` were removed.
  - The `OAuth` API makes use of the oauth2 and ruma crates rather than
    mas-oidc-client.
    ([#4761](https://github.com/matrix-org/matrix-rust-sdk/pull/4761))
    ([#4789](https://github.com/matrix-org/matrix-rust-sdk/pull/4789))
    - `ClientId` is a different type reexported from the oauth2 crate.
    - The error types that were in the `oauth` module have been moved to the
      `oauth::error` module.
    - The `device_id` parameter of `OAuth::login` is now an
      `Option<OwnedDeviceId>`.
    - The `state` field of `OAuthAuthorizationData` and the parameter of the
      same name in `OAuth::abort_login()` now use `CsrfToken`.
    - The `types` and `requests` modules are gone and the necessary types are
      exported from the `oauth` module or available from `ruma`.
    - `AccountManagementUrlFull` now takes an `OwnedDeviceId` when a device ID
      is required.
    - `(Verified)ProviderMetadata` was replaced by
      `AuthorizationServerMetadata`.
    - `OAuth::register_client()` doesn't accept a software statement anymore.
    - `(Verified)ClientMetadata` was replaced by `Raw<ClientMetadata>`.
      `ClientMetadata` is an opinionated type that only supports the fields
      required for the `OAuth` API, however any type can be used to construct
      the metadata by serializing it to JSON and converting it.
  - `OAuth::finish_login()` must always be called, instead of
    `OAuth::finish_authorization()`
    ([#4817](https://github.com/matrix-org/matrix-rust-sdk/pull/4817))
    - `OAuth::abort_authorization()` was renamed to `OAuth::abort_login()`.
    - `OAuth::finish_login()` can be called several times for the same session,
      but it will return an error if it is called with a new session.
    - `OAuthError::MissingDeviceId` was removed, it cannot occur anymore.
  - Allow to use any registration method with `OAuth::login()` and
    `OAuth::login_with_qr_code()`.
    ([#4827](https://github.com/matrix-org/matrix-rust-sdk/pull/4827))
    - `OAuth::login` takes an optional `ClientRegistrationData` to be able to
      register and login with a single function call.
    - `OAuth::url_for_oidc()` was removed, it can be replaced by a call to
      `OAuth::login()`.
    - `OAuth::login_with_qr_code()` takes an optional `ClientRegistrationData`
      instead of the client metadata.
    - `OAuth::finish_login` takes a `UrlOrQuery` instead of an
      `AuthorizationCode`. The deserialization of the query string will occur
      inside the method and eventual errors will be handled.
    - `OAuth::login_with_oidc_callback()` was removed, it can be replaced by a
      call to `OAuth::finish_login()`.
    - `AuthorizationResponse`, `AuthorizationCode` and `AuthorizationError` are
      now private.
  - `OAuth::account_management_url()` and
    `OAuth::fetch_account_management_url()` don't take an action anymore but
    return an `AccountManagementUrlBuilder`. The final URL can be obtained with
    `AccountManagementUrlBuilder::build()`.
    ([#4831](https://github.com/matrix-org/matrix-rust-sdk/pull/4831))
  - `OidcRegistrations` was removed. Clients are supposed to re-register with
    the homeserver for every login.
    ([#4879](https://github.com/matrix-org/matrix-rust-sdk/pull/4879))
  - `OAuth::restore_registered_client()` doesn't take an `issuer` anymore.
    ([#4879](https://github.com/matrix-org/matrix-rust-sdk/pull/4879))
    - `Oidc::issuer()` was removed.
    - The `issuer` field of `UserSession` was removed.
- `SendHandle::media_handles` was generalized into a vector
  ([#4898](https://github.com/matrix-org/matrix-rust-sdk/pull/4898))

## [0.10.0] - 2025-02-04

### Features

- Allow to set and check whether an image is animated via its `ImageInfo`.
  ([#4503](https://github.com/matrix-org/matrix-rust-sdk/pull/4503))

- Implement `Default` for `BaseImageInfo`, `BaseVideoInfo`, `BaseAudioInfo` and
  `BaseFileInfo`.
  ([#4503](https://github.com/matrix-org/matrix-rust-sdk/pull/4503))

- Expose `Client::server_versions()` publicly to allow users of the library to
  get the versions of Matrix supported by the homeserver.
  ([#4519](https://github.com/matrix-org/matrix-rust-sdk/pull/4519))

- Create `RoomPrivacySettings` helper to group room settings functionality
  related to room access and visibility.
  ([#4401](https://github.com/matrix-org/matrix-rust-sdk/pull/4401))

- Enable HTTP/2 support in the HTTP client.
  ([#4566](https://github.com/matrix-org/matrix-rust-sdk/pull/4566))

- Add support for creating custom conditional push rules in
  `NotificationSettings::create_custom_conditional_push_rule`.
  ([#4587](https://github.com/matrix-org/matrix-rust-sdk/pull/4587))

- The media contents stored in the media cache can now be controlled with a
  `MediaRetentionPolicy` and the new `Media` methods `media_retention_policy()`,
  `set_media_retention_policy()`, `clean_up_media_cache()`.
  ([#4571](https://github.com/matrix-org/matrix-rust-sdk/pull/4571))

- Add support for creating custom conditional push rules in
  `NotificationSettings::create_custom_conditional_push_rule`.
  ([#4587](https://github.com/matrix-org/matrix-rust-sdk/pull/4587))

### Refactor

- [**breaking**]: The `RoomEventCacheUpdate::Clear` variant has been removed, as
  it is redundant with the `RoomEventCacheUpdate::UpdateTimelineEvents { diffs:
  Vec<VectorDiff<_>>, .. }` where `VectorDiff` has its own `Clear` variant.
  ([#4627](https://github.com/matrix-org/matrix-rust-sdk/pull/4627))

- Improve the performance of `EventCache` (approximately 4.5 times faster).
  ([#4616](https://github.com/matrix-org/matrix-rust-sdk/pull/4616))

- [**breaking**]: The reexported types `SyncTimelineEvent` and `TimelineEvent`
  have been fused into a single type `TimelineEvent`, and its field
  `push_actions` has been made `Option`al (it is set to `None` when we couldn't
  compute the push actions, because we lacked some information).
  ([#4568](https://github.com/matrix-org/matrix-rust-sdk/pull/4568))

- [**breaking**] Move the optional `RequestConfig` argument of the
  `Client::send()` method to the `with_request_config()` builder method. You
  should call `Client::send(request).with_request_config(request_config).await`
  now instead.
  ([#4443](https://github.com/matrix-org/matrix-rust-sdk/pull/4443))

- [**breaking**] Remove the `AttachmentConfig::with_thumbnail()` constructor and
  replace it with the `AttachmentConfig::thumbnail()` builder method. You should
  call `AttachmentConfig::new().thumbnail(thumbnail)` now instead.
  ([#4452](https://github.com/matrix-org/matrix-rust-sdk/pull/4452))

- [**breaking**] `Room::send_attachment()` and
  `RoomSendQueue::send_attachment()` now take any type that implements
  `Into<String>` for the filename.
  ([#4451](https://github.com/matrix-org/matrix-rust-sdk/pull/4451))

- [**breaking**] `Recovery::are_we_the_last_man_standing()` has been renamed to
  `is_last_device()`.
  ([#4522](https://github.com/matrix-org/matrix-rust-sdk/pull/4522))

- [**breaking**] The `matrix_auth` module is now at `authentication::matrix`.
  ([#4575](https://github.com/matrix-org/matrix-rust-sdk/pull/4575))

- [**breaking**] The `oidc` module is now at `authentication::oidc`.
  ([#4575](https://github.com/matrix-org/matrix-rust-sdk/pull/4575))

## [0.9.0] - 2024-12-18

### Bug fixes

- Use the inviter's server name and the server name from the room alias as
  fallback values for the via parameter when requesting the room summary from
  the homeserver. This ensures requests succeed even when the room being
  previewed is hosted on a federated server.
  ([#4357](https://github.com/matrix-org/matrix-rust-sdk/pull/4357))

- Do not use the encrypted original file's content type as the encrypted
  thumbnail's content type.
  ([#ecf4434](https://github.com/matrix-org/matrix-rust-sdk/commit/ecf44348cf6a872b843fb7d7af1a88f724c58c3e))

### Features

- Enable persistent storage for the `EventCache`. This allows events received
  through the `/sync` endpoint or backpagination to be stored persistently,
  enabling client applications to restore a room's view, including events,
  without requiring server communication.
  ([#4347](https://github.com/matrix-org/matrix-rust-sdk/pull/4347))

- [**breaking**] Make all fields of Thumbnail required
  ([#4324](https://github.com/matrix-org/matrix-rust-sdk/pull/4324))

- `Backups::exists_on_server`, which always fetches up-to-date information from
  the server about whether a key storage backup exists, was renamed to
  `fetch_exists_on_the_server`, and a new implementation of `exists_on_server`
  which caches the most recent answer is now provided.

## [0.8.0] - 2024-11-19

### Bug fixes

- Add more invalid characters for room aliases.
- Match the right status code in `Client::is_room_alias_available`.
- Fix a bug where room keys were considered to be downloaded before backups were
  enabled. This bug only affects the
  `BackupDownloadStrategy::AfterDecryptionFailure`, where no attempt would be
  made to download a room key, if a decryption failure with a given room key
  would have been encountered before the backups were enabled.

### Documentation

- Improve documentation of `Client::observe_events`.

### Features

- Add `create_room_alias` function.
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

- `EncryptionSyncService` and `Notification` are using
  `Client::cross_process_store_locks_holder_name`.

- Allow passing a custom `RequestConfig` to an upload request.
- Retry uploads if they've failed with transient errors.
- Implement `EventHandlerContext` for tuples.
- Introduce a mechanism similar to `Client::add_event_handler` and
  `Client::add_room_event_handler` but with a reactive programming pattern. Add
  `Client::observe_events` and `Client::observe_room_events`.

  ```rust
  // Get an observer.
  let observer =
     client.observe_events::<SyncRoomMessageEvent, (Room, Vec<Action>)>();

  // Subscribe to the observer.
  let mut subscriber = observer.subscribe();

  // Use the subscriber as a `Stream`.
  let (message_event, (room, push_actions)) = subscriber.next().await.unwrap();
  ```

  When calling `observe_events`, one has to specify the type of event (in the
  example, `SyncRoomMessageEvent`) and a context (in the example, `(Room,
  Vec<Action>)`, respectively for the room and the push actions).

- Implement unwedging for media uploads.
- Send state from state sync and not from timeline to widget
  ([#4254](https://github.com/matrix-org/matrix-rust-sdk/pull/4254))

- Allow aborting media uploads.
- Add `RoomPreviewInfo::num_active_members`.
- Use room directory search as another data source.
- Check if the user is allowed to do a room mention before trying to send a call
  notify event.
  ([#4271](https://github.com/matrix-org/matrix-rust-sdk/pull/4271))

- Add `Client::cross_process_store_locks_holder_name()`.
- Add a `PreviouslyVerified` variant to `VerificationLevel` indicating that the
  identity is unverified and previously it was verified.

- New `UserIdentity::pin` method.
- New `ClientBuilder::with_decryption_trust_requirement` method.
- New `ClientBuilder::with_room_key_recipient_strategy` method
- New `Room.set_account_data` and `Room.set_account_data_raw` RoomAccountData
  setters, analogous to the GlobalAccountData

- New `RequestConfig.max_concurrent_requests` which allows to limit the maximum
  number of concurrent requests the internal HTTP client issues (all others have
  to wait until the number drops below that threshold again)

- Implement proper redact handling in the widget driver. This allows the Rust
  SDK widget driver to support widgets that rely on redacting.

### Refactor

- [**breaking**] Rename `DisplayName` to `RoomDisplayName`.
- Improve `is_room_alias_format_valid` so it's more strict.
- Remove duplicated fields in media event contents.
- Use `SendHandle` for media uploads too.
- Move `event_cache_store/` to `event_cache/store/` in `matrix-sdk-base`.
- Move `linked_chunk` from `matrix-sdk` to `matrix-sdk-common`.
- Move `Event` and `Gap` into `matrix_sdk_base::event_cache`.
- Move `formatted_caption_from` to the SDK, rename it.
- Tidy up and start commenting the widget code.
- Get rid of `ProcessingContext` and inline it in its callers.
- Get rid of unused `limits` parameter when constructing a `WidgetMachine`.
- Use a specialized mutex for locking access to the state store and
  `being_sent`.

- Renamed `VerificationLevel::PreviouslyVerified` to
  `VerificationLevel::VerificationViolation`.

- [**breaking**] Replace the `Notification` type from Ruma in `SyncResponse` and
  `Client::register_notification_handler` by a custom one.

- [**breaking**] The ambiguity maps in `SyncResponse` are moved to `JoinedRoom`
  and `LeftRoom`.

- [**breaking**] `Room::can_user_redact` and `Member::can_redact` are split
  between `*_redact_own` and `*_redact_other`.

- [**breaking**] `AmbiguityCache` contains the room member's user ID.
- [**breaking**] Replace `impl MediaEventContent` with `&impl MediaEventContent`
  in
  `Media::get_file`/`Media::remove_file`/`Media::get_thumbnail`/`Media::remove_thumbnail`

- [**breaking**] A custom sliding sync proxy set with
  `ClientBuilder::sliding_sync_proxy` now takes precedence over a discovered
  proxy.

- [**breaking**] `Client::get_profile` was moved to `Account` and renamed to
  `Account::fetch_user_profile_of`. `Account::get_profile` was renamed to
  `Account::fetch_user_profile`.

- [**breaking**] The `HttpError::UnableToCloneRequest` error variant has been
  removed because it was never used or generated by the SDK.

- [**breaking**] The `Error::InconsistentState` error variant has been removed
  because it was never used or generated by the SDK.

- [**breaking**] The widget capabilities in the FFI now need two additional
  flags: `update_delayed_event`, `send_delayed_event`.

- [**breaking**] `Room::event` now takes an optional `RequestConfig` to allow
  for tweaking the network behavior.

- [**breaking**] The `instant` module was removed, use the `ruma::time` module
  instead.

- [**breaking**] Add `ClientBuilder::sqlite_store_with_cache_path` to build a
  client that stores caches in a different directory to state/crypto.

- [**breaking**] The `body` parameter in `get_media_file` has been replaced with
  a `filename` parameter now that Ruma has a `filename()` method.

## 0.7.0

Breaking changes:

- The `Client::sync_token` accessor function is no longer public. If you were
  using this for `Client::sync_once()`, you can get the token from the result of
  the `Client::sync_once()` method instead
  ([#1216](https://github.com/matrix-org/matrix-rust-sdk/pull/1216)).
- `Common::members` and `Common::members_no_sync` take a `RoomMemberships` to be
  able to filter the results by any membership state.
  - `Common::active_members(_no_sync)` and `Common::joined_members(_no_sync)`
    are deprecated.
- `matrix-sdk-sqlite` is the new default store implementation outside of WASM,
  behind the `sqlite` feature.
  - The `sled` feature was removed. The `matrix-sdk-sled` crate is deprecated
    and no longer maintained.
- Replace `Client::authentication_issuer` with
  `Client::authentication_server_info` that contains all the fields discovered
  from the homeserver for authenticating with OIDC
- Remove `HttpSend` trait in favor of allowing a custom `reqwest::Client`
  instance to be supplied
- Move all the types and methods using the native Matrix login and registration
  APIs from `Client` to the new `matrix_auth::MatrixAuth` API that is accessible
  via `Client::matrix_auth()`.
- Move `Session` and `SessionTokens` to the `matrix_auth` module.
  - Move the session methods on `Client` to the `MatrixAuth` API.
  - Split `Session`'s content into several types. Its (de)serialization is still
    backwards compatible.
- The room API has been simplified
  - Removed the previous `Room`, `Joined`, `Invited` and `Left` types
  - Merged all of the functionality from `Joined`, `Invited` and `Left` into
    `room::Common`
  - Renamed `room::Common` to just `Room` and made it accessible as
    `matrix_sdk::Room`
- Event handler closures now need to implement `FnOnce` + `Clone` instead of
  `Fn`
  - As a consequence, you no longer need to explicitly need to `clone` variables
    they capture before constructing an `async move {}` block inside
- `Room::sync_members` doesn't return the underlying Ruma response anymore. If
  you need to get the room members, you can use `Room::members` or
  `Room::get_member` which will make sure that the members are up to date.
- The `transaction_id` parameter of `Room::{send, send_raw}` was removed
  - Instead, both methods now return types that implement `IntoFuture` (so can
    be awaited like before) and have a `with_transaction_id` builder-style
    method
- The parameter order of `Room::{send_raw, send_state_event_raw}` has changed,
  `content` is now last
  - The parameter type of `content` has also changed to a generic;
    `serde_json::Value` arguments are still allowed, but so are other types like
    `Box<serde_json::value::RawValue>`
- All "named futures" (structs implementing `IntoFuture`) are now exported from
  modules named `futures` instead of directly in the respective parent module
- `Verification` is non-exhaustive, to make the `qrcode` cargo feature additive

Bug fixes:

- `Client::rooms` now returns all rooms, even invited, as advertised.

Additions:

- Add secret storage support, the secret store can be opened using the
  `Client::encryption()::open_secret_store()` method, which allows you to import
  or export secrets from the account-data backed secret-store.

- Add `VerificationRequest::state` and `VerificationRequest::changes` to check
  and listen to changes in the state of the `VerificationRequest`. This removes
  the need to listen to individual matrix events once the `VerificationRequest`
  object has been acquired.
- The `Room` methods to retrieve state events can now return a sync or stripped
  event, so they can be used for invited rooms too.
- Add `Client::subscribe_to_room_updates` and
  `room::Common::subscribe_to_updates`
- Add `Client::rooms_filtered`
- Add methods on `Client` that can handle several authentication APIs.
- Add new method `force_discard_session` on `Room` that allows to discard the
  current outbound session (room key) for that room. Can be used by clients for
  the `/discardsession` command.

## 0.6.2

- Fix the access token being printed in tracing span fields.

## 0.6.1

- Fixes a bug where the access token used for Matrix requests was added as a
  field to a tracing span.

[https-github-com-matrix-org-matrix-spec-proposals-pull-3814]: https://github.com/matrix-org/matrix-spec-proposals/pull/3814

[https-github-com-rustls-rustls-releases-tag-v-2f0-23-46]: https://github.com/rustls/rustls/releases/tag/v%2F0.23.46
