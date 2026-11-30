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

//! Regression tests for the long-lived timeline tasks.

use std::time::Duration;

use futures_util::StreamExt as _;
use matrix_sdk::test_utils::mocks::MatrixMockServer;
use matrix_sdk_test::{JoinedRoomBuilder, async_test, event_factory::EventFactory};
use ruma::{room_id, user_id};
use tokio::time::timeout;

use crate::timeline::{
    TimelineController, TimelineFocus, controller::TimelineSettings,
    subscriber::TimelineSubscriber, tasks::room_event_cache_updates_task,
};

async fn event_count(controller: &TimelineController) -> usize {
    controller.items().await.iter().filter(|item| item.as_event().is_some()).count()
}

/// Waits until the timeline contains at least `expected` events, using
/// `subscriber` to be notified of timeline updates, and returns the event
/// count. Panics if this doesn't happen in a reasonable amount of time.
async fn wait_for_event_count(
    controller: &TimelineController,
    subscriber: &mut TimelineSubscriber,
    expected: usize,
) -> usize {
    let wait = async {
        loop {
            let count = event_count(controller).await;
            if count >= expected {
                return count;
            }
            subscriber.next().await.expect("the timeline subscriber must not be closed");
        }
    };

    match timeout(Duration::from_secs(5), wait).await {
        Ok(count) => count,
        Err(_) => panic!(
            "timed out waiting for {expected} events, the timeline has {}",
            event_count(controller).await
        ),
    }
}

/// After a subscriber has lagged, the update task resets the timeline with the
/// events currently in the cache. It must also start listening again from that
/// point, otherwise the buffered updates are applied a second time and events
/// appear twice in the timeline.
#[async_test]
async fn test_lagged_room_cache_subscriber_does_not_replay_updates() {
    const MESSAGE_COUNT: usize = 40;

    let server = MatrixMockServer::new().await;
    let client = server.client_builder().build().await;
    let room_id = room_id!("!lagged:example.org");
    let room = server.sync_joined_room(&client, room_id).await;

    let event_cache = client.event_cache().expect("the event cache must be enabled");
    let (room_event_cache, _drop_handle) = event_cache.room(room_id).await.unwrap();
    let (initial_events, lagged_subscriber) = room_event_cache.subscribe().await.unwrap();
    assert!(initial_events.is_empty());

    let focus = TimelineFocus::Live { hide_threaded_events: false };
    let controller = TimelineController::new(
        room,
        &focus,
        event_cache,
        None,
        None,
        false,
        TimelineSettings::default(),
    )
    .await
    .unwrap();
    controller.init_focus(initial_events).await.unwrap();

    // The room update channel holds 32 updates. Don't consume the subscriber
    // while pushing more updates than that, so its first `recv()` returns
    // `RecvError::Lagged`.
    let factory = EventFactory::new().room(room_id).sender(user_id!("@alice:example.org"));
    for i in 0..MESSAGE_COUNT {
        server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(room_id)
                    .add_timeline_event(factory.text_msg(format!("message {i}")).into_raw_sync()),
            )
            .await;
    }

    // Subscribe before spawning the task so no timeline update can be missed.
    let (_, mut subscriber) = controller.subscribe().await;

    let task = matrix_sdk_common::executor::spawn(room_event_cache_updates_task(
        room_event_cache,
        controller.clone(),
        lagged_subscriber,
        focus,
    ));

    // The lagged task must reload all cached events, without duplicating any.
    let count = wait_for_event_count(&controller, &mut subscriber, MESSAGE_COUNT).await;
    assert_eq!(
        count, MESSAGE_COUNT,
        "the reset timeline must contain each cached event exactly once"
    );

    // Updates sent after the resubscription must be applied exactly once too.
    server
        .sync_room(
            &client,
            JoinedRoomBuilder::new(room_id)
                .add_timeline_event(factory.text_msg("after the lag").into_raw_sync()),
        )
        .await;

    let expected_count = MESSAGE_COUNT + 1;
    let count = wait_for_event_count(&controller, &mut subscriber, expected_count).await;
    assert_eq!(count, expected_count, "an update after the reset must not be replayed");

    task.abort();
}
