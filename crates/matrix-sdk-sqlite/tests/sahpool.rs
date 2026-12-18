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

#![cfg(all(target_family = "wasm", target_os = "unknown"))]

wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_dedicated_worker);

use sqlite_wasm_rs::{WasmOsCallback, vfs::VfsFilesManager as _};
use sqlite_wasm_vfs::sahpool::{OpfsSAHPoolCfgBuilder, OpfsSAHPoolUtil, install};

const VFS_NAME: &str = "matrix-sdk-sahpool-test";
const DIRECTORY: &str = "matrix-sdk-sahpool-test";

/// Install (or reuse) the shared OPFS SAH pool VFS and ensure enough free
/// slots for a new store test.
async fn sahpool_util() -> OpfsSAHPoolUtil {
    let cfg = OpfsSAHPoolCfgBuilder::new()
        .vfs_name(VFS_NAME)
        .directory(DIRECTORY)
        .clear_on_init(true)
        .initial_capacity(12)
        .build();
    install::<WasmOsCallback>(&cfg, false)
        .await
        .expect("installing opfs-sahpool VFS should succeed")
}

async fn ensure_spare_capacity(util: &OpfsSAHPoolUtil, spare: usize) {
    let used = util.len().unwrap();
    let needed = used + spare;
    if util.capacity() < needed {
        util.ensure_capacity(needed).await.expect("expanding opfs-sahpool capacity should succeed");
    }
}

fn clear_pool(util: &OpfsSAHPoolUtil) {
    let _ = util.clear();
}

fn remove_prefix(util: &OpfsSAHPoolUtil, prefix: &str) {
    for name in util.names().unwrap() {
        if name == prefix || name.starts_with(&format!("{prefix}/")) {
            let _ = util.remove(&name);
        }
    }
}

#[cfg(feature = "state-store")]
mod state_store_tests {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    use matrix_sdk_base::{StateStore, StoreError, statestore_integration_tests};
    use matrix_sdk_sqlite::{SqliteStateStore, SqliteStoreConfig};

    use super::{VFS_NAME, clear_pool, ensure_spare_capacity, sahpool_util};

    static NUM: AtomicU32 = AtomicU32::new(0);

    async fn get_store() -> Result<impl StateStore, StoreError> {
        let util = sahpool_util().await;
        // Clear previous single-test files so the pool stays compact.
        clear_pool(&util);
        ensure_spare_capacity(&util, 4).await;

        let dir = format!("state/{}", NUM.fetch_add(1, SeqCst));
        let config = SqliteStoreConfig::new(dir).vfs(VFS_NAME);
        Ok(SqliteStateStore::open_with_config(&config).await.unwrap())
    }

    statestore_integration_tests!();
}

#[cfg(all(feature = "crypto-store", feature = "testing"))]
mod crypto_store_tests {
    use matrix_sdk_crypto::{cryptostore_integration_tests, cryptostore_integration_tests_time};
    use matrix_sdk_sqlite::{SqliteCryptoStore, SqliteStoreConfig};

    use super::{VFS_NAME, ensure_spare_capacity, remove_prefix, sahpool_util};

    async fn get_store(
        name: &str,
        passphrase: Option<&str>,
        clear_data: bool,
    ) -> SqliteCryptoStore {
        let util = sahpool_util().await;
        let dir = format!("crypto/{name}");
        if clear_data {
            remove_prefix(&util, &dir);
        }
        ensure_spare_capacity(&util, 4).await;

        let config = SqliteStoreConfig::new(dir).passphrase(passphrase).vfs(VFS_NAME);
        SqliteCryptoStore::open_with_config(&config).await.expect("Can't open sahpool crypto store")
    }

    cryptostore_integration_tests!();
    cryptostore_integration_tests_time!();
}

#[cfg(feature = "event-cache-store")]
mod event_cache_store_tests {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    use matrix_sdk_base::{
        event_cache::store::EventCacheStoreError, event_cache_store_integration_tests,
        event_cache_store_integration_tests_time,
    };
    use matrix_sdk_sqlite::{SqliteEventCacheStore, SqliteStoreConfig};

    use super::{VFS_NAME, clear_pool, ensure_spare_capacity, sahpool_util};

    static NUM: AtomicU32 = AtomicU32::new(0);

    async fn get_event_cache_store() -> Result<SqliteEventCacheStore, EventCacheStoreError> {
        let util = sahpool_util().await;
        clear_pool(&util);
        ensure_spare_capacity(&util, 4).await;

        let dir = format!("event-cache/{}", NUM.fetch_add(1, SeqCst));
        let config = SqliteStoreConfig::new(dir).vfs(VFS_NAME);
        Ok(SqliteEventCacheStore::open_with_config(&config).await.unwrap())
    }

    event_cache_store_integration_tests!();
    event_cache_store_integration_tests_time!();
}

#[cfg(feature = "media-store")]
mod media_store_tests {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    use matrix_sdk_base::{
        media::store::MediaStoreError, media_store_inner_integration_tests,
        media_store_integration_tests, media_store_integration_tests_time,
    };
    use matrix_sdk_sqlite::{SqliteMediaStore, SqliteStoreConfig};

    use super::{VFS_NAME, clear_pool, ensure_spare_capacity, sahpool_util};

    static NUM: AtomicU32 = AtomicU32::new(0);

    async fn get_media_store() -> Result<SqliteMediaStore, MediaStoreError> {
        let util = sahpool_util().await;
        clear_pool(&util);
        ensure_spare_capacity(&util, 4).await;

        let dir = format!("media/{}", NUM.fetch_add(1, SeqCst));
        let config = SqliteStoreConfig::new(dir).vfs(VFS_NAME);
        Ok(SqliteMediaStore::open_with_config(&config).await.unwrap())
    }

    media_store_integration_tests!();
    media_store_integration_tests_time!();
    media_store_inner_integration_tests!();
}
