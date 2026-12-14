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

//! Pool implementation.

use std::{ops::Deref, path::PathBuf, sync::Arc};

use matrix_sdk_common::executor::{JoinError, spawn_blocking};
use tokio::sync::Mutex;

use super::error;
use crate::{PathConfig, RuntimeConfig, utils::ConnectionExt};

pub type SqliteConnection = rusqlite::Connection;
pub type AsyncSqliteConnection = ToAsync<SqliteConnection>;
pub type Connection = flaque::Object<AsyncSqliteConnection, flaque::Sync<SqliteConnectionBuilder>>;
pub type Pool = flaque::Pool<AsyncSqliteConnection, flaque::Sync<SqliteConnectionBuilder>>;

#[derive(Clone, Debug)]
pub struct PoolConfig {
    pub desired_size: usize,
}

pub struct ToAsync<T> {
    value: Arc<Mutex<T>>,
}

impl<T> ToAsync<T> {
    fn new(value: T) -> Self {
        Self { value: Arc::new(Mutex::new(value)) }
    }

    pub async fn on<F, O>(&self, f: F) -> Result<O, JoinError>
    where
        T: Send + 'static,
        F: FnOnce(&mut T) -> O + Send + 'static,
        O: Send + 'static,
    {
        let mut value = self.value.clone().lock_owned().await;

        spawn_blocking(move || f(&mut value)).await
    }
}

#[derive(Debug)]
pub struct SqliteConnectionBuilder {
    pub(crate) full_database_path: PathBuf,
    runtime_config: RuntimeConfig,
}

impl SqliteConnectionBuilder {
    /// Creates a new [`ObjectBuilder`] for a database.
    #[must_use]
    pub(crate) fn new(full_database_path: PathBuf, runtime_config: RuntimeConfig) -> Self {
        Self { full_database_path, runtime_config }
    }
}

impl flaque::SyncBuilder<AsyncSqliteConnection> for SqliteConnectionBuilder {
    type Error = rusqlite::Error;

    fn build_object(&self) -> Result<AsyncSqliteConnection, Self::Error> {
        let full_database_path = self.full_database_path.clone();
        let pragmas = self.runtime_config.connection_pragmas();

        let conn = rusqlite::Connection::open(full_database_path)?;
        conn.execute_batch(&pragmas)?;

        Ok(ToAsync::new(conn))
    }
}

/// Live database connections held by each SQLite store.
pub(crate) struct Connections {
    /// The pool of read connections.
    pub pool: Pool,

    /// The dedicated write connection.
    pub write_connection: Arc<Mutex<Connection>>,
}

/// The wrapper holding the [`ConnectionsInner`] of a store.
///
/// It derefs to `Mutex<Option<ConnectionsInner>>`, where `Some` means the
/// store is active and `None` means it is closed.
pub(crate) struct MaybeConnections {
    /// The connections.
    ///
    /// `Some(_)` if the pool is opened, `None` if closed.
    inner: Mutex<Option<Connections>>,

    /// The full database path.
    ///
    /// Copy of [`super::SqliteStoreConfig::database_path`] and
    /// [`super::SqliteStoreConfig::database_name`].
    pub full_database_path: PathBuf,
}

impl MaybeConnections {
    /// Create a new wrapper for an active store.
    #[allow(clippy::unused_async)]
    pub async fn new(connections: Connections, full_database_path: PathBuf) -> Self {
        Self { inner: Mutex::new(Some(connections)), full_database_path }
    }
}

impl Deref for MaybeConnections {
    type Target = Mutex<Option<Connections>>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// Build a pool of active connections to a particular database.
pub(crate) fn build_pool_of_connections(
    pool_config: &PoolConfig,
    path_config: &PathConfig,
    runtime_config: RuntimeConfig,
) -> Pool {
    flaque::Pool::new(
        pool_config.desired_size,
        SqliteConnectionBuilder::new(path_config.full_database_path(), runtime_config),
    )
}

/// Close a store by taking its connections out.
///
/// After this returns, any new call to `read()` or `write()` through the store
/// will fail with [`crate::error::Error::StoreClosed`] until
/// [`reopen_connections`] is called.
///
/// Idempotent: if the store is already closed this is a no-op.
pub(crate) async fn close_connections(connections: &MaybeConnections) -> Result<(), error::Error> {
    let mut connections = connections.lock().await;

    let Some(connections) = connections.take() else {
        // Already closed — idempotent.
        return Ok(());
    };

    let Connections { pool, write_connection } = connections;

    {
        let write_connection = write_connection.lock().await;

        // Flush WAL and release locks while we still own the connection.
        let _ = write_connection
            .on(|connection| {
                connection
                    .execute_batch("PRAGMA locking_mode = NORMAL; PRAGMA wal_checkpoint(TRUNCATE);")
            })
            .await?;
    }

    // Free this `write_connection` clone. It may not drop the
    // `write_connection` entirely if it lives somewhere else though, but that's
    // fine! We don't want to block `close` waiting on this clone of the
    // `write_connection`.
    drop(write_connection);

    // Close the pool, wait on all connections to come back home. It's
    // impossible to get a new connection while closing, or once closed.
    let _pool = pool.close().await;
    // Now the pool is going to be dropped. Bye bye.

    Ok(())
}

/// Resume a store by rebuilding its connections.
///
/// Idempotent: if the store is already active this is a no-op.
pub(crate) async fn reopen_connections(
    maybe_connections: &MaybeConnections,
    pool_config: PoolConfig,
    runtime_config: RuntimeConfig,
) -> error::Result<()> {
    let mut connections = maybe_connections.lock().await;

    if connections.is_some() {
        // Not closed — idempotent.
        return Ok(());
    }

    // Rebuild the pool.
    let pool = flaque::Pool::new(
        pool_config.desired_size,
        SqliteConnectionBuilder::new(maybe_connections.full_database_path.clone(), runtime_config),
    );

    let write_connection = pool.get().await?;
    write_connection.apply_runtime_config(runtime_config).await?;

    connections
        .replace(Connections { pool, write_connection: Arc::new(Mutex::new(write_connection)) });

    Ok(())
}

#[cfg(all(test, feature = "state-store"))]
mod tests {
    use std::thread;

    use matrix_sdk_base::StateStore as _;
    use tempfile::tempdir;

    use crate::SqliteStateStore;

    /// Dropping a store from a thread that isn't running in a Tokio runtime
    /// must not panic.
    #[test]
    fn test_store_can_be_dropped_outside_of_a_runtime() {
        let tmpdir = tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();

        let store = runtime.block_on(async {
            let store = SqliteStateStore::open(tmpdir.path(), None).await.unwrap();

            // Use a read connection, so the pool holds an idle one too.
            store.get_kv_data(matrix_sdk_base::store::StateStoreDataKey::SyncToken).await.unwrap();

            store
        });

        // The runtime is still alive, but this thread isn't running within it.
        thread::spawn(move || drop(store)).join().expect("dropping the store must not panic");
    }
}
