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

use std::collections::{BTreeMap, BTreeSet};

use ruma::{OwnedRoomId, OwnedUserId, UserId, events::StateEventType};

use crate::{RoomMembersUpdate, StateChanges, store::BaseStateStore};

/// Collect the [`RoomMembersUpdate`] of every room from the state events in
/// the given [`StateChanges`].
pub fn collect(state_changes: &StateChanges) -> BTreeMap<OwnedRoomId, RoomMembersUpdate> {
    let mut updates = BTreeMap::new();

    for (room_id, state) in &state_changes.state {
        // The state keys of the member events are the user IDs of the members.
        let user_ids: BTreeSet<OwnedUserId> = state
            .get(&StateEventType::RoomMember)
            .into_iter()
            .flat_map(|member_events| member_events.keys())
            .filter_map(|state_key| UserId::parse(state_key).ok())
            .collect();
        let power_levels_changed = state.contains_key(&StateEventType::RoomPowerLevels);

        if !user_ids.is_empty() || power_levels_changed {
            updates.insert(
                room_id.clone(),
                RoomMembersUpdate::Partial { user_ids, power_levels_changed },
            );
        }
    }

    updates
}

/// Send the given [`RoomMembersUpdate`]s to their rooms.
///
/// This should only be called after the changes have been saved, so that
/// subscribers reading the store see the new state.
pub fn send(updates: BTreeMap<OwnedRoomId, RoomMembersUpdate>, state_store: &BaseStateStore) {
    for (room_id, update) in updates {
        if let Some(room) = state_store.room(&room_id) {
            // An error only means that nobody is subscribed.
            let _ = room.room_member_updates_sender.send(update);
        }
    }
}
