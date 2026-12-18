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

//! In-place compaction for WASM SQLite databases backed by `memvfs`.
//!
//! Because `memvfs` has no host filesystem for `VACUUM INTO` + atomic file
//! swap, we run SQLite's built-in `VACUUM` in place on the active connection.

use std::path::PathBuf;

use deadpool::managed::PoolConfig;
use tracing::{info, warn};

use super::INCREMENTAL_AUTO_VACUUM;
use crate::{
    RuntimeConfig,
    connection::{Pool, SqliteConnections},
    error::{Error, Result},
    utils::SqliteAsyncConnExt as _,
};

/// Convert an existing in-memory database to incremental auto-vacuum in place.
pub(crate) async fn convert_to_incremental_auto_vacuum(
    pool: &Pool,
    runtime_config: &RuntimeConfig,
) {
    if !runtime_config.convert_to_incremental_auto_vacuum {
        return;
    }

    let result: Result<bool> = async {
        let conn = pool.get().await?;
        let auto_vacuum = conn.query_auto_vacuum().await?;
        let num_tables = conn
            .query_row("SELECT COUNT(*) FROM sqlite_master", (), |row| row.get::<_, u32>(0))
            .await?;

        if auto_vacuum == INCREMENTAL_AUTO_VACUUM || num_tables == 0 {
            return Ok(false);
        }

        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;").await?;
        Ok(true)
    }
    .await;

    match result {
        Ok(true) => info!("Converted the database to incremental auto-vacuum"),
        Ok(false) => {}
        Err(error) => {
            warn!(%error, "Failed to convert the database to incremental auto-vacuum");
        }
    }
}

/// Compact the database of a store in place with `VACUUM`.
pub(crate) async fn compact_store(
    connections: &SqliteConnections,
    _db_path: PathBuf,
    _pool_config: PoolConfig,
    _runtime_config: RuntimeConfig,
    label: &str,
) -> Result<()> {
    let write_connection = {
        let guard = connections.lock().await;
        let inner = guard.as_ref().ok_or(Error::StoreClosed)?;
        inner.write_connection.clone()
    };

    info!("{label}: compacting the database in place");
    write_connection.lock().await.vacuum().await?;

    Ok(())
}
