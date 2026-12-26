// Copyright 2025 The Matrix.org Foundation C.I.C.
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
    sync::Arc,
};

use deadpool::managed::{self, Metrics, PoolConfig, RecycleError};
use deadpool_sync::{InteractError, SyncWrapper};
use tokio::{fs, sync::Mutex};

use super::{Connection, CreatePoolError, Pool, Runtime};
use crate::OpenStoreError;

/// The default runtime used by `matrix-sdk-sqlite` for `deadpool`.
const RUNTIME: Runtime = Runtime::Tokio1;

/// [`Manager`][managed::Manager] for creating and recycling SQLite
/// [`Connection`]s on non-WASM platforms.
#[derive(Debug)]
pub struct Manager {
    pub(crate) database_path: PathBuf,
    runtime_config: crate::RuntimeConfig,
}

impl Manager {
    /// Creates a new [`Manager`] for a database.
    #[must_use]
    pub(crate) fn new(database_path: PathBuf, runtime_config: crate::RuntimeConfig) -> Self {
        Self { database_path, runtime_config }
    }
}

impl managed::Manager for Manager {
    type Type = SyncWrapper<rusqlite::Connection>;
    type Error = rusqlite::Error;

    async fn create(&self) -> Result<Self::Type, Self::Error> {
        let path = self.database_path.clone();
        let pragmas = self.runtime_config.connection_pragmas();
        let vfs = self.runtime_config.vfs.clone();

        SyncWrapper::new(RUNTIME, move || {
            let conn = super::open_connection(&path, vfs.as_deref())?;
            conn.execute_batch(&pragmas)?;

            Ok(conn)
        })
        .await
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

/// Build a [`Pool`] using the native Tokio runtime.
pub(crate) fn build_pool(
    database_path: PathBuf,
    pool_config: PoolConfig,
    runtime_config: crate::RuntimeConfig,
) -> Result<Pool, CreatePoolError> {
    Pool::builder(Manager::new(database_path, runtime_config))
        .config(pool_config)
        .runtime(RUNTIME)
        .build()
        .map_err(CreatePoolError::Build)
}

/// Ensure the database parent directory exists on the host filesystem.
pub(crate) async fn create_parent_dir(path: &Path) -> Result<(), OpenStoreError> {
    fs::create_dir_all(path).await.map_err(OpenStoreError::CreateDir)
}

/// Drop the store-owned connection handle on a blocking thread.
pub(crate) async fn drop_connection(write_connection: Arc<Mutex<Connection>>) {
    let _ = tokio::task::spawn_blocking(move || drop(write_connection)).await;
}

/// Map an [`InteractError`] into a [`rusqlite::Error`].
///
/// An [`InteractError::Panic`] will panic. An [`InteractError::Cancelled`] will
/// generate a [`rusqlite::Error::SqliteFailure`] with the
/// [`rusqlite::ffi::SQLITE_ABORT`] code.
pub(crate) fn map_interact_err(error: InteractError) -> rusqlite::Error {
    match error {
        InteractError::Panic(p) => panic!("{p:?}"),
        InteractError::Cancelled => rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ABORT),
            None,
        ),
    }
}
