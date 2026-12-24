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

//! Picks the slot ID of the room-wide call for the [MSC4195] endpoint that a
//! request ends up on.
//!
//! [MSC4196] names the slot of the room-wide call `m.call#room`. The unstable
//! MSC4195 endpoints predate that name: every client sends them `m.call#ROOM`,
//! and a LiveKit service older than the stable endpoints puts the two
//! spellings in different rooms on the SFU. To avoid split-braining the call,
//! the stable slot ID must only be used on the stable endpoint and the
//! unstable slot ID on the unstable one.
//!
//! See also <https://github.com/element-hq/element-call/issues/4468>.
//!
//! [MSC4195]: https://github.com/matrix-org/matrix-spec-proposals/pull/4195
//! [MSC4196]: https://github.com/matrix-org/matrix-spec-proposals/pull/4196

use std::borrow::Cow;

use ruma::api::{
    SupportedVersions,
    error::IntoHttpError,
    path_builder::{PathBuilder, VersionHistory},
};

use super::Client;
use crate::{HttpError, HttpResult, http_client::SupportedPathBuilder};

/// The slot ID of the room-wide call in its stable format.
const ROOM_WIDE_CALL_SLOT_ID: &str = "m.call#room";

/// The slot ID of the room-wide call in its unstable MSC4196 format.
const ROOM_WIDE_CALL_SLOT_ID_UNSTABLE: &str = "m.call#ROOM";

/// If called with the unstable slot ID `m.call#ROOM`, returns its stable
/// form `m.call#room`. Otherwise, returns the supplied slot ID unchanged.
fn to_stable_slot_id(slot_id: String) -> String {
    if slot_id == ROOM_WIDE_CALL_SLOT_ID_UNSTABLE {
        ROOM_WIDE_CALL_SLOT_ID.to_owned()
    } else {
        slot_id
    }
}

/// If called with the stable slot ID `m.call#room`, returns its unstable
/// form `m.call#ROOM`. Otherwise, returns the supplied slot ID unchanged.
fn to_unstable_slot_id(slot_id: String) -> String {
    if slot_id == ROOM_WIDE_CALL_SLOT_ID {
        ROOM_WIDE_CALL_SLOT_ID_UNSTABLE.to_owned()
    } else {
        slot_id
    }
}

/// Whether a request with the given path history is sent to a stable path for
/// the given supported versions.
fn uses_stable_endpoint(
    path_builder: &VersionHistory,
    supported_versions: &SupportedVersions,
) -> Result<bool, IntoHttpError> {
    let path = path_builder.select_path(Cow::Borrowed(supported_versions))?;
    Ok(path_builder.unstable() != Some(path))
}

/// Picks the slot ID to send on MSC4195 endpoints with the given path
/// history. This ensures that the stable form `m.call#room` is used on
/// the stable endpoints and the unstable form `m.call#ROOM` otherwise.
pub(super) async fn slot_id_for_endpoint(
    client: &Client,
    path_builder: &VersionHistory,
    slot_id: String,
) -> HttpResult<String> {
    let skip_auth = client.request_config().skip_auth;
    let supported_versions = VersionHistory::get_path_builder_input(client, skip_auth).await?;

    let is_stable =
        uses_stable_endpoint(path_builder, &supported_versions).map_err(HttpError::IntoHttp)?;

    Ok(if is_stable { to_stable_slot_id(slot_id) } else { to_unstable_slot_id(slot_id) })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use ruma::api::{
        FeatureFlag, Metadata, SupportedVersions,
        client::rtc::livekit::{delegate_delayed_leave, get_token},
    };

    use super::{to_stable_slot_id, to_unstable_slot_id, uses_stable_endpoint};

    const SLOT_IDS: [&str; 9] = [
        "m.call#ROOM",
        "m.call#room",
        "m.call#Room",
        "M.CALL#ROOM",
        "m.call#",
        "m.call",
        "m.other#room",
        "m.other#ROOM",
        "",
    ];

    fn supported_versions(features: &[&str]) -> SupportedVersions {
        SupportedVersions {
            versions: BTreeSet::new(),
            features: features.iter().map(|feature| FeatureFlag::from(*feature)).collect(),
        }
    }

    #[test]
    fn test_to_stable_slot_id() {
        assert_eq!(to_stable_slot_id("m.call#ROOM".to_owned()), "m.call#room");

        for slot_id in SLOT_IDS.into_iter().filter(|slot_id| *slot_id != "m.call#ROOM") {
            assert_eq!(to_stable_slot_id(slot_id.to_owned()), slot_id);
        }
    }

    #[test]
    fn test_to_unstable_slot_id() {
        assert_eq!(to_unstable_slot_id("m.call#room".to_owned()), "m.call#ROOM");

        for slot_id in SLOT_IDS.into_iter().filter(|slot_id| *slot_id != "m.call#room") {
            assert_eq!(to_unstable_slot_id(slot_id.to_owned()), slot_id);
        }
    }

    #[test]
    fn test_uses_stable_endpoint() {
        for path_builder in [
            get_token::v1::Request::PATH_BUILDER,
            delegate_delayed_leave::v1::Request::PATH_BUILDER,
        ] {
            assert!(!uses_stable_endpoint(&path_builder, &supported_versions(&[])).unwrap());
            assert!(
                !uses_stable_endpoint(&path_builder, &supported_versions(&["org.matrix.msc4195"]))
                    .unwrap()
            );
            assert!(
                uses_stable_endpoint(
                    &path_builder,
                    &supported_versions(&["org.matrix.msc4195.stable"])
                )
                .unwrap()
            );
        }
    }
}
