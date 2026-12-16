use std::time::Duration;

use anyhow::Result;
use matrix_sdk::{
    EncryptionState, ThreadingSupport,
    ruma::{
        api::client::room::{create_room::v3::Request as CreateRoomRequest, get_room_event},
        events::{
            InitialStateEvent,
            room::{encryption::RoomEncryptionEventContent, message::RoomMessageEventContent},
        },
        serde::Raw,
    },
    send_queue::RoomSendQueueUpdate,
    timeout::timeout,
};
use matrix_sdk_ui::{
    sync_service::SyncService,
    timeline::{RoomExt, TimelineFocus},
};
use tracing::info;

use crate::helpers::TestClientBuilder;

/// How many times we create a fresh room and send into it. The bug is a race
/// between room creation and the sliding sync loop, so a single attempt isn't
/// reliable enough to catch it.
const ITERATIONS: usize = 10;

/// A message sent through the timeline into a freshly created room, which had
/// encryption enabled via `initial_state`, must never reach the server
/// unencrypted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_message_in_newly_created_encrypted_room_is_encrypted() -> Result<()> {
    for i in 0..ITERATIONS {
        let threading = ThreadingSupport::Enabled { with_subscriptions: false };

        let alice = TestClientBuilder::new("alice")
            .use_sqlite()
            .enable_threading_support(threading)
            .build()
            .await?;
        let bob = TestClientBuilder::new("bob")
            .use_sqlite()
            .enable_threading_support(threading)
            .build()
            .await?;

        let alice_sync = SyncService::builder(alice.clone()).with_offline_mode().build().await?;
        let bob_sync = SyncService::builder(bob.clone()).with_offline_mode().build().await?;
        alice_sync.start().await;
        bob_sync.start().await;

        let encryption = InitialStateEvent::new(
            Default::default(),
            RoomEncryptionEventContent::with_recommended_defaults(),
        );
        let mut request = CreateRoomRequest::new();
        request.invite = vec![bob.user_id().unwrap().to_owned()];
        request.initial_state = vec![Raw::new(&encryption)?.cast()];

        let room = alice.create_room(request).await?;
        let room_id = room.room_id().to_owned();

        // The room should be marked as encrypted immediately.
        assert_eq!(room.encryption_state(), EncryptionState::Encrypted);

        bob.join_room_by_id(&room_id).await?;

        alice_sync.room_list_service().set_room_subscriptions(&[&room_id]).await;

        let timeline = room
            .timeline_builder()
            .with_focus(TimelineFocus::Live { hide_threaded_events: true })
            .build()
            .await?;

        let (_, mut send_queue_updates) = room.send_queue().subscribe().await?;

        let marker = format!("leak-probe-{i}");
        timeline.send(RoomMessageEventContent::text_plain(&marker).into()).await?;

        let event_id = timeout(
            async {
                loop {
                    match send_queue_updates.recv().await.expect("send queue closed") {
                        RoomSendQueueUpdate::SentEvent { event_id, .. } => break event_id,
                        RoomSendQueueUpdate::SendError { error, .. } => {
                            panic!("failed to send the event: {error}")
                        }
                        _ => {}
                    }
                }
            },
            Duration::from_secs(10),
        )
        .await
        .expect("the event should have been sent in time");

        // Fetch the event as the server stored it, bypassing any decryption.
        let response =
            alice.send(get_room_event::v3::Request::new(room_id.clone(), event_id)).await?;
        let event_type = response.event.get_field::<String>("type")?;
        let contains_plaintext = response.event.json().get().contains(&marker);

        info!(
            iteration = i,
            ?event_type,
            contains_plaintext,
            encryption_state = ?room.encryption_state(),
            "Checked the event on the server"
        );

        assert_eq!(
            event_type.as_deref(),
            Some("m.room.encrypted"),
            "iteration {i}: the message was sent unencrypted into an encrypted room"
        );
        assert!(!contains_plaintext, "iteration {i}: the server saw the plaintext body");

        alice_sync.stop().await;
        bob_sync.stop().await;
    }

    Ok(())
}
