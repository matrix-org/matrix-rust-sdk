// Copyright 2024 The Matrix.org Foundation C.I.C.
// Copyright 2024 Hanadi Tamimi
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

//! High-level pusher API.

use ruma::api::client::push::{PusherIds, set_pusher};

use crate::{Client, Result};

/// A high-level API to interact with the pusher API.
///
/// All the methods in this struct send a request to the homeserver.
#[derive(Debug, Clone)]
pub struct Pusher {
    /// The underlying HTTP client.
    client: Client,
}

impl Pusher {
    pub(crate) fn new(client: Client) -> Self {
        Self { client }
    }

    /// Sets a given pusher.
    pub async fn set(&self, pusher: ruma::api::client::push::Pusher, append: bool) -> Result<()> {
        let mut request = set_pusher::v3::Request::post(pusher);
        if let set_pusher::v3::PusherAction::Post(data) = &mut request.action {
            data.append = append;
        }
        self.client.send(request).await?;
        Ok(())
    }

    /// Deletes a pusher by its ids
    pub async fn delete(&self, pusher_ids: PusherIds) -> Result<()> {
        let request = set_pusher::v3::Request::delete(pusher_ids);
        self.client.send(request).await?;
        Ok(())
    }
}

// The http mocking library is not supported for wasm32
#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use matrix_sdk_test::async_test;
    use ruma::{
        api::client::push::{PusherIds, PusherInit, PusherKind},
        push::HttpPusherData,
    };
    use serde_json::json;

    use crate::test_utils::mocks::MatrixMockServer;

    fn dummy_pusher() -> PusherInit {
        PusherInit {
            ids: PusherIds::new("pushKey".to_owned(), "app_id".to_owned()),
            app_display_name: "name".to_owned(),
            kind: PusherKind::Http(HttpPusherData::new("dummy".to_owned())),
            lang: "EN".to_owned(),
            device_display_name: "name".to_owned(),
            profile_tag: None,
        }
    }

    #[async_test]
    async fn test_set_pusher() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;

        server.mock_set_pusher().ok().expect(1).mount().await;

        let response = client.pusher().set(dummy_pusher().into(), false).await;

        assert!(response.is_ok());
    }

    #[async_test]
    async fn test_set_pusher_forwards_append_flag() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;

        server
            .mock_set_pusher()
            .body_matches_partial_json(json!({ "append": true }))
            .ok()
            .expect(1)
            .mount()
            .await;

        let response = client.pusher().set(dummy_pusher().into(), true).await;

        assert!(response.is_ok());
    }

    #[async_test]
    async fn test_delete_pusher() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;

        server.mock_set_pusher().ok().expect(1).mount().await;

        // prepare pusher ids
        let pusher_ids = PusherIds::new("pushKey".to_owned(), "app_id".to_owned());

        let response = client.pusher().delete(pusher_ids).await;

        assert!(response.is_ok());
    }
}
