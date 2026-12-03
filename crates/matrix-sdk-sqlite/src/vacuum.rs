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

//! Compaction of a database with `VACUUM INTO`, without holding a copy of the
//! database in memory.
//!
//! A full `VACUUM` rebuilds the database in a temporary database, then copies
//! it back into the original file. On Android, the bundled SQLite always keeps
//! temporary databases in memory (it is built with `SQLITE_TEMP_STORE=3`), so
//! a full `VACUUM` holds about the whole database in RAM. Also, in WAL mode,
//! the copy back goes through the WAL file, which grows to about the size of
//! the database.
//!
//! Instead, the functions of this module write a compacted copy next to the
//! database with `VACUUM INTO`, and swap it with the original file.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use deadpool::managed::PoolConfig;
use tracing::{error, info, warn};

use crate::{
    RuntimeConfig,
    connection::{self, Pool, SqliteConnections},
    error::{Error, Result},
    utils::SqliteAsyncConnExt as _,
};

/// The value of `PRAGMA auto_vacuum` for `INCREMENTAL`.
pub(crate) const INCREMENTAL_AUTO_VACUUM: u8 = 2;

/// Suffix of the file the compacted copy of a database is written to.
const COMPACTED_COPY_SUFFIX: &str = "-vacuum";

/// The free disk space to leave once the compacted copy of a database is
/// written, so the compaction doesn't fill the disk for the rest of the app and
/// for the system.
const MIN_REMAINING_DISK_SPACE: u64 = 50 * 1024 * 1024;

/// Convert an existing database to incremental auto-vacuum.
///
/// The auto-vacuum mode of a database that already has tables can only be
/// changed by rebuilding the database file, which is done with
/// [`vacuum_into_and_swap`]. A new database is left untouched: the mode is
/// set by [`crate::utils::SqliteAsyncConnExt::enable_incremental_auto_vacuum`]
/// before the tables are created.
///
/// This must be called before any connection of `pool` is created, since the
/// database file is swapped.
///
/// This only happens if it was enabled with
/// [`crate::SqliteStoreConfig::convert_to_incremental_auto_vacuum`], since it
/// rewrites the whole database file.
///
/// Failing to convert the database isn't fatal: the database keeps working
/// without auto-vacuum, and the conversion will be tried again the next time
/// the store is opened.
pub(crate) async fn convert_to_incremental_auto_vacuum(pool: &Pool, runtime_config: RuntimeConfig) {
    if !runtime_config.convert_to_incremental_auto_vacuum {
        return;
    }

    if pool.status().size > 0 {
        warn!("Can't convert the database to incremental auto-vacuum, it has open connections");
        return;
    }

    let db_path = pool.manager().database_path.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<bool> {
        // A copy might have been left behind if the process was killed during a
        // previous compaction.
        remove_file_if_exists(&with_suffix(&db_path, COMPACTED_COPY_SUFFIX))?;

        if !db_path.try_exists()? {
            return Ok(false);
        }

        let conn = rusqlite::Connection::open(&db_path)?;
        let auto_vacuum = conn.query_row("PRAGMA auto_vacuum", (), |row| row.get::<_, u8>(0))?;
        let num_tables =
            conn.query_row("SELECT COUNT(*) FROM sqlite_master", (), |row| row.get::<_, u32>(0))?;
        conn.close().map_err(|(_, error)| error)?;

        if auto_vacuum == INCREMENTAL_AUTO_VACUUM || num_tables == 0 {
            return Ok(false);
        }

        vacuum_into_and_swap(&db_path)?;

        Ok(true)
    })
    .await;

    match result {
        Ok(Ok(true)) => info!("Converted the database to incremental auto-vacuum"),
        Ok(Ok(false)) => {}
        Ok(Err(error)) => {
            warn!(%error, "Failed to convert the database to incremental auto-vacuum");
        }
        Err(error) => {
            warn!(%error, "Failed to convert the database to incremental auto-vacuum");
        }
    }
}

/// Compact the database of a store with [`vacuum_into_and_swap`].
///
/// The connections of the store are closed during the compaction, then
/// replaced by new ones. The lock on the connections is held during the whole
/// operation, so calls to the store wait until the compaction is done, rather
/// than failing. Failing would lose data: for example, the event cache keeps
/// in memory the changes it fails to save, and its state would diverge from the
/// database.
///
/// As a consequence, every call to the store is blocked during the whole copy,
/// which can take several seconds for a large database. This should only be
/// called while the app is idle.
///
/// In-flight operations get [`connection::POOL_DRAIN_TIMEOUT`] in total to
/// release their connections. If they don't, e.g. because they wait for
/// another connection of this store, the compaction is abandoned, so it never
/// deadlocks.
///
/// The connections are rebuilt even if the compaction failed. Rebuilding them
/// is retried a few times, so that a transient error doesn't leave the store
/// closed.
pub(crate) async fn compact_store(
    connections: &SqliteConnections,
    db_path: PathBuf,
    pool_config: PoolConfig,
    runtime_config: RuntimeConfig,
    label: &str,
) -> Result<()> {
    let mut guard = connections.lock().await;

    // Don't reopen a store that was closed on purpose.
    let Some(inner) = guard.take() else {
        return Err(Error::StoreClosed);
    };

    // The in-flight write and reads share the same deadline, so the store isn't
    // blocked for longer than `POOL_DRAIN_TIMEOUT` waiting for them.
    let deadline = tokio::time::Instant::now() + connection::POOL_DRAIN_TIMEOUT;

    // Wait for any in-flight write to finish.
    let Ok(write_guard) =
        tokio::time::timeout_at(deadline, inner.write_connection.clone().lock_owned()).await
    else {
        // Nothing was closed yet, keep using the current connections.
        *guard = Some(inner);
        return Err(Error::Compaction("timed out waiting for an in-flight write".to_owned()));
    };

    info!("{label}: closing the connections to compact the database");

    let connection::SqliteConnectionsInner { pool, write_connection } = inner;
    pool.close();
    connection::close_locked_connection(write_guard, write_connection).await;

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let result = if connection::wait_for_pool_to_drain(&pool, remaining).await {
        let path = db_path.clone();
        match tokio::task::spawn_blocking(move || vacuum_into_and_swap(&path)).await {
            Ok(result) => result,
            Err(error) => Err(Error::Compaction(error.to_string())),
        }
    } else {
        Err(Error::Compaction("timed out waiting for in-flight reads".to_owned()))
    };

    // Whatever happened, the pool is closed: replace it.
    *guard = Some(rebuild_connections(db_path, pool_config, runtime_config, label).await?);

    info!("{label}: connections reopened after compacting the database");

    result
}

/// Build new connections for a store after a compaction, retrying a few times
/// if it fails.
///
/// If it still fails, the store stays closed, like when reopening a closed
/// store fails.
async fn rebuild_connections(
    db_path: PathBuf,
    pool_config: PoolConfig,
    runtime_config: RuntimeConfig,
    label: &str,
) -> Result<connection::SqliteConnectionsInner> {
    const MAX_ATTEMPTS: u32 = 3;

    let mut attempt = 1;
    let connections = loop {
        match connection::build_connections(db_path.clone(), pool_config, runtime_config).await {
            Ok(connections) => break connections,
            Err(error) if attempt < MAX_ATTEMPTS => {
                warn!(%error, attempt, "{label}: failed to reopen the connections, retrying");
                tokio::time::sleep(Duration::from_millis(100) * attempt).await;
                attempt += 1;
            }
            Err(error) => {
                error!(%error, "{label}: failed to reopen the connections, the store is closed");
                return Err(error);
            }
        }
    };

    // The database-wide part of the runtime config is an optimisation: failing
    // to apply it must not leave the store closed.
    if let Err(error) =
        connections.write_connection.lock().await.apply_runtime_config(runtime_config).await
    {
        warn!(%error, "{label}: failed to apply the runtime config after the compaction");
    }

    Ok(connections)
}

/// Compact the database file at `db_path`, without holding a copy of the
/// database in memory.
///
/// A compacted copy of the database is written next to it with `VACUUM INTO`,
/// then it replaces the original file. The new database uses incremental
/// auto-vacuum and WAL mode. If anything fails, the original file is left
/// untouched.
///
/// Replacing the file while a connection has it open would lose the writes of
/// that connection, and could corrupt the database. So:
///
/// - all the connections of this process must be closed before calling this,
/// - the swap is abandoned if another connection, e.g. from another process,
///   modified the database during the copy, or still has it open afterwards. A
///   connection opened by another process between this last check and the swap,
///   which only covers the rename of the file, can't be detected though: that
///   would need a lock shared between processes.
///
/// The compacted copy needs about as much disk space as the data of the
/// database. If there isn't enough free disk space for it, plus a margin of
/// [`MIN_REMAINING_DISK_SPACE`], [`Error::InsufficientDiskSpace`] is returned
/// without writing anything. The same happens if the free disk space can't be
/// known.
///
/// This blocks, so it must be called from a blocking thread.
pub(crate) fn vacuum_into_and_swap(db_path: &Path) -> Result<()> {
    vacuum_into_and_swap_with(db_path, |path| fs4::available_space(path))
}

/// Same as [`vacuum_into_and_swap`], with a custom way to get the free disk
/// space available to the process, for testing purposes.
fn vacuum_into_and_swap_with(
    db_path: &Path,
    available_disk_space: impl FnOnce(&Path) -> io::Result<u64>,
) -> Result<()> {
    let compacted_path = with_suffix(db_path, COMPACTED_COPY_SUFFIX);

    // `VACUUM INTO` fails if the file already exists and isn't empty.
    remove_file_if_exists(&compacted_path)?;

    let result = write_compacted_copy_and_swap(db_path, &compacted_path, available_disk_space);

    if result.is_err() {
        // Don't leave a copy behind, it is as big as the database.
        if let Err(error) = remove_file_if_exists(&compacted_path) {
            warn!(%error, "Failed to remove the compacted copy of the database");
        }
    }

    result
}

fn write_compacted_copy_and_swap(
    db_path: &Path,
    compacted_path: &Path,
    available_disk_space: impl FnOnce(&Path) -> io::Result<u64>,
) -> Result<()> {
    let compacted_path_str = compacted_path
        .to_str()
        .ok_or_else(|| Error::Compaction("the database path isn't valid UTF-8".to_owned()))?;

    let conn = rusqlite::Connection::open(db_path)?;
    // Shorter than the default 5s: if another process holds a lock on the
    // database, give up the compaction quickly rather than blocking the store
    // for longer. It is tried again the next time.
    conn.busy_timeout(Duration::from_secs(2))?;

    ensure_enough_disk_space(&conn, db_path, available_disk_space)?;

    // `VACUUM INTO` uses the auto-vacuum mode of this connection for the copy.
    conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;

    // `PRAGMA data_version` changes when another connection commits a change to
    // the database. Such a change could be missing from the copy.
    let data_version = |conn: &rusqlite::Connection| {
        conn.query_row("PRAGMA data_version", (), |row| row.get::<_, i64>(0))
    };
    let data_version_before = data_version(&conn)?;

    conn.execute("VACUUM INTO ?1", (compacted_path_str,))?;

    if data_version(&conn)? != data_version_before {
        return Err(Error::Compaction("the database was modified during the copy".to_owned()));
    }

    conn.close().map_err(|(_, error)| error)?;

    // `VACUUM INTO` creates the copy with the rollback journal. Switch it to
    // WAL before the swap, so the store can never end up without WAL, e.g.
    // if the process is killed right after the swap.
    let copy_conn = rusqlite::Connection::open(compacted_path)?;
    let journal_mode =
        copy_conn.query_row("PRAGMA journal_mode = wal", (), |row| row.get::<_, String>(0))?;
    copy_conn.close().map_err(|(_, error)| error)?;

    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(Error::Compaction(format!(
            "failed to switch the copy to WAL, its journal mode is {journal_mode}"
        )));
    }

    // `VACUUM INTO` doesn't sync the copy to the storage device. Make sure it
    // is there before replacing the original file. The file is opened for
    // writing, because Windows refuses to flush a read-only handle.
    //
    // This can take a while for a large database, so it is done before
    // checking that the database isn't in use, to keep the window between
    // that check and the swap as small as possible.
    fs::OpenOptions::new().write(true).open(compacted_path)?.sync_all()?;

    // When the last connection to a database in WAL mode is closed, SQLite
    // removes the WAL and shared-memory files. If they are still around,
    // another connection still has the database open.
    for suffix in ["-wal", "-shm"] {
        if with_suffix(db_path, suffix).try_exists()? {
            return Err(Error::Compaction("the database is still in use".to_owned()));
        }
    }

    fs::rename(compacted_path, db_path)?;
    sync_parent_dir(db_path)?;

    Ok(())
}

/// Make sure there is enough free disk space to write a compacted copy of the
/// database, see [`vacuum_into_and_swap`].
fn ensure_enough_disk_space(
    conn: &rusqlite::Connection,
    db_path: &Path,
    available_disk_space: impl FnOnce(&Path) -> io::Result<u64>,
) -> Result<()> {
    let pragma =
        |name: &str| conn.query_row(&format!("PRAGMA {name}"), (), |row| row.get::<_, u64>(0));

    // The compacted copy contains all the pages of the database, except the
    // free ones. Add 5% for the pointer-map pages that incremental
    // auto-vacuum adds, and for any approximation.
    let used_pages = pragma("page_count")?.saturating_sub(pragma("freelist_count")?);
    let copy_size = used_pages.saturating_mul(pragma("page_size")?);
    let required =
        copy_size.saturating_add(copy_size / 20).saturating_add(MIN_REMAINING_DISK_SPACE);

    let available = match available_disk_space(db_path) {
        Ok(available) => available,
        Err(error) => {
            warn!(%error, "Failed to get the free disk space");
            0
        }
    };

    if available < required {
        return Err(Error::InsufficientDiskSpace { required, available });
    }

    Ok(())
}

/// Sync the directory containing `path`, so a rename in it is persisted.
#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => fs::File::open(parent)?.sync_all(),
        _ => Ok(()),
    }
}

/// Directories can't be synced on this platform.
#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Returns `path` with `suffix` appended to its file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut path = OsString::from(path);
    path.push(suffix);
    path.into()
}

fn remove_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use assert_matches::assert_matches;
    use rusqlite::Connection;
    use tempfile::tempdir;

    use super::*;

    fn pragma(conn: &Connection, name: &str) -> String {
        conn.query_row(&format!("PRAGMA {name}"), (), |row| row.get::<_, rusqlite::types::Value>(0))
            .map(|value| match value {
                rusqlite::types::Value::Integer(value) => value.to_string(),
                rusqlite::types::Value::Text(value) => value,
                value => panic!("unexpected value: {value:?}"),
            })
            .unwrap()
    }

    /// Create a database in WAL mode without auto-vacuum, with some free pages.
    fn create_database(db_path: &Path) {
        let conn = Connection::open(db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = wal;
             CREATE TABLE data (id INTEGER PRIMARY KEY, value BLOB);",
        )
        .unwrap();

        for id in 0..20 {
            conn.execute("INSERT INTO data VALUES (?1, zeroblob(50000))", (id,)).unwrap();
        }
        conn.execute("DELETE FROM data WHERE id >= 10", ()).unwrap();

        assert_eq!(pragma(&conn, "auto_vacuum"), "0");
        assert_ne!(pragma(&conn, "freelist_count"), "0");
    }

    #[test]
    fn test_vacuum_into_and_swap() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("db.sqlite3");
        create_database(&db_path);
        let size_before = fs::metadata(&db_path).unwrap().len();

        vacuum_into_and_swap(&db_path).unwrap();

        // The database was compacted, and the copy was moved without leaving
        // any file behind.
        assert!(fs::metadata(&db_path).unwrap().len() < size_before);
        for suffix in ["", "-wal", "-shm"] {
            let path = with_suffix(&db_path, &format!("{COMPACTED_COPY_SUFFIX}{suffix}"));
            assert!(!path.exists(), "{path:?} should not exist");
        }

        // The database file is already in WAL mode, before any connection
        // switches it: bytes 18 and 19 of the header are 2 in WAL mode.
        let header = fs::read(&db_path).unwrap();
        assert_eq!(&header[18..20], &[2, 2]);

        // The data is still here, and the database uses the expected modes.
        let conn = Connection::open(&db_path).unwrap();
        let count: u32 = conn.query_row("SELECT COUNT(*) FROM data", (), |row| row.get(0)).unwrap();
        assert_eq!(count, 10);
        assert_eq!(pragma(&conn, "freelist_count"), "0");
        assert_eq!(pragma(&conn, "auto_vacuum"), INCREMENTAL_AUTO_VACUUM.to_string());
        assert_eq!(pragma(&conn, "journal_mode"), "wal");
    }

    #[test]
    fn test_vacuum_into_and_swap_aborts_if_database_is_in_use() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("db.sqlite3");
        create_database(&db_path);
        let size_before = fs::metadata(&db_path).unwrap().len();

        // Another connection has the database open.
        let other_conn = Connection::open(&db_path).unwrap();
        let count: u32 =
            other_conn.query_row("SELECT COUNT(*) FROM data", (), |row| row.get(0)).unwrap();
        assert_eq!(count, 10);

        assert!(vacuum_into_and_swap(&db_path).is_err());

        // The original database is untouched, and the copy was removed.
        assert_eq!(fs::metadata(&db_path).unwrap().len(), size_before);
        assert!(!with_suffix(&db_path, COMPACTED_COPY_SUFFIX).exists());
        assert_eq!(pragma(&other_conn, "auto_vacuum"), "0");
    }

    #[test]
    fn test_vacuum_into_and_swap_aborts_if_not_enough_disk_space() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("db.sqlite3");
        create_database(&db_path);
        let size_before = fs::metadata(&db_path).unwrap().len();

        // There is only the margin, not the space for the copy.
        let error =
            vacuum_into_and_swap_with(&db_path, |_| Ok(MIN_REMAINING_DISK_SPACE)).unwrap_err();
        assert_matches!(error, Error::InsufficientDiskSpace { required, available } => {
            // The copy holds the 10 remaining rows of 50kB.
            assert!(required > MIN_REMAINING_DISK_SPACE + 10 * 50_000);
            assert_eq!(available, MIN_REMAINING_DISK_SPACE);
        });

        // The free disk space can't be known.
        let error = vacuum_into_and_swap_with(&db_path, |_| Err(io::Error::other("unsupported")))
            .unwrap_err();
        assert_matches!(error, Error::InsufficientDiskSpace { available: 0, .. });

        // The original database is untouched, and no copy was written.
        assert_eq!(fs::metadata(&db_path).unwrap().len(), size_before);
        assert!(!with_suffix(&db_path, COMPACTED_COPY_SUFFIX).exists());
        let conn = Connection::open(&db_path).unwrap();
        assert_eq!(pragma(&conn, "auto_vacuum"), "0");
    }
}
