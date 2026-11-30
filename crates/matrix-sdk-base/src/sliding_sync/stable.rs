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

//! Conversion of sliding sync responses from the unstable version of MSC4186
//! to the stable version.

use ruma::{
    JsOption,
    api::client::sync::sync_events::{msc4186, v4},
    events::{receipt::ReceiptEventContent, typing::TypingEventContent},
    serde::Raw,
};
use tracing::warn;

/// Convert a sliding sync response of the unstable version of MSC4186 to a
/// response of the stable version.
///
/// The conversion drops:
///
/// - the notification counts, which don't exist in the stable version,
/// - everything but the invite state and the bump stamp of invited and knocked
///   rooms, which only have stripped state in the stable version,
/// - the to-device and E2EE extensions, which have different semantics in the
///   stable version and must be processed from the unstable response,
/// - the receipts and typing events that can't be read.
pub fn response_to_stable(response: msc4186::Response) -> v4::Response {
    let msc4186::Response { pos, lists, rooms, extensions, .. } = response;

    let mut result = v4::Response::new(pos);

    result.lists =
        lists.into_iter().map(|(name, list)| (name, v4::response::List::new(list.count))).collect();
    result.rooms =
        rooms.into_iter().map(|(room_id, room)| (room_id, room_to_stable(room))).collect();
    result.extensions = extensions_to_stable(extensions);

    result
}

fn room_to_stable(room: msc4186::response::Room) -> v4::response::Room {
    let msc4186::response::Room {
        name,
        avatar,
        initial,
        is_dm,
        invite_state,
        timeline,
        required_state,
        prev_batch,
        limited,
        joined_count,
        invited_count,
        num_live,
        bump_stamp,
        heroes,
        ..
    } = room;

    let data = match invite_state {
        Some(stripped_state) => v4::response::StrippedRoomData::new(stripped_state).into(),

        None => {
            let mut data = v4::response::FullRoomData::new();

            data.name = name.map_or(JsOption::Undefined, JsOption::Some);
            data.avatar = avatar;
            data.heroes = heroes.map(|heroes| heroes.into_iter().map(hero_to_stable).collect());
            data.is_dm = is_dm;
            data.initial = initial.unwrap_or_default();
            data.required_state =
                required_state.into_iter().map(v4::response::RequiredStateEntry::Event).collect();
            data.timeline = timeline;
            data.prev_batch = prev_batch;
            data.limited = limited;
            data.num_live = num_live;
            data.joined_count = joined_count;
            data.invited_count = invited_count;

            data.into()
        }
    };

    let mut room = v4::response::Room::new(data);
    room.bump_stamp = bump_stamp;

    room
}

fn hero_to_stable(hero: msc4186::response::Hero) -> v4::response::Hero {
    let mut result = v4::response::Hero::new(hero.user_id);
    result.displayname = hero.name;
    result.avatar_url = hero.avatar;

    result
}

fn extensions_to_stable(extensions: msc4186::response::Extensions) -> v4::response::Extensions {
    let mut result = v4::response::Extensions::new();

    result.account_data = extensions.account_data;
    result.receipts.rooms = extensions
        .receipts
        .rooms
        .into_iter()
        .filter_map(|(room_id, event)| {
            match event.get_field::<Raw<ReceiptEventContent>>("content") {
                Ok(Some(content)) => Some((room_id, content)),
                Ok(None) => {
                    warn!(?room_id, "Dropping a receipt event without content");
                    None
                }
                Err(error) => {
                    warn!(?room_id, ?error, "Dropping a receipt event that can't be read");
                    None
                }
            }
        })
        .collect();
    result.typing.rooms = extensions
        .typing
        .rooms
        .into_iter()
        .filter_map(|(room_id, event)| match event.get_field::<TypingEventContent>("content") {
            Ok(Some(content)) => Some((room_id, content)),
            Ok(None) => {
                warn!(?room_id, "Dropping a typing event without content");
                None
            }
            Err(error) => {
                warn!(?room_id, ?error, "Dropping a typing event that can't be read");
                None
            }
        })
        .collect();
    result.thread_subscriptions = extensions.thread_subscriptions;
    result.profiles = extensions.profiles;

    #[cfg(feature = "unstable-msc4354")]
    {
        result.sticky_events = extensions.sticky_events;
    }

    result
}

#[cfg(test)]
mod tests {
    use assert_matches::assert_matches;
    use ruma::{
        JsOption,
        api::client::sync::sync_events::{msc4186, v4},
        assign, owned_mxc_uri, owned_room_id, owned_user_id,
        serde::Raw,
        uint,
    };
    use serde_json::json;

    use super::response_to_stable;

    #[test]
    fn test_full_room() {
        let room_id = owned_room_id!("!r0:matrix.org");
        let event = Raw::from_json_string(
            json!({
                "type": "m.room.name",
                "state_key": "",
                "content": { "name": "Room" },
                "event_id": "$name",
                "sender": "@alice:matrix.org",
                "origin_server_ts": 1,
            })
            .to_string(),
        )
        .unwrap();

        let room = assign!(msc4186::response::Room::new(), {
            name: Some("Room".to_owned()),
            avatar: JsOption::Null,
            initial: Some(true),
            is_dm: Some(false),
            required_state: vec![event],
            prev_batch: Some("prev".to_owned()),
            limited: true,
            joined_count: Some(uint!(2)),
            invited_count: Some(uint!(1)),
            num_live: Some(uint!(3)),
            bump_stamp: Some(uint!(42)),
            heroes: Some(vec![assign!(
                msc4186::response::Hero::new(owned_user_id!("@bob:matrix.org")),
                { name: Some("Bob".to_owned()), avatar: Some(owned_mxc_uri!("mxc://matrix.org/bob")) }
            )]),
        });
        let mut response = msc4186::Response::new("pos".to_owned());
        response.rooms.insert(room_id.clone(), room);
        response.lists.insert(
            "all".to_owned(),
            assign!(msc4186::response::List::default(), { count: uint!(7) }),
        );

        let response = response_to_stable(response);

        assert_eq!(response.pos, "pos");
        assert_eq!(response.lists["all"].count, uint!(7));

        let room = &response.rooms[&room_id];
        assert_eq!(room.bump_stamp, Some(uint!(42)));
        assert!(room.membership.is_none());

        assert_matches!(&room.data, v4::response::RoomData::Full(data) => {
            assert_eq!(data.name, JsOption::Some("Room".to_owned()));
            assert_eq!(data.avatar, JsOption::Null);
            assert!(data.initial);
            assert_eq!(data.is_dm, Some(false));
            assert_eq!(data.required_state.len(), 1);
            assert_matches!(&data.required_state[0], v4::response::RequiredStateEntry::Event(_));
            assert_eq!(data.prev_batch.as_deref(), Some("prev"));
            assert!(data.limited);
            assert_eq!(data.joined_count, Some(uint!(2)));
            assert_eq!(data.invited_count, Some(uint!(1)));
            assert_eq!(data.num_live, Some(uint!(3)));

            let heroes = data.heroes.as_ref().unwrap();
            assert_eq!(heroes.len(), 1);
            assert_eq!(heroes[0].user_id, "@bob:matrix.org");
            assert_eq!(heroes[0].displayname.as_deref(), Some("Bob"));
            assert_eq!(heroes[0].avatar_url.as_deref().map(|uri| uri.as_str()), Some("mxc://matrix.org/bob"));
        });
    }

    #[test]
    fn test_room_without_name() {
        let room_id = owned_room_id!("!r0:matrix.org");
        let mut response = msc4186::Response::new("pos".to_owned());
        response.rooms.insert(room_id.clone(), msc4186::response::Room::new());

        let response = response_to_stable(response);

        assert_matches!(&response.rooms[&room_id].data, v4::response::RoomData::Full(data) => {
            assert!(data.name.is_undefined());
            assert!(!data.initial);
        });
    }

    #[test]
    fn test_invited_room() {
        let room_id = owned_room_id!("!r0:matrix.org");
        let event = Raw::from_json_string(
            json!({
                "type": "m.room.member",
                "state_key": "@alice:matrix.org",
                "content": { "membership": "invite" },
                "sender": "@bob:matrix.org",
            })
            .to_string(),
        )
        .unwrap();

        let mut response = msc4186::Response::new("pos".to_owned());
        response.rooms.insert(
            room_id.clone(),
            assign!(msc4186::response::Room::new(), {
                invite_state: Some(vec![event]),
                bump_stamp: Some(uint!(1)),
            }),
        );

        let response = response_to_stable(response);

        let room = &response.rooms[&room_id];
        assert_eq!(room.bump_stamp, Some(uint!(1)));
        assert_matches!(&room.data, v4::response::RoomData::Stripped(data) => {
            assert_eq!(data.stripped_state.len(), 1);
        });
    }

    #[test]
    fn test_receipts_and_typing() {
        let room_id = owned_room_id!("!r0:matrix.org");
        let broken_room_id = owned_room_id!("!r1:matrix.org");

        let mut response = msc4186::Response::new("pos".to_owned());
        response.extensions.receipts.rooms.insert(
            room_id.clone(),
            Raw::from_json_string(
                json!({
                    "type": "m.receipt",
                    "content": {
                        "$event": { "m.read": { "@alice:matrix.org": { "ts": 1 } } },
                    },
                })
                .to_string(),
            )
            .unwrap(),
        );
        response.extensions.receipts.rooms.insert(
            broken_room_id.clone(),
            Raw::from_json_string(json!({ "type": "m.receipt" }).to_string()).unwrap(),
        );
        response.extensions.typing.rooms.insert(
            room_id.clone(),
            Raw::from_json_string(
                json!({ "type": "m.typing", "content": { "user_ids": ["@alice:matrix.org"] } })
                    .to_string(),
            )
            .unwrap(),
        );
        response.extensions.typing.rooms.insert(
            broken_room_id,
            Raw::from_json_string(
                json!({ "type": "m.typing", "content": { "user_ids": 42 } }).to_string(),
            )
            .unwrap(),
        );

        let response = response_to_stable(response);

        // The receipt content is kept, the broken receipt is dropped.
        assert_eq!(response.extensions.receipts.rooms.len(), 1);
        assert_eq!(
            response.extensions.receipts.rooms[&room_id].json().get(),
            json!({ "$event": { "m.read": { "@alice:matrix.org": { "ts": 1 } } } }).to_string()
        );

        // The typing content is kept, the broken typing event is dropped.
        assert_eq!(response.extensions.typing.rooms.len(), 1);
        assert_eq!(
            response.extensions.typing.rooms[&room_id].user_ids,
            vec![owned_user_id!("@alice:matrix.org")]
        );
    }

    #[test]
    fn test_to_device_and_e2ee_are_dropped() {
        let mut response = msc4186::Response::new("pos".to_owned());
        response.extensions.to_device = Some(
            assign!(msc4186::response::ToDevice::default(), { next_batch: "next".to_owned() }),
        );
        response.extensions.e2ee.device_unused_fallback_key_types = Some(Vec::new());

        let response = response_to_stable(response);

        assert!(response.extensions.to_device.is_none());
        assert!(response.extensions.e2ee.is_none());
    }
}
