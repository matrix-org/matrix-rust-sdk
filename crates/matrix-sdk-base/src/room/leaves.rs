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

use std::{collections::HashMap, sync::Arc};

use matrix_sdk_common::locks::Mutex;
use ruma::{OwnedRoomId, RoomId};

/// A point in time, to know whether a room was left since.
///
/// Get one with [`BaseClient::leave_marker`] before sending a request to join a
/// room, and give it to [`BaseClient::room_joined_unless_left`] once the
/// homeserver has responded.
///
/// [`BaseClient::leave_marker`]: crate::BaseClient::leave_marker
/// [`BaseClient::room_joined_unless_left`]: crate::BaseClient::room_joined_unless_left
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LeaveMarker(u64);

/// Remembers when each room was last left, since the client was created.
///
/// This is keyed by room ID, rather than being a part of [`Room`], because it
/// must outlive the [`Room`] when it's forgotten.
///
/// [`Room`]: super::Room
#[derive(Clone, Debug, Default)]
pub(crate) struct LeaveTracker(Arc<Mutex<LeaveTrackerInner>>);

#[derive(Debug, Default)]
struct LeaveTrackerInner {
    /// The number of leaves recorded so far, in all the rooms.
    count: u64,
    /// The value of `count` after the last leave of each room.
    last_leaves: HashMap<OwnedRoomId, u64>,
}

impl LeaveTracker {
    /// Record that we left the given room.
    pub(crate) fn record(&self, room_id: &RoomId) {
        let mut inner = self.0.lock();
        inner.count += 1;
        let count = inner.count;
        inner.last_leaves.insert(room_id.to_owned(), count);
    }

    /// Get a marker for the current point in time.
    pub(crate) fn marker(&self) -> LeaveMarker {
        LeaveMarker(self.0.lock().count)
    }

    /// Whether we left the given room since we got the given marker.
    pub(crate) fn has_left_since(&self, room_id: &RoomId, marker: LeaveMarker) -> bool {
        self.0.lock().last_leaves.get(room_id).is_some_and(|last_leave| *last_leave > marker.0)
    }
}

#[cfg(test)]
mod tests {
    use ruma::room_id;

    use super::LeaveTracker;

    #[test]
    fn test_leave_tracker() {
        let tracker = LeaveTracker::default();
        let room_a = room_id!("!a:example.org");
        let room_b = room_id!("!b:example.org");

        let before = tracker.marker();
        assert!(!tracker.has_left_since(room_a, before));

        tracker.record(room_a);
        let between = tracker.marker();
        tracker.record(room_b);

        assert!(tracker.has_left_since(room_a, before));
        assert!(!tracker.has_left_since(room_a, between));
        assert!(tracker.has_left_since(room_b, before));
        assert!(tracker.has_left_since(room_b, between));
        assert!(!tracker.has_left_since(room_b, tracker.marker()));

        // Leaving again counts too.
        tracker.record(room_a);
        assert!(tracker.has_left_since(room_a, between));
    }
}
