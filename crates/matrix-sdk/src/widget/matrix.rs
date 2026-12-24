// Copyright 2023 The Matrix.org Foundation C.I.C.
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

//! Matrix driver implementation that exposes Matrix functionality
//! that is relevant for the widget API.

use std::collections::BTreeMap;
#[cfg(feature = "unstable-msc4354")]
use std::time::Duration;

use async_stream::stream;
use futures_core::Stream;
#[cfg(feature = "unstable-msc4354")]
use matrix_sdk_base::sticky::StickyEventsUpdate;
use matrix_sdk_base::{
    deserialized_responses::RawAnySyncOrStrippedState,
    media::{MediaFormat, MediaRequestParameters},
    sync::State,
};
#[cfg(feature = "unstable-msc4354")]
use matrix_sdk_common::executor::{AbortOnDrop, spawn};
use ruma::{
    EventId, OwnedDeviceId, OwnedMxcUri, OwnedUserId, RoomId, TransactionId,
    api::client::{
        account::request_openid_token::v3::{Request as OpenIdRequest, Response as OpenIdResponse},
        delayed_events::{self, update_delayed_event::UpdateAction},
        filter::RoomEventFilter,
        to_device::send_event_to_device::v3::Request as RumaToDeviceRequest,
    },
    assign,
    events::{
        AnyMessageLikeEventContent, AnyStateEvent, AnyStateEventContent, AnySyncStateEvent,
        AnySyncTimelineEvent, AnyTimelineEvent, AnyToDeviceEvent, AnyToDeviceEventContent,
        MessageLikeEventType, StateEventType, TimelineEventType, ToDeviceEventType,
        room::MediaSource,
    },
    serde::{Base64, Raw, from_raw_json_value},
    to_device::DeviceIdOrAllDevices,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue as RawJsonValue};
use tokio::sync::{
    broadcast::{Receiver, error::RecvError},
    mpsc::{UnboundedReceiver, unbounded_channel},
};
use tracing::{error, trace, warn};

use super::{
    StateKeySelector,
    machine::{
        RtcLivekitDelegateDelayedLeaveRequest, RtcLivekitDelegateDelayedLeaveResponse,
        RtcLivekitGetTokenRequest, RtcLivekitGetTokenResponse, SendEventResponse,
    },
};
use crate::{
    Error, Result, Room, client::is_internal_to_device_type, event_handler::EventHandlerDropGuard,
    room::MessagesOptions, sync::RoomUpdate, widget::machine::SendToDeviceEventResponse,
};

/// Thin wrapper around a [`Room`] that provides functionality relevant for
/// widgets.
pub(crate) struct MatrixDriver {
    room: Room,
}

impl MatrixDriver {
    /// Creates a new `MatrixDriver` for a given `room`.
    pub(crate) fn new(room: Room) -> Self {
        Self { room }
    }

    /// Requests an OpenID token for the current user.
    pub(crate) async fn get_open_id(&self) -> Result<OpenIdResponse> {
        let user_id = self.room.own_user_id().to_owned();
        self.room
            .client
            .send(OpenIdRequest::new(user_id))
            .await
            .map_err(|error| Error::Http(Box::new(error)))
    }

    /// Fetches the RTC transports advertised by the homeserver.
    ///
    /// This delegates to [`Client::discover_rtc_transports`], so the MSC4143
    /// discovery endpoint is tried first — its result is served from (and
    /// populates) the client's in-memory cache — and the well-known foci are
    /// used as a fallback, unless well-known discovery was disabled with
    /// [`ClientBuilder::disable_well_known_lookup`].
    ///
    /// Returns an error if neither source could provide transports, so that the
    /// widget receives an error response (as opposed to an empty list, which
    /// would be indistinguishable from a homeserver that advertises no
    /// transports).
    ///
    /// [`Client::discover_rtc_transports`]: crate::Client::discover_rtc_transports
    /// [`ClientBuilder::disable_well_known_lookup`]: crate::ClientBuilder::disable_well_known_lookup
    pub(crate) async fn get_rtc_transports(
        &self,
    ) -> Result<Vec<ruma::api::client::rtc::RtcTransport>> {
        self.room
            .client
            .discover_rtc_transports()
            .await
            .map_err(|error| Error::Http(Box::new(error)))?
            .ok_or_else(|| {
                Error::UnknownError("the homeserver does not advertise any RTC transport".into())
            })
    }

    /// Obtains a token to authenticate with a LiveKit SFU on the widget's
    /// behalf, by calling the homeserver's `/rtc/livekit/get_token` endpoint
    /// ([MSC4195]).
    ///
    /// The `slot_id` is passed through unchanged. The host remaps the slot
    /// ID of the room-wide call based on the endpoint it uses (which the widget
    /// cannot determine).
    ///
    /// Errors are forwarded as-is, so that Matrix API errors reach the widget
    /// as `matrix_api_error` details.
    ///
    /// [MSC4195]: https://github.com/matrix-org/matrix-spec-proposals/pull/4195
    pub(crate) async fn get_rtc_livekit_token(
        &self,
        req: RtcLivekitGetTokenRequest,
    ) -> Result<RtcLivekitGetTokenResponse> {
        let RtcLivekitGetTokenRequest { server_name, url, room_id, slot_id, member_id } = req;

        self.room
            .client
            .rtc_livekit_get_token(url, room_id, slot_id, member_id, server_name)
            .await
            .map(Into::into)
            .map_err(|error| Error::Http(Box::new(error)))
    }

    /// Hands the delayed leave event of a MatrixRTC session over to the
    /// homeserver on the widget's behalf, by calling the homeserver's
    /// `/rtc/livekit/delegate_delayed_leave` endpoint ([MSC4195]).
    ///
    /// The `slot_id` is passed through unchanged. The host remaps the slot
    /// ID of the room-wide call based on the endpoint it uses (which the widget
    /// cannot determine).
    ///
    /// Errors are forwarded as-is, so that the widget can detect homeservers
    /// without support for the endpoint (`M_UNRECOGNIZED`).
    ///
    /// [MSC4195]: https://github.com/matrix-org/matrix-spec-proposals/pull/4195
    pub(crate) async fn delegate_rtc_livekit_delayed_leave(
        &self,
        req: RtcLivekitDelegateDelayedLeaveRequest,
    ) -> Result<RtcLivekitDelegateDelayedLeaveResponse> {
        let RtcLivekitDelegateDelayedLeaveRequest { url, room_id, slot_id, member_id, delay_id } =
            req;

        self.room
            .client
            .rtc_livekit_delegate_delayed_leave(url, room_id, slot_id, member_id, delay_id)
            .await
            .map(Into::into)
            .map_err(|error| Error::Http(Box::new(error)))
    }

    /// Reads the latest `limit` events of a given `event_type` from the room's
    /// timeline.
    pub(crate) async fn read_events(
        &self,
        event_type: TimelineEventType,
        state_key: Option<StateKeySelector>,
        limit: u32,
    ) -> Result<Vec<Raw<AnyTimelineEvent>>> {
        let options = assign!(MessagesOptions::backward(), {
            limit: limit.into(),
            filter: assign!(RoomEventFilter::default(), {
                types: Some(vec![event_type.to_string()])
            }),
        });

        let messages = self.room.messages(options).await?;

        Ok(messages
            .chunk
            .into_iter()
            .map(|ev| ev.into_raw().cast_unchecked())
            .filter(|ev| match &state_key {
                Some(state_key) => {
                    ev.get_field::<String>("state_key").is_ok_and(|key| match state_key {
                        StateKeySelector::Key(state_key) => {
                            key.is_some_and(|key| &key == state_key)
                        }
                        StateKeySelector::Any => key.is_some(),
                    })
                }
                None => true,
            })
            .collect())
    }

    /// Reads the current values of the room state entries matching the given
    /// `event_type` and `state_key` selections.
    pub(crate) async fn read_state(
        &self,
        event_type: StateEventType,
        state_key: &StateKeySelector,
    ) -> Result<Vec<Raw<AnyStateEvent>>> {
        let room_id = self.room.room_id();
        let convert = |sync_or_stripped_state| match sync_or_stripped_state {
            RawAnySyncOrStrippedState::Sync(ev) => Some(attach_room_id_state(&ev, room_id)),
            RawAnySyncOrStrippedState::Stripped(_) => {
                error!("MatrixDriver can't operate in invited rooms");
                None
            }
        };

        let events = match state_key {
            StateKeySelector::Key(state_key) => self
                .room
                .get_state_event(event_type, state_key)
                .await?
                .and_then(convert)
                .into_iter()
                .collect(),
            StateKeySelector::Any => {
                let events = self.room.get_state_events(event_type).await?;
                events.into_iter().filter_map(convert).collect()
            }
        };

        Ok(events)
    }

    pub(crate) async fn download_attachment(&self, mxc_uri: OwnedMxcUri) -> Result<Base64> {
        let req = MediaRequestParameters {
            source: MediaSource::Plain(mxc_uri.to_owned()),
            format: MediaFormat::File,
        };
        let response = self.room.client().media().get_media_content(&req, true).await?;
        Ok(Base64::new(response))
    }

    /// Sends the given `event` to the room.
    ///
    /// This method allows the widget machine to handle widget requests by
    /// providing a unified, high-level widget-specific API for sending events
    /// to the room.
    ///
    /// With a `sticky_duration`, the event is sent as a sticky event as per
    /// [MSC4354](https://github.com/matrix-org/matrix-spec-proposals/pull/4354).
    /// Only message-like events can be sticky.
    pub(crate) async fn send(
        &self,
        event_type: TimelineEventType,
        state_key: Option<String>,
        content: Box<RawJsonValue>,
        delayed_event_parameters: Option<delayed_events::DelayParameters>,
        #[cfg(feature = "unstable-msc4354")] sticky_duration: Option<Duration>,
    ) -> Result<SendEventResponse> {
        let type_str = event_type.to_string();

        if event_type == TimelineEventType::RoomRedaction
            && let Some(redacts) = from_raw_json_value::<Value, serde_json::Error>(&content)
                .ok()
                .and_then(|b| b["redacts"].as_str().and_then(|s| EventId::parse(s).ok()))
        {
            return Ok(SendEventResponse::from_event_id(
                self.room.redact(&redacts, None, None).await?.event_id,
            ));
        }

        Ok(match (state_key, delayed_event_parameters) {
            (None, None) => {
                let request = self.room.send_raw(&type_str, content);
                #[cfg(feature = "unstable-msc4354")]
                let request = match sticky_duration {
                    Some(duration) => request.with_sticky_duration(duration),
                    None => request,
                };
                SendEventResponse::from_event_id(request.await?.response.event_id)
            }

            (Some(key), None) => SendEventResponse::from_event_id(
                self.room.send_state_event_raw(&type_str, &key, content).await?.event_id,
            ),

            (None, Some(delayed_event_parameters)) => {
                #[cfg(feature = "unstable-msc4354")]
                if let Some(sticky_duration) = sticky_duration {
                    let delayed_events::DelayParameters::Timeout { timeout } =
                        delayed_event_parameters
                    else {
                        return Err(Error::UnknownError(
                            "Unsupported delay parameters for a sticky event".into(),
                        ));
                    };
                    let response = self
                        .room
                        .send_raw(&type_str, content)
                        .with_sticky_duration(sticky_duration)
                        .into_delayed(timeout)
                        .await?;
                    return Ok(response.into());
                }

                let r = delayed_events::delayed_message_event::msc4140::Request::new_raw(
                    self.room.room_id().to_owned(),
                    TransactionId::new(),
                    MessageLikeEventType::from(type_str),
                    delayed_event_parameters,
                    Raw::<AnyMessageLikeEventContent>::from_json(content),
                );
                self.room.client.send(r).await.map(|r| r.into())?
            }

            (Some(key), Some(delayed_event_parameters)) => {
                let r = delayed_events::delayed_state_event::msc4140::Request::new_raw(
                    self.room.room_id().to_owned(),
                    key,
                    StateEventType::from(type_str),
                    delayed_event_parameters,
                    Raw::<AnyStateEventContent>::from_json(content),
                );
                self.room.client.send(r).await.map(|r| r.into())?
            }
        })
    }

    /// Send a request to the `/delayed_events`` endpoint
    /// ([MSC4140](https://github.com/matrix-org/matrix-spec-proposals/pull/4140))
    /// This can be used to refresh cancel or send a Delayed Event (An Event
    /// that is send ahead of time to the homeserver and gets distributed once
    /// it times out.)
    pub(crate) async fn update_delayed_event(
        &self,
        delay_id: String,
        action: UpdateAction,
    ) -> Result<delayed_events::update_delayed_event::msc4140_v1::Response> {
        let r = delayed_events::update_delayed_event::msc4140_v1::Request::new(delay_id, action);
        self.room.client.send(r).await.map_err(|error| Error::Http(Box::new(error)))
    }

    /// Reads the sticky events ([MSC4354]) that are currently live in the
    /// room.
    ///
    /// [MSC4354]: https://github.com/matrix-org/matrix-spec-proposals/pull/4354
    #[cfg(feature = "unstable-msc4354")]
    pub(crate) fn read_sticky_events(&self) -> Vec<Raw<AnyTimelineEvent>> {
        let room_id = self.room.room_id();
        self.room
            .sticky_events()
            .live()
            .iter()
            .map(|event| attach_room_id(event.raw(), room_id))
            .collect()
    }

    /// Starts forwarding new room events. Once the returned `EventReceiver` is
    /// dropped, forwarding will be stopped.
    pub(crate) fn events(&self) -> EventReceiver<Raw<AnyTimelineEvent>> {
        let (tx, rx) = unbounded_channel();
        let room_id = self.room.room_id().to_owned();

        #[cfg(feature = "unstable-msc4354")]
        let sticky_forwarder = {
            let room = self.room.clone();
            let mut updates = room.sticky_events().subscribe();
            let tx = tx.clone();

            AbortOnDrop::new(spawn(async move {
                loop {
                    let events = match updates.recv().await {
                        Ok(StickyEventsUpdate { added, updated, removed }) => added
                            .into_iter()
                            .chain(updated)
                            .chain(removed.into_iter().filter_map(|removal| removal.tombstone))
                            .collect(),
                        Err(RecvError::Lagged(_)) => room.sticky_events().unexpired(),
                        Err(RecvError::Closed) => return,
                    };

                    for event in events {
                        if tx.send(attach_room_id(event.raw(), room.room_id())).is_err() {
                            return;
                        }
                    }
                }
            }))
        };

        let handle = self.room.add_event_handler(move |raw: Raw<AnySyncTimelineEvent>| {
            // The sticky events the map tracks are forwarded from the map.
            #[cfg(feature = "unstable-msc4354")]
            let forward = !matrix_sdk_base::sticky::is_tracked(&raw);
            #[cfg(not(feature = "unstable-msc4354"))]
            let forward = true;

            if forward {
                let _ = tx.send(attach_room_id(&raw, &room_id));
            }
            async {}
        });
        let drop_guard = self.room.client().event_handler_drop_guard(handle);

        // The receiver will get a combination of state and message like events.
        // These always come from the timeline (rather than the state section of
        // the sync).
        EventReceiver {
            rx,
            _drop_guard: drop_guard,
            #[cfg(feature = "unstable-msc4354")]
            _sticky_forwarder: sticky_forwarder,
        }
    }

    /// Starts forwarding new updates to room state.
    pub(crate) fn state_updates(&self) -> StateUpdateReceiver {
        StateUpdateReceiver { room_updates: self.room.subscribe_to_updates() }
    }

    /// Starts forwarding new to-device messages. Once the returned stream is
    /// dropped, forwarding will be stopped.
    pub(crate) fn to_device_events(&self) -> impl Stream<Item = Raw<AnyToDeviceEvent>> + use<> {
        let room = self.room.clone();
        // Every custom to-device type: the widget machine filters by
        // capability. The SDK's internal crypto traffic is already left out.
        let messages = room.client().subscribe_to_custom_to_device_messages(vec![]);

        stream! {
            for await message in messages {
                let room_id = room.room_id();

                // Encryption can be enabled after the widget has been
                // instantiated, we want to keep track of the latest status
                let room_encrypted = room
                    .latest_encryption_state()
                    .await
                    .map(|s| s.is_encrypted())
                    // Default consider encrypted
                    .unwrap_or(true);

                // Whether the to-device message reached us encrypted.
                // `encryption_info` is `Some(..)` only when the message arrived
                // as `m.room.encrypted` and was successfully Olm-decrypted by
                // the SDK; clear messages carry `None`.
                let encrypted = message.encryption_info.is_some();

                if room_encrypted && !encrypted {
                    // The room is encrypted so the to-device traffic should be too.
                    warn!(
                        ?room_id,
                        "Received to-device event in clear for a widget in an e2e room, dropping."
                    );
                    continue;
                }

                // There are no per-room specific decryption settings (trust
                // requirements), so we can just send it to the widget.

                // The raw to-device event contains more fields than the widget
                // needs, so we clean it up to only type/content/sender and add
                // the MSC3819 `encrypted` flag. It is ok to forward an
                // encrypted to-device message even if the room is clear, so
                // both cases go through the same path.
                #[derive(Deserialize, Serialize)]
                struct CleanEventHelper<'a> {
                    #[serde(rename = "type")]
                    event_type: String,
                    #[serde(borrow)]
                    content: &'a RawJsonValue,
                    sender: String,
                    // Never populated from the wire: it is always overwritten
                    // with the value the SDK computed, so a remote sender
                    // cannot spoof it. (MSC3819 puts this flag in the event's
                    // top-level namespace, this is not ideal; ignoring any
                    // inbound value is the safe handling)
                    #[serde(skip_deserializing)]
                    encrypted: bool,
                }

                let clean_event = serde_json::from_str::<CleanEventHelper<'_>>(message.raw.json().get())
                    .map(|mut clean_event_helper| {
                        // Important, always set the `encrypted` flag based on encryption_info
                        clean_event_helper.encrypted = encrypted;
                        clean_event_helper
                    })
                    .and_then(|clean_event_helper| {
                        serde_json::value::to_raw_value(&clean_event_helper)
                    });

                match clean_event {
                    Ok(clean_event) => yield Raw::from_json(clean_event),
                    Err(err) => {
                        warn!(?room_id, "Unable to process to-device message for widget: {err}")
                    }
                }
            }
        }
    }

    /// If the room the widget is in is encrypted, then the to-device message
    /// will be encrypted. If one of the named devices does not exist, then the
    /// call will fail with an error.
    pub(crate) async fn send_to_device(
        &self,
        event_type: ToDeviceEventType,
        messages: BTreeMap<
            OwnedUserId,
            BTreeMap<DeviceIdOrAllDevices, Raw<AnyToDeviceEventContent>>,
        >,
    ) -> Result<SendToDeviceEventResponse> {
        // TODO: block this at the negotiation stage, no reason to let widget
        // believe they can do that
        if is_internal_to_device_type(&event_type) {
            warn!("Widget tried to send internal to-device message <{}>, ignoring", event_type);
            // Silently return a success response, the widget will not receive
            // the message
            return Ok(Default::default());
        }

        let client = self.room.client();

        let room_encrypted = self
            .room
            .latest_encryption_state()
            .await
            .map(|s| s.is_encrypted())
            // Default consider encrypted
            .unwrap_or(true);

        if !room_encrypted {
            // Send in clear, as a single request.
            let request = RumaToDeviceRequest::new_raw(event_type, TransactionId::new(), messages);
            client.send(request).await?;
            return Ok(Default::default());
        }

        trace!("Sending to-device message in encrypted room <{}>", self.room.room_id());

        // The widget-api uses a [user -> device -> content] map, but the SDK
        // API sends a given content to multiple recipients. Let's convert the
        // [user -> device -> content] to a [content -> user -> devices] map so
        // that each distinct content is encrypted and sent once.
        let mut content_to_recipients_map: BTreeMap<
            &str,
            BTreeMap<OwnedUserId, Vec<DeviceIdOrAllDevices>>,
        > = BTreeMap::new();

        for (user_id, device_map) in messages.iter() {
            for (device_id, content) in device_map.iter() {
                content_to_recipients_map
                    .entry(content.json().get())
                    .or_default()
                    .entry(user_id.clone())
                    .or_default()
                    .push(device_id.to_owned());
            }
        }

        let mut failures: BTreeMap<OwnedUserId, Vec<OwnedDeviceId>> = BTreeMap::new();

        for (content, recipients) in content_to_recipients_map {
            let content_failures = client
                .send_encrypted_to_device(
                    &event_type,
                    recipients,
                    Raw::from_json_string(content.to_owned())?,
                )
                .await?;

            for (user_id, device_ids) in content_failures {
                failures.entry(user_id).or_default().extend(device_ids);
            }
        }

        let failures = failures
            .into_iter()
            .map(|(u, list_of_devices)| {
                (u.into(), list_of_devices.into_iter().map(|d| d.into()).collect())
            })
            .collect();

        Ok(SendToDeviceEventResponse { failures })
    }
}

/// A simple entity that wraps an `UnboundedReceiver` along with the drop guard
/// for the room event handler.
pub(crate) struct EventReceiver<E> {
    rx: UnboundedReceiver<E>,
    _drop_guard: EventHandlerDropGuard,
    /// The task forwarding the sticky events of the room. Stopped on
    /// drop.
    #[cfg(feature = "unstable-msc4354")]
    _sticky_forwarder: AbortOnDrop<()>,
}

impl<T> EventReceiver<T> {
    pub(crate) async fn recv(&mut self) -> Option<T> {
        self.rx.recv().await
    }
}

/// A simple entity that wraps an `UnboundedReceiver` for the room state update
/// handler.
pub(crate) struct StateUpdateReceiver {
    room_updates: Receiver<RoomUpdate>,
}

impl StateUpdateReceiver {
    pub(crate) async fn recv(&mut self) -> Result<Vec<Raw<AnyStateEvent>>, RecvError> {
        loop {
            match self.room_updates.recv().await? {
                RoomUpdate::Joined { room, updates } => {
                    let state_events = match updates.state {
                        State::Before(events) => events,
                        State::After(events) => events,
                    };

                    if !state_events.is_empty() {
                        return Ok(state_events
                            .into_iter()
                            .map(|ev| attach_room_id_state(&ev, room.room_id()))
                            .collect());
                    }
                }
                _ => {
                    error!("MatrixDriver can only operate in joined rooms");
                    return Err(RecvError::Closed);
                }
            }
        }
    }
}

fn attach_room_id(raw_ev: &Raw<AnySyncTimelineEvent>, room_id: &RoomId) -> Raw<AnyTimelineEvent> {
    let mut ev_obj =
        raw_ev.deserialize_as_unchecked::<BTreeMap<String, Box<RawJsonValue>>>().unwrap();
    ev_obj.insert("room_id".to_owned(), serde_json::value::to_raw_value(room_id).unwrap());
    Raw::new(&ev_obj).unwrap().cast_unchecked()
}

fn attach_room_id_state(raw_ev: &Raw<AnySyncStateEvent>, room_id: &RoomId) -> Raw<AnyStateEvent> {
    attach_room_id(raw_ev.cast_ref(), room_id).cast_unchecked()
}

#[cfg(test)]
mod tests {
    use insta;
    use ruma::{events::AnyTimelineEvent, room_id, serde::Raw};
    use serde_json::{Value, json};

    use super::attach_room_id;

    #[test]
    fn test_add_room_id_to_raw() {
        let raw = Raw::new(&json!({
            "type": "m.room.message",
            "event_id": "$1676512345:example.org",
            "sender": "@user:example.org",
            "origin_server_ts": 1676512345,
            "content": {
                "msgtype": "m.text",
                "body": "Hello world"
            }
        }))
        .unwrap()
        .cast_unchecked();
        let room_id = room_id!("!my_id:example.org");
        let new = attach_room_id(&raw, room_id);

        insta::with_settings!({prepend_module_to_snapshot => false}, {
            insta::assert_json_snapshot!(new.deserialize_as::<Value>().unwrap());
        });

        let attached: AnyTimelineEvent = new.deserialize().unwrap();
        assert_eq!(attached.room_id(), room_id);
    }

    #[test]
    fn test_add_room_id_to_raw_override() {
        // What would happen if there is already a room_id in the raw content?
        // Ensure it is overridden with the given value
        let raw = Raw::new(&json!({
            "type": "m.room.message",
            "event_id": "$1676512345:example.org",
            "room_id": "!override_me:example.org",
            "sender": "@user:example.org",
            "origin_server_ts": 1676512345,
            "content": {
                "msgtype": "m.text",
                "body": "Hello world"
            }
        }))
        .unwrap()
        .cast_unchecked();
        let room_id = room_id!("!my_id:example.org");
        let new = attach_room_id(&raw, room_id);

        insta::with_settings!({prepend_module_to_snapshot => false}, {
            insta::assert_json_snapshot!(new.deserialize_as::<Value>().unwrap());
        });

        let attached: AnyTimelineEvent = new.deserialize().unwrap();
        assert_eq!(attached.room_id(), room_id);
    }

    #[cfg(feature = "unstable-msc4354")]
    #[matrix_sdk_test::async_test]
    async fn test_sticky_events_are_read_and_forwarded_from_the_map() {
        use std::time::Duration;

        use matrix_sdk_base::RequestedRequiredStates;
        use ruma::{
            OwnedEventId, OwnedRoomId, api::client::sync::sync_events::msc4186 as http,
            events::AnySyncTimelineEvent,
        };

        use super::MatrixDriver;
        use crate::test_utils::logged_in_client;

        fn event(event_id: &str, event_type: &str, content: Value) -> Raw<AnySyncTimelineEvent> {
            serde_json::from_value(json!({
                "type": event_type,
                "sender": "@alice:example.org",
                "event_id": event_id,
                "origin_server_ts": 1,
                "content": content,
            }))
            .unwrap()
        }

        /// A sticky `m.rtc.member` event, sticky for 10 minutes from now.
        fn sticky_event(event_id: &str, content: Value) -> Raw<AnySyncTimelineEvent> {
            serde_json::from_value(json!({
                "type": "m.rtc.member",
                "sender": "@alice:example.org",
                "event_id": event_id,
                "origin_server_ts": 1,
                "content": content,
                "msc4354_sticky": { "duration_ms": 600_000 },
                "unsigned": { "msc4354_sticky_duration_ttl_ms": 600_000 },
            }))
            .unwrap()
        }

        fn response(
            room_id: &ruma::RoomId,
            timeline: Vec<Raw<AnySyncTimelineEvent>>,
        ) -> http::Response {
            let mut room = http::response::Room::new();
            room.timeline = timeline;
            let mut response = http::Response::new("5".to_owned());
            response.rooms.insert(room_id.to_owned(), room);
            response
        }

        let client = logged_in_client(None).await;
        let room_id = room_id!("!room:example.org");
        let membership = json!({ "msc4354_sticky_key": "slot", "application": "m.call" });

        // A sticky event of the timeline lands in the map of the room.
        client
            .process_sliding_sync_test_helper(
                &response(room_id, vec![sticky_event("$alice", membership.clone())]),
                &RequestedRequiredStates::default(),
            )
            .await
            .unwrap();

        let room = client.get_room(room_id).unwrap();
        let driver = MatrixDriver::new(room.clone());

        // The live sticky events are read from the map, with the room ID
        // attached.
        let live = driver.read_sticky_events();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].get_field::<OwnedEventId>("event_id").unwrap().unwrap(), "$alice");
        assert_eq!(live[0].get_field::<OwnedRoomId>("room_id").unwrap().unwrap(), room_id);

        let mut events = driver.events();

        // A regular event, a replacing sticky event and a removal come down the
        // next sync.
        client
            .process_sliding_sync_test_helper(
                &response(
                    room_id,
                    vec![
                        event(
                            "$hello",
                            "m.room.message",
                            json!({ "body": "hi", "msgtype": "m.text" }),
                        ),
                        sticky_event("$alice2", membership),
                        sticky_event("$alice3", json!({ "msc4354_sticky_key": "slot" })),
                    ],
                ),
                &RequestedRequiredStates::default(),
            )
            .await
            .unwrap();

        // Each one is forwarded exactly once.
        let mut forwarded = Vec::new();
        for _ in 0..3 {
            let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .expect("an event should be forwarded")
                .unwrap();
            forwarded.push(event.get_field::<OwnedEventId>("event_id").unwrap().unwrap());
        }
        forwarded.sort();
        assert_eq!(forwarded, ["$alice2", "$alice3", "$hello"]);
        assert!(tokio::time::timeout(Duration::from_millis(200), events.recv()).await.is_err());

        // The removal left the map without a live event, only the unexpired
        // tombstone.
        assert!(room.sticky_events().live().is_empty());
        let unexpired = room.sticky_events().unexpired();
        assert_eq!(unexpired.len(), 1);
        assert_eq!(unexpired[0].event_id, "$alice3");
    }
}
