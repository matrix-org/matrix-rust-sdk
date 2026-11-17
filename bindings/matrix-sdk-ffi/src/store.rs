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
// See the License for that specific language governing permissions and
// limitations under the License.

#[cfg(feature = "sqlite")]
use std::path::PathBuf;

#[cfg(feature = "sqlite")]
use matrix_sdk::SqliteStoreConfig;

#[cfg(doc)]
use crate::client_builder::ClientBuilder;

/// The outcome of building a [`StoreBuilder`], with data that can be passed
/// directly to a [`ClientBuilder`].
pub enum StoreBuilderOutcome {
    /// An SQLite store configuration successfully built.
    #[cfg(feature = "sqlite")]
    Sqlite { config: SqliteStoreConfig, cache_path: PathBuf, store_path: PathBuf },

    /// An IndexedDB store configuration successfully built.
    #[cfg(feature = "indexeddb")]
    IndexedDb { name: String, passphrase: Option<String> },

    /// An in-memory store configuration successfully built.
    InMemory,
}

#[cfg(feature = "sqlite")]
mod sqlite {
    use std::{fs, path::Path, sync::Arc};

    use matrix_sdk::SqliteStoreConfig;
    use matrix_sdk_sqlite::Base64Variant;
    use tracing::debug;
    use zeroize::Zeroizing;

    use super::StoreBuilderOutcome;
    use crate::{client_builder::ClientBuildError, helpers::unwrap_or_clone_arc};

    /// The store paths the client will use when built.
    #[derive(Clone)]
    struct StorePaths {
        /// The path that the client will use to store its data.
        data_path: String,

        /// The path that the client will use to store its caches. This path can
        /// be the same as the data path if you prefer to keep everything in one
        /// place.
        cache_path: String,
    }

    /// A builder for configuring a Sqlite session store.
    #[derive(Clone, uniffi::Object)]
    pub struct SqliteStoreBuilder {
        paths: StorePaths,
        passphrase: Zeroizing<Option<String>>,
        high_entropy_passphrase: Zeroizing<Option<Vec<u8>>>,
        high_entropy_passphrase_base_64_variant: Base64Variant,
        key: Zeroizing<Option<Vec<u8>>>,
        pool_max_size: Option<usize>,
        cache_size: Option<u32>,
        journal_size_limit: Option<u32>,
        /// Whether the client using this store is memory constrained and the
        /// SQLite DB should be set up with
        /// [`SqliteStoreConfig::with_low_memory_config`].
        pub(crate) system_is_memory_constrained: bool,
    }

    impl SqliteStoreBuilder {
        pub(crate) fn raw_new(data_path: String, cache_path: String) -> Self {
            Self {
                paths: StorePaths { data_path, cache_path },
                passphrase: Zeroizing::new(None),
                high_entropy_passphrase: Zeroizing::new(None),
                high_entropy_passphrase_base_64_variant: Base64Variant::Padded,
                key: Zeroizing::new(None),
                pool_max_size: None,
                cache_size: None,
                journal_size_limit: None,
                system_is_memory_constrained: false,
            }
        }
    }

    #[matrix_sdk_ffi_macros::export]
    impl SqliteStoreBuilder {
        /// Construct a [`SqliteStoreBuilder`] and set the paths that the client
        /// will use to store its data and caches.
        ///
        /// Both paths **must** be unique per session as the SDK stores aren't
        /// capable of handling multiple users, however it is valid to use the
        /// same path for both stores on a single session.
        #[uniffi::constructor]
        pub fn new(data_path: String, cache_path: String) -> Arc<Self> {
            Arc::new(Self::raw_new(data_path, cache_path))
        }

        /// Set the passphrase for the stores and removes any [`Self::key`]
        /// previously set.
        pub fn passphrase(self: Arc<Self>, passphrase: Option<String>) -> Arc<Self> {
            let mut builder = unwrap_or_clone_arc(self);
            builder.passphrase = Zeroizing::new(passphrase);
            builder.high_entropy_passphrase = Zeroizing::new(None);
            builder.key = Zeroizing::new(None);
            Arc::new(builder)
        }

        /// Define the passphrase if the store is encoded, declaring that it was
        /// randomly generated rather than chosen by a human.
        ///
        /// Do NOT use this with human-chosen passphrases, as doing so would
        /// remove their brute-force protection.
        ///
        /// This migrates a passphrase-based store whose passphrase was created
        /// by base64-encoding a randomly generated key to a key-based setup.
        ///
        /// Once this function has been called,
        /// [`SqliteStoreBuilder::passphrase`] can no longer be used with the
        /// passphrase.
        ///
        /// [`SqliteStoreBuilder::key`] can be used with the original key,
        /// before it was base64-encoded.
        pub fn high_entropy_passphrase(
            self: Arc<Self>,
            passphrase: Option<Vec<u8>>,
            base64_variant: Base64Variant,
        ) -> Arc<Self> {
            let mut builder = unwrap_or_clone_arc(self);
            builder.high_entropy_passphrase = Zeroizing::new(passphrase);
            builder.high_entropy_passphrase_base_64_variant = base64_variant;
            builder.passphrase = Zeroizing::new(None);
            builder.key = Zeroizing::new(None);
            Arc::new(builder)
        }

        /// Set the raw key for the stores and removes any [`Self::passphrase`]
        /// previously set.
        pub fn key(self: Arc<Self>, key: Option<Vec<u8>>) -> Arc<Self> {
            let mut builder = unwrap_or_clone_arc(self);
            builder.key = Zeroizing::new(key);
            builder.passphrase = Zeroizing::new(None);
            Arc::new(builder)
        }

        /// Set the pool max size for the stores.
        ///
        /// Each store exposes an async pool of connections. This method
        /// controls the size of the pool. The larger the pool is, the more
        /// memory is consumed, but also the more the app is reactive because it
        /// doesn't need to wait on a pool to be available to run queries.
        ///
        /// See [`SqliteStoreConfig::pool_max_size`] to learn more.
        pub fn pool_max_size(self: Arc<Self>, pool_max_size: Option<u32>) -> Arc<Self> {
            let mut builder = unwrap_or_clone_arc(self);
            builder.pool_max_size = pool_max_size.map(|size| {
                size.try_into().expect("`pool_max_size` is too large to fit in `usize`")
            });
            Arc::new(builder)
        }

        /// Set the cache size for the stores.
        ///
        /// Each store exposes a SQLite connection. This method controls the
        /// cache size, in **bytes (!)**.
        ///
        /// The cache represents data SQLite holds in memory at once per open
        /// database file. The default cache implementation does not allocate
        /// the full amount of cache memory all at once. Cache memory is
        /// allocated in smaller chunks on an as-needed basis.
        ///
        /// See [`SqliteStoreConfig::cache_size`] to learn more.
        pub fn cache_size(self: Arc<Self>, cache_size: Option<u32>) -> Arc<Self> {
            let mut builder = unwrap_or_clone_arc(self);
            builder.cache_size = cache_size;
            Arc::new(builder)
        }

        /// Set the size limit for the SQLite WAL files of stores.
        ///
        /// Each store uses the WAL journal mode. This method controls the size
        /// limit of the WAL files, in **bytes (!)**.
        ///
        /// See [`SqliteStoreConfig::journal_size_limit`] to learn more.
        pub fn journal_size_limit(self: Arc<Self>, limit: Option<u32>) -> Arc<Self> {
            let mut builder = unwrap_or_clone_arc(self);
            builder.journal_size_limit = limit;
            Arc::new(builder)
        }
    }

    impl SqliteStoreBuilder {
        #[allow(clippy::result_large_err)]
        pub fn build(&self) -> Result<StoreBuilderOutcome, ClientBuildError> {
            let data_path = Path::new(&self.paths.data_path);
            let cache_path = Path::new(&self.paths.cache_path);

            debug!(
                data_path = %data_path.to_string_lossy(),
                cache_path = %cache_path.to_string_lossy(),
                "Creating directories for data and cache stores.",
            );

            fs::create_dir_all(data_path)?;
            fs::create_dir_all(cache_path)?;

            let mut sqlite_store_config = if self.system_is_memory_constrained {
                SqliteStoreConfig::with_low_memory_config(data_path)
            } else {
                SqliteStoreConfig::new(data_path)
            };

            if let Some(key) = self.key.as_deref() {
                sqlite_store_config = sqlite_store_config.key(Some(key));
            } else if let Some(passphrase) = self.passphrase.as_deref() {
                sqlite_store_config = sqlite_store_config.passphrase(Some(passphrase));
            } else if let Some(key) = self.high_entropy_passphrase.as_deref() {
                sqlite_store_config = sqlite_store_config.high_entropy_passphrase(
                    Some(key),
                    self.high_entropy_passphrase_base_64_variant,
                )
            }

            if let Some(size) = self.pool_max_size {
                sqlite_store_config = sqlite_store_config.pool_desired_size(size);
            }

            if let Some(size) = self.cache_size {
                sqlite_store_config = sqlite_store_config.cache_size(size);
            }

            if let Some(limit) = self.journal_size_limit {
                sqlite_store_config = sqlite_store_config.journal_size_limit(limit);
            }

            // Converting existing databases to incremental auto-vacuum rewrites
            // each database file once, which is too costly for a
            // memory constrained process, like a push notification
            // process.
            sqlite_store_config = sqlite_store_config
                .convert_to_incremental_auto_vacuum(!self.system_is_memory_constrained);

            Ok(StoreBuilderOutcome::Sqlite {
                config: sqlite_store_config,
                store_path: data_path.to_owned(),
                cache_path: cache_path.to_owned(),
            })
        }
    }
}

#[cfg(feature = "indexeddb")]
mod indexeddb {
    use std::sync::Arc;

    use super::StoreBuilderOutcome;
    use crate::{client_builder::ClientBuildError, helpers::unwrap_or_clone_arc};

    #[derive(Clone, uniffi::Object)]
    pub struct IndexedDbStoreBuilder {
        name: String,
        passphrase: Option<String>,
    }

    #[matrix_sdk_ffi_macros::export]
    impl IndexedDbStoreBuilder {
        #[uniffi::constructor]
        pub fn new(name: String) -> Arc<Self> {
            Arc::new(Self { name, passphrase: None })
        }

        /// Set the passphrase for the stores.
        pub fn passphrase(self: Arc<Self>, passphrase: Option<String>) -> Arc<Self> {
            let mut builder = unwrap_or_clone_arc(self);
            builder.passphrase = passphrase;
            Arc::new(builder)
        }
    }

    impl IndexedDbStoreBuilder {
        pub fn build(&self) -> Result<StoreBuilderOutcome, ClientBuildError> {
            Ok(StoreBuilderOutcome::IndexedDb {
                name: self.name.clone(),
                passphrase: self.passphrase.clone(),
            })
        }
    }
}

#[cfg(feature = "indexeddb")]
pub use indexeddb::*;
#[cfg(feature = "sqlite")]
pub use sqlite::*;

use crate::client_builder::ClientBuildError;

/// Represent the kind of store the client will configure.
#[derive(Clone)]
pub enum StoreBuilder {
    /// Represents the builder for the SQLite store.
    #[cfg(feature = "sqlite")]
    Sqlite(SqliteStoreBuilder),

    /// Represents the builder for the IndexedDB store.
    #[cfg(feature = "indexeddb")]
    IndexedDb(IndexedDbStoreBuilder),

    /// Represents the builder for in-memory store.
    InMemory,
}

impl StoreBuilder {
    #[allow(clippy::result_large_err)]
    pub(crate) fn build(&self) -> Result<StoreBuilderOutcome, ClientBuildError> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(config) => config.build(),

            #[cfg(feature = "indexeddb")]
            Self::IndexedDb(config) => config.build(),

            Self::InMemory => Ok(StoreBuilderOutcome::InMemory),
        }
    }
}
