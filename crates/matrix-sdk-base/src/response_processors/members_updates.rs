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
use tracing::warn;

use crate::{
    RoomMembersUpdate, StateChanges,
    store::{BaseStateStore, StateStoreExt as _},
};

/// Collect the [`RoomMembersUpdate`] of every room from the state events and
/// the global profiles in the given [`StateChanges`].
pub async fn collect(
    state_changes: &StateChanges,
    state_store: &BaseStateStore,
) -> BTreeMap<OwnedRoomId, RoomMembersUpdate> {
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

    if !state_changes.global_profiles.is_empty() {
        // Only look at the rooms someone is listening to, to avoid reading the
        // member events of every room.
        for room in state_store.rooms() {
            if room.room_member_updates_sender.receiver_count() == 0 {
                continue;
            }

            for user_id in state_changes.global_profiles.keys() {
                match state_store.get_member_event(room.room_id(), user_id).await {
                    Ok(Some(_)) => {
                        let update =
                            updates.entry(room.room_id().to_owned()).or_insert_with(|| {
                                RoomMembersUpdate::Partial {
                                    user_ids: BTreeSet::new(),
                                    power_levels_changed: false,
                                }
                            });
                        if let RoomMembersUpdate::Partial { user_ids, .. } = update {
                            user_ids.insert(user_id.clone());
                        }
                    }
                    Ok(None) => {}
                    Err(error) => warn!(%user_id, "Failed to read the member event: {error}"),
                }
            }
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
