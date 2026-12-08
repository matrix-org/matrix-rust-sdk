//! Matrix identifiers.

use std::{fmt, hash::Hash, sync::LazyLock};

use indexmap::Equivalent;
use ruma::{
    DeviceId, OwnedDeviceId, OwnedRoomAliasId, OwnedRoomId, OwnedRoomOrAliasId, OwnedUserId,
    RoomAliasId, RoomId, RoomOrAliasId, UserId,
    events::direct::{DirectUserIdentifier, OwnedDirectUserIdentifier},
    owned_device_id, owned_room_alias_id, owned_room_id, owned_user_id,
};
use serde::Serialize;

/// A Matrix user.
///
/// This can be converted to the following types with `.into()`:
///
/// - `&'static UserId`
/// - `OwnedUserId`
/// - `&'static DirectUserIdentifier`
/// - `OwnedDirectUserIdentifier`
///
/// It implements `PartialEq` with all the ID types above, as well as with
/// `serde_json::Value` to use with the `assert_eq!` macro.
///
/// It implements `Serialize` and `Into<String>` to use it with the `json!`
/// macro.
///
/// It implements `Hash` and `Equivalent<OwnedUserId>` as well to be able to use
/// it with methods like `IndexMap::get()` or `IndexMap::contains_key()`.
///
/// It can also be converted to a borrowed string with `.as_str()` to use it
/// with methods like `HashMap::get()` or `HashSet::contains()`.
#[derive(Debug, Clone, Copy)]
pub enum User {
    /// `@alice:server.name`
    Alice,
    /// `@bob:other.server`
    Bob,
    /// `@carol:other.server`
    Carol,
    /// The default user ID used when building a `Client` for tests,
    /// `@example:localhost`.
    Default,
    /// `@ella:localhost`
    Ella,
}

/// Alice's user ID.
static ALICE_USER_ID: LazyLock<OwnedUserId> =
    LazyLock::new(|| owned_user_id!("@alice:server.name"));
/// Bob's user ID.
static BOB_USER_ID: LazyLock<OwnedUserId> = LazyLock::new(|| owned_user_id!("@bob:other.server"));
/// Carol's user ID.
static CAROL_USER_ID: LazyLock<OwnedUserId> =
    LazyLock::new(|| owned_user_id!("@carol:other.server"));
/// Default user ID.
static DEFAULT_USER_ID: LazyLock<OwnedUserId> =
    LazyLock::new(|| owned_user_id!("@example:localhost"));
/// Ella's user ID.
static ELLA_USER_ID: LazyLock<OwnedUserId> = LazyLock::new(|| owned_user_id!("@ella:localhost"));

impl User {
    /// The user's ID.
    ///
    /// This unconventional return type allows to either clone the owned ID or
    /// dereference it.
    fn id(&self) -> &'static OwnedUserId {
        match self {
            User::Alice => &ALICE_USER_ID,
            User::Bob => &BOB_USER_ID,
            User::Carol => &CAROL_USER_ID,
            User::Default => &DEFAULT_USER_ID,
            User::Ella => &ELLA_USER_ID,
        }
    }

    /// The user's ID as a `&str`.
    pub fn as_str(&self) -> &'static str {
        self.id().as_str()
    }
}

impl From<User> for OwnedUserId {
    fn from(user: User) -> Self {
        user.id().clone()
    }
}

impl From<User> for &'static UserId {
    fn from(user: User) -> Self {
        user.id()
    }
}

impl From<User> for OwnedDirectUserIdentifier {
    fn from(user: User) -> Self {
        user.id().clone().into()
    }
}

impl From<User> for &'static DirectUserIdentifier {
    fn from(user: User) -> Self {
        <&UserId>::from(user).into()
    }
}

impl From<User> for String {
    fn from(user: User) -> Self {
        user.id().as_str().to_owned()
    }
}

impl PartialEq<OwnedUserId> for User {
    fn eq(&self, other: &OwnedUserId) -> bool {
        self.id().eq(other)
    }
}

impl PartialEq<User> for OwnedUserId {
    fn eq(&self, other: &User) -> bool {
        self.eq(other.id())
    }
}

impl PartialEq<&OwnedUserId> for User {
    fn eq(&self, other: &&OwnedUserId) -> bool {
        self.id().eq(*other)
    }
}

impl PartialEq<User> for &OwnedUserId {
    fn eq(&self, other: &User) -> bool {
        (*self).eq(other.id())
    }
}

impl PartialEq<&UserId> for User {
    fn eq(&self, other: &&UserId) -> bool {
        self.id().eq(other)
    }
}

impl PartialEq<User> for &UserId {
    fn eq(&self, other: &User) -> bool {
        self.eq(other.id())
    }
}

impl PartialEq<serde_json::Value> for User {
    fn eq(&self, other: &serde_json::Value) -> bool {
        self.id().as_str().eq(other)
    }
}

impl PartialEq<User> for serde_json::Value {
    fn eq(&self, other: &User) -> bool {
        self.eq(other.id().as_str())
    }
}

impl Equivalent<OwnedUserId> for User {
    fn equivalent(&self, key: &OwnedUserId) -> bool {
        key.eq(self.id())
    }
}

impl Hash for User {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id().hash(state);
    }
}

impl Serialize for User {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.id().serialize(serializer)
    }
}

impl fmt::Display for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.id().fmt(f)
    }
}

/// A Matrix test room.
///
/// This can be converted to the following types with `.into()`:
///
/// - `&'static RoomId`
/// - `OwnedRoomId`
/// - `&'static RoomOrAliasId`
/// - `OwnedRoomOrAliasId`
///
/// It implements `PartialEq` with all the ID types above, as well as with
/// `serde_json::Value` to use with the `assert_eq!` macro.
///
/// It implements `Serialize` and `Into<String>` to use it with the `json!`
/// macro.
///
/// It implements `Hash` and `Equivalent<OwnedRoomId>` as well to be able to use
/// it with methods like `IndexMap::get()` or `IndexMap::contains_key()`.
///
/// It can also be converted to a borrowed string with `.as_str()` to use it
/// with methods like `HashMap::get()` or `HashSet::contains()`.
#[derive(Debug, Default, Clone, Copy)]
pub enum TestRoom {
    /// The default room ID, `!SVkFJHzfwvuaIEawgC:localhost`.
    #[default]
    Default,

    /// A room with an ID using the format introduced in room version 12,
    /// `!2n76rSaCoTdcb1-zm9dcLm0laKJnuPyE80mopRnYgmg`.
    V12,

    /// Another room ID, `!another_room:homeserver.localhost`.
    Other,

    /// An ID for an invited room, `!invited:matrix.local`.
    Invited,

    /// An ID for a room that was left, `!left:matrix.local`.
    Left,
}

/// Default room ID.
static DEFAULT_ROOM_ID: LazyLock<OwnedRoomId> =
    LazyLock::new(|| crate::DEFAULT_TEST_ROOM_ID.to_owned());
/// V12 room ID.
static V12_ROOM_ID: LazyLock<OwnedRoomId> =
    LazyLock::new(|| owned_room_id!("!2n76rSaCoTdcb1-zm9dcLm0laKJnuPyE80mopRnYgmg"));
/// Another room ID.
static OTHER_ROOM_ID: LazyLock<OwnedRoomId> =
    LazyLock::new(|| owned_room_id!("!another_room:homeserver.localhost"));
/// Invited room ID.
static INVITED_ROOM_ID: LazyLock<OwnedRoomId> =
    LazyLock::new(|| owned_room_id!("!invited:matrix.local"));
/// Left room ID.
static LEFT_ROOM_ID: LazyLock<OwnedRoomId> = LazyLock::new(|| owned_room_id!("!left:matrix.local"));

impl TestRoom {
    /// The room's ID.
    ///
    /// This unconventional return type allows to either clone the owned ID or
    /// dereference it.
    fn id(&self) -> &'static OwnedRoomId {
        match self {
            Self::Default => &DEFAULT_ROOM_ID,
            Self::V12 => &V12_ROOM_ID,
            Self::Other => &OTHER_ROOM_ID,
            Self::Invited => &INVITED_ROOM_ID,
            Self::Left => &LEFT_ROOM_ID,
        }
    }

    /// The room's ID as a `&str`.
    pub fn as_str(&self) -> &'static str {
        self.id().as_str()
    }
}

impl From<TestRoom> for OwnedRoomId {
    fn from(room: TestRoom) -> Self {
        room.id().clone()
    }
}

impl From<TestRoom> for &'static RoomId {
    fn from(room: TestRoom) -> Self {
        room.id()
    }
}

impl From<TestRoom> for OwnedRoomOrAliasId {
    fn from(room: TestRoom) -> Self {
        room.id().clone().into()
    }
}

impl From<TestRoom> for &'static RoomOrAliasId {
    fn from(room: TestRoom) -> Self {
        <&RoomId>::from(room).into()
    }
}

impl From<TestRoom> for String {
    fn from(room: TestRoom) -> Self {
        room.as_str().to_owned()
    }
}

impl PartialEq<OwnedRoomId> for TestRoom {
    fn eq(&self, other: &OwnedRoomId) -> bool {
        self.id().eq(other)
    }
}

impl PartialEq<TestRoom> for OwnedRoomId {
    fn eq(&self, other: &TestRoom) -> bool {
        self.eq(other.id())
    }
}

impl PartialEq<&OwnedRoomId> for TestRoom {
    fn eq(&self, other: &&OwnedRoomId) -> bool {
        self.id().eq(*other)
    }
}

impl PartialEq<TestRoom> for &OwnedRoomId {
    fn eq(&self, other: &TestRoom) -> bool {
        (*self).eq(other.id())
    }
}

impl PartialEq<&RoomId> for TestRoom {
    fn eq(&self, other: &&RoomId) -> bool {
        self.id().eq(other)
    }
}

impl PartialEq<TestRoom> for &RoomId {
    fn eq(&self, other: &TestRoom) -> bool {
        self.eq(other.id())
    }
}

impl PartialEq<serde_json::Value> for TestRoom {
    fn eq(&self, other: &serde_json::Value) -> bool {
        self.as_str().eq(other)
    }
}

impl PartialEq<TestRoom> for serde_json::Value {
    fn eq(&self, other: &TestRoom) -> bool {
        self.eq(other.as_str())
    }
}

impl PartialEq<String> for TestRoom {
    fn eq(&self, other: &String) -> bool {
        self.as_str().eq(other)
    }
}

impl PartialEq<TestRoom> for String {
    fn eq(&self, other: &TestRoom) -> bool {
        self.eq(other.as_str())
    }
}

impl Equivalent<OwnedRoomId> for TestRoom {
    fn equivalent(&self, key: &OwnedRoomId) -> bool {
        key.eq(self.id())
    }
}

impl Hash for TestRoom {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id().hash(state);
    }
}

impl Serialize for TestRoom {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.id().serialize(serializer)
    }
}

impl fmt::Display for TestRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.id().fmt(f)
    }
}

/// A Matrix test room alias.
///
/// This can be converted to the following types with `.into()`:
///
/// - `&'static RoomAliasId`
/// - `OwnedRoomAliasId`
/// - `&'static RoomOrAliasId`
/// - `OwnedRoomOrAliasId`
///
/// It implements `PartialEq` with all the ID types above, as well as with
/// `serde_json::Value` to use with the `assert_eq!` macro.
///
/// It implements `Serialize` and `Into<String>` to use it with the `json!`
/// macro.
///
/// It implements `Hash` and `Equivalent<OwnedRoomAliasId>` as well to be able
/// to use it with methods like `IndexMap::get()` or `IndexMap::contains_key()`.
///
/// It can also be converted to a borrowed string with `.as_str()` to use it
/// with methods like `HashMap::get()` or `HashSet::contains()`.
#[derive(Debug, Clone, Copy)]
pub enum TestRoomAlias {
    /// A canonical room alias, `#canonical:localhost`.
    Canonical,

    /// An alternate room alias, `#alt_alias:localhost`.
    Alt,
}

/// Canonical room alias.
static CANONICAL_ROOM_ALIAS: LazyLock<OwnedRoomAliasId> =
    LazyLock::new(|| owned_room_alias_id!("#canonical:localhost"));
/// Alternate room alias.
static ALT_ROOM_ALIAS: LazyLock<OwnedRoomAliasId> =
    LazyLock::new(|| owned_room_alias_id!("#alt_alias:localhost"));

impl TestRoomAlias {
    /// The room's alias.
    ///
    /// This unconventional return type allows to either clone the owned ID or
    /// dereference it.
    fn id(&self) -> &'static OwnedRoomAliasId {
        match self {
            Self::Canonical => &CANONICAL_ROOM_ALIAS,
            Self::Alt => &ALT_ROOM_ALIAS,
        }
    }

    /// The room's alias as a `&str`.
    pub fn as_str(&self) -> &'static str {
        self.id().as_str()
    }
}

impl From<TestRoomAlias> for OwnedRoomAliasId {
    fn from(alias: TestRoomAlias) -> Self {
        alias.id().clone()
    }
}

impl From<TestRoomAlias> for &'static RoomAliasId {
    fn from(alias: TestRoomAlias) -> Self {
        alias.id()
    }
}

impl From<TestRoomAlias> for OwnedRoomOrAliasId {
    fn from(alias: TestRoomAlias) -> Self {
        alias.id().clone().into()
    }
}

impl From<TestRoomAlias> for &'static RoomOrAliasId {
    fn from(alias: TestRoomAlias) -> Self {
        <&RoomAliasId>::from(alias).into()
    }
}

impl From<TestRoomAlias> for String {
    fn from(alias: TestRoomAlias) -> Self {
        alias.as_str().to_owned()
    }
}

impl PartialEq<OwnedRoomAliasId> for TestRoomAlias {
    fn eq(&self, other: &OwnedRoomAliasId) -> bool {
        self.id().eq(other)
    }
}

impl PartialEq<TestRoomAlias> for OwnedRoomAliasId {
    fn eq(&self, other: &TestRoomAlias) -> bool {
        self.eq(other.id())
    }
}

impl PartialEq<&OwnedRoomAliasId> for TestRoomAlias {
    fn eq(&self, other: &&OwnedRoomAliasId) -> bool {
        self.id().eq(*other)
    }
}

impl PartialEq<TestRoomAlias> for &OwnedRoomAliasId {
    fn eq(&self, other: &TestRoomAlias) -> bool {
        (*self).eq(other.id())
    }
}

impl PartialEq<&RoomAliasId> for TestRoomAlias {
    fn eq(&self, other: &&RoomAliasId) -> bool {
        self.id().eq(other)
    }
}

impl PartialEq<TestRoomAlias> for &RoomAliasId {
    fn eq(&self, other: &TestRoomAlias) -> bool {
        self.eq(other.id())
    }
}

impl PartialEq<serde_json::Value> for TestRoomAlias {
    fn eq(&self, other: &serde_json::Value) -> bool {
        self.as_str().eq(other)
    }
}

impl PartialEq<TestRoomAlias> for serde_json::Value {
    fn eq(&self, other: &TestRoomAlias) -> bool {
        self.eq(other.as_str())
    }
}

impl Equivalent<OwnedRoomAliasId> for TestRoomAlias {
    fn equivalent(&self, key: &OwnedRoomAliasId) -> bool {
        key.eq(self.id())
    }
}

impl Hash for TestRoomAlias {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id().hash(state);
    }
}

impl Serialize for TestRoomAlias {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.id().serialize(serializer)
    }
}

impl fmt::Display for TestRoomAlias {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.id().fmt(f)
    }
}

/// A Matrix test device.
///
/// This can be converted to the following types with `.into()`:
///
/// - `&'static DeviceId`
/// - `OwnedDeviceId`
///
/// It implements `PartialEq` with all the ID types above, as well as with
/// `serde_json::Value` to use with the `assert_eq!` macro.
///
/// It implements `Serialize` and `Into<String>` to use it with the `json!`
/// macro.
///
/// It implements `Hash` and `Equivalent<OwnedDeviceId>` as well to be able to
/// use it with methods like `IndexMap::get()` or `IndexMap::contains_key()`.
///
/// It can also be converted to a borrowed string with `.as_str()` to use it
/// with methods like `HashMap::get()` or `HashSet::contains()`.
#[derive(Debug, Default, Clone, Copy)]
pub enum TestDevice {
    /// The default device ID, `MYD3V1C31D`.
    #[default]
    Default,

    /// The first alternative device ID, `JLAFKJWSCS`.
    Alt1,

    /// The second alternative device ID, `ILMLKASTES`.
    Alt2,

    /// The third alternative device ID, `WSKKLTJZCL`.
    Alt3,
}

/// Default device ID.
static DEFAULT_DEVICE_ID: LazyLock<OwnedDeviceId> =
    LazyLock::new(|| owned_device_id!("MYD3V1C31D"));
/// First alternative device ID.
static ALT1_DEVICE_ID: LazyLock<OwnedDeviceId> = LazyLock::new(|| owned_device_id!("JLAFKJWSCS"));
/// Second alternative device ID.
static ALT2_DEVICE_ID: LazyLock<OwnedDeviceId> = LazyLock::new(|| owned_device_id!("ILMLKASTES"));
/// Third alternative device ID.
static ALT3_DEVICE_ID: LazyLock<OwnedDeviceId> = LazyLock::new(|| owned_device_id!("WSKKLTJZCL"));

impl TestDevice {
    /// The device's ID.
    ///
    /// This unconventional return type allows to either clone the owned ID or
    /// dereference it.
    fn id(&self) -> &'static OwnedDeviceId {
        match self {
            Self::Default => &DEFAULT_DEVICE_ID,
            Self::Alt1 => &ALT1_DEVICE_ID,
            Self::Alt2 => &ALT2_DEVICE_ID,
            Self::Alt3 => &ALT3_DEVICE_ID,
        }
    }

    /// The room's ID as a `&str`.
    pub fn as_str(&self) -> &'static str {
        self.id().as_str()
    }
}

impl From<TestDevice> for OwnedDeviceId {
    fn from(device: TestDevice) -> Self {
        device.id().clone()
    }
}

impl From<TestDevice> for &'static DeviceId {
    fn from(device: TestDevice) -> Self {
        device.id()
    }
}

impl From<TestDevice> for String {
    fn from(device: TestDevice) -> Self {
        device.as_str().to_owned()
    }
}

impl PartialEq<OwnedDeviceId> for TestDevice {
    fn eq(&self, other: &OwnedDeviceId) -> bool {
        self.id().eq(other)
    }
}

impl PartialEq<TestDevice> for OwnedDeviceId {
    fn eq(&self, other: &TestDevice) -> bool {
        self.eq(other.id())
    }
}

impl PartialEq<&OwnedDeviceId> for TestDevice {
    fn eq(&self, other: &&OwnedDeviceId) -> bool {
        self.id().eq(*other)
    }
}

impl PartialEq<TestDevice> for &OwnedDeviceId {
    fn eq(&self, other: &TestDevice) -> bool {
        (*self).eq(other.id())
    }
}

impl PartialEq<&DeviceId> for TestDevice {
    fn eq(&self, other: &&DeviceId) -> bool {
        self.id().eq(other)
    }
}

impl PartialEq<TestDevice> for &DeviceId {
    fn eq(&self, other: &TestDevice) -> bool {
        self.eq(other.id())
    }
}

impl PartialEq<serde_json::Value> for TestDevice {
    fn eq(&self, other: &serde_json::Value) -> bool {
        self.as_str().eq(other)
    }
}

impl PartialEq<TestDevice> for serde_json::Value {
    fn eq(&self, other: &TestDevice) -> bool {
        self.eq(other.as_str())
    }
}

impl Equivalent<OwnedDeviceId> for TestDevice {
    fn equivalent(&self, key: &OwnedDeviceId) -> bool {
        key.eq(self.id())
    }
}

impl Hash for TestDevice {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id().hash(state);
    }
}

impl Serialize for TestDevice {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.id().serialize(serializer)
    }
}

impl fmt::Display for TestDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.id().fmt(f)
    }
}

/// A Matrix test authentication token.
///
/// This is meant to be used for access tokens and refresh tokens with the
/// authentication APIs.
///
/// This can be converted to the following types with `.into()`:
///
/// - `&'static str`
/// - `String`
///
/// It implements `PartialEq` with all the types above, as well as with
/// `serde_json::Value` to use with the `assert_eq!` macro.
///
/// It implements `Serialize` to use it with the `json!` macro.
#[derive(Debug, Clone, Copy)]
pub enum TestAuthToken {
    /// The default access token, `1234`.
    AccessDefault,

    /// The previous access token, `prev-access-token`.
    AccessPrev,

    /// The first alternate access token, `5678`.
    AccessAlt1,

    /// The second alternate access token, `9999`.
    AccessAlt2,

    /// The default refresh token, `ZYXWV`.
    RefreshDefault,

    /// The previous refresh token, `prev-refresh-token`.
    RefreshPrev,

    /// The first alternate refresh token, `UTSRQ`.
    RefreshAlt1,

    /// The second alternate refresh token, `PONML`.
    RefreshAlt2,
}

impl TestAuthToken {
    /// The token as a `&str`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AccessDefault => "1234",
            Self::AccessPrev => "prev-access-token",
            Self::AccessAlt1 => "5678",
            Self::AccessAlt2 => "9999",
            Self::RefreshDefault => "ZYXWV",
            Self::RefreshPrev => "prev-refresh-token",
            Self::RefreshAlt1 => "UTSRQ",
            Self::RefreshAlt2 => "PONML",
        }
    }
}

impl From<TestAuthToken> for &'static str {
    fn from(token: TestAuthToken) -> Self {
        token.as_str()
    }
}

impl From<TestAuthToken> for String {
    fn from(token: TestAuthToken) -> Self {
        token.as_str().to_owned()
    }
}

impl PartialEq<String> for TestAuthToken {
    fn eq(&self, other: &String) -> bool {
        (*self).as_str().eq(other)
    }
}

impl PartialEq<TestAuthToken> for String {
    fn eq(&self, other: &TestAuthToken) -> bool {
        self.eq((*other).as_str())
    }
}

impl PartialEq<&String> for TestAuthToken {
    fn eq(&self, other: &&String) -> bool {
        self.eq(*other)
    }
}

impl PartialEq<TestAuthToken> for &String {
    fn eq(&self, other: &TestAuthToken) -> bool {
        (*self).eq(other)
    }
}

impl PartialEq<&str> for TestAuthToken {
    fn eq(&self, other: &&str) -> bool {
        (*self).as_str().eq(*other)
    }
}

impl PartialEq<TestAuthToken> for &str {
    fn eq(&self, other: &TestAuthToken) -> bool {
        self.eq(&(*other).as_str())
    }
}

impl PartialEq<serde_json::Value> for TestAuthToken {
    fn eq(&self, other: &serde_json::Value) -> bool {
        (*self).as_str().eq(other)
    }
}

impl PartialEq<TestAuthToken> for serde_json::Value {
    fn eq(&self, other: &TestAuthToken) -> bool {
        self.eq((*other).as_str())
    }
}

impl Serialize for TestAuthToken {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        (*self).as_str().serialize(serializer)
    }
}

impl fmt::Display for TestAuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (*self).as_str().fmt(f)
    }
}
