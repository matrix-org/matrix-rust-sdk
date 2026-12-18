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

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, Weak},
};

use deadpool::managed::{self, Metrics, PoolConfig, RecycleError};
use rusqlite::OpenFlags;
use tokio::sync::Mutex;

use super::{Connection, CreatePoolError, Pool};
use crate::OpenStoreError;

/// SQLite VFS name for the in-memory VFS registered by `sqlite-wasm-rs`.
const MEMVFS_NAME: &str = "memvfs";

/// Error returned when interacting with a [`WasmConnection`].
#[derive(Debug)]
pub enum InteractError {
    /// The inner connection mutex was poisoned by a previous panic.
    Poisoned,
}

/// Wrapper around a shared SQLite connection for single-threaded WASM targets.
///
/// Exposes an async [`Self::interact`] method matching the interface of
/// `deadpool_sync::SyncWrapper` so callers do not need target-specific code.
#[derive(Debug)]
pub struct WasmConnection(Arc<StdMutex<rusqlite::Connection>>);

impl WasmConnection {
    /// Execute a synchronous closure with exclusive access to the underlying
    /// SQLite connection.
    #[allow(clippy::unused_async)]
    pub async fn interact<F, R>(&self, f: F) -> Result<R, InteractError>
    where
        F: FnOnce(&mut rusqlite::Connection) -> R,
    {
        let mut guard = self.0.lock().map_err(|_| InteractError::Poisoned)?;
        Ok(f(&mut guard))
    }

    /// Returns `true` if the underlying mutex has been poisoned.
    fn is_mutex_poisoned(&self) -> bool {
        self.0.is_poisoned()
    }
}

/// [`Manager`][managed::Manager] for creating and recycling SQLite
/// [`Connection`]s on WASM using `memvfs`.
///
/// `sqlite-wasm-rs`'s `memvfs` requires at most one active SQLite connection
/// per database because its locks are no-ops. This manager lazily opens a
/// single `rusqlite::Connection` and shares it across all handles checked out
/// from the pool; when every handle is dropped (e.g. on store close), the
/// underlying SQLite connection is closed as well.
#[derive(Debug)]
pub struct Manager {
    pub(crate) database_path: PathBuf,
    runtime_config: crate::RuntimeConfig,
    shared_conn: StdMutex<Weak<StdMutex<rusqlite::Connection>>>,
}

impl Manager {
    /// Creates a new [`Manager`] for a database backed by `memvfs`.
    #[must_use]
    pub(crate) fn new(database_path: PathBuf, runtime_config: crate::RuntimeConfig) -> Self {
        Self { database_path, runtime_config, shared_conn: StdMutex::new(Weak::new()) }
    }
}

impl managed::Manager for Manager {
    type Type = WasmConnection;
    type Error = rusqlite::Error;

    async fn create(&self) -> Result<Self::Type, Self::Error> {
        let mut slot = self.shared_conn.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conn) = slot.upgrade()
            && !conn.is_poisoned()
        {
            return Ok(WasmConnection(conn));
        }

        let conn = rusqlite::Connection::open_with_flags_and_vfs(
            &self.database_path,
            OpenFlags::default(),
            MEMVFS_NAME,
        )?;
        conn.execute_batch(&self.runtime_config.connection_pragmas())?;

        let conn = Arc::new(StdMutex::new(conn));
        *slot = Arc::downgrade(&conn);
        Ok(WasmConnection(conn))
    }

    async fn recycle(
        &self,
        conn: &mut Self::Type,
        _: &Metrics,
    ) -> managed::RecycleResult<Self::Error> {
        if conn.is_mutex_poisoned() {
            return Err(RecycleError::Message(
                "Mutex is poisoned. Connection is considered unusable.".into(),
            ));
        }

        Ok(())
    }
}

/// Build a [`Pool`] for WASM without requiring a Tokio runtime.
pub(crate) fn build_pool(
    database_path: PathBuf,
    pool_config: PoolConfig,
    runtime_config: crate::RuntimeConfig,
) -> Result<Pool, CreatePoolError> {
    Pool::builder(Manager::new(database_path, runtime_config))
        .config(pool_config)
        .build()
        .map_err(CreatePoolError::Build)
}

/// No-op on WASM `memvfs`, which uses a flat in-memory filename namespace with
/// no parent directories.
#[allow(clippy::unused_async)]
pub(crate) async fn create_parent_dir(_path: &Path) -> Result<(), OpenStoreError> {
    Ok(())
}

/// Drop the store-owned connection handle directly on the single WASM thread.
#[allow(clippy::unused_async)]
pub(crate) async fn drop_connection(write_connection: Arc<Mutex<Connection>>) {
    drop(write_connection);
}

/// Map a WASM [`InteractError`] into a [`rusqlite::Error`].
pub(crate) fn map_interact_err(error: InteractError) -> rusqlite::Error {
    match error {
        InteractError::Poisoned => panic!("SQLite connection mutex is poisoned"),
    }
}
