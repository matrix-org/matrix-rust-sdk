use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use ruma::{OwnedRoomId, RoomId};
use tantivy::{
    Index,
    directory::{MmapDirectory, error::OpenDirectoryError},
};
use tracing::warn;
use zeroize::Zeroizing;

use crate::{
    encrypted::encrypted_dir::EncryptedMmapDirectory,
    error::IndexError,
    index::RoomIndex,
    schema::{MatrixSearchIndexSchema, RoomMessageSchema},
};

/// The characters percent-encoded in a directory name on Windows: the ones
/// Windows refuses in a file name, the space, which it strips from the end of
/// one, and `%` itself.
const WINDOWS_PERCENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'%')
    .add(b'*')
    .add(b'/')
    .add(b':')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'\\')
    .add(b'|');

/// The name of the directory holding the on-disk index of a room.
///
/// This is the room ID, except on Windows: Windows file names can't contain
/// `:` (which every room ID before room version 12 contains), `<>"/\|?*`, or
/// control characters, and lose a `.` or space at the end. There, those
/// characters, `%` itself, and anything that isn't ASCII are percent-encoded
/// (`%3A`). Other platforms keep using the plain room ID, so existing indexes
/// stay where they are.
pub fn index_folder_name(room_id: &RoomId) -> String {
    folder_name(room_id.as_str(), cfg!(windows))
}

/// The directory name for `id`; `encode` makes it one Windows accepts and
/// keeps unchanged.
fn folder_name(id: &str, encode: bool) -> String {
    if !encode {
        return id.to_owned();
    }
    let name = utf8_percent_encode(id, WINDOWS_PERCENT_ENCODE_SET).to_string();
    match name.strip_suffix('.') {
        Some(rest) => format!("{rest}%2E"),
        None => name,
    }
}

/// Builder for [`RoomIndex`].
pub struct RoomIndexBuilder {}

impl RoomIndexBuilder {
    /// Make an index on disk
    pub fn new_on_disk<R: Into<OwnedRoomId>>(
        path: PathBuf,
        room_id: R,
    ) -> PhysicalRoomIndexBuilder {
        PhysicalRoomIndexBuilder::new(path, room_id.into())
    }

    /// Make an index in memory
    pub fn new_in_memory<R: Into<OwnedRoomId>>(room_id: R) -> MemoryRoomIndexBuilder {
        MemoryRoomIndexBuilder::new(room_id.into())
    }
}

/// Incomplete builder for [`RoomIndex`] on disk.
pub struct PhysicalRoomIndexBuilder {
    path: PathBuf,
    room_id: OwnedRoomId,
}

impl PhysicalRoomIndexBuilder {
    /// Make an new [`PhysicalRoomIndexBuilder`]
    pub(crate) fn new(path: PathBuf, room_id: OwnedRoomId) -> PhysicalRoomIndexBuilder {
        PhysicalRoomIndexBuilder { path, room_id }
    }

    /// Make an unencrypted index
    pub fn unencrypted(&self) -> UnencryptedPhysicalRoomIndexBuilder {
        UnencryptedPhysicalRoomIndexBuilder {
            path: self.path.clone(),
            room_id: self.room_id.clone(),
        }
    }

    /// Make an index encrypted with the given high-entropy key
    pub fn encrypted<K: Into<String>>(&self, key: K) -> EncryptedPhysicalRoomIndexBuilder {
        EncryptedPhysicalRoomIndexBuilder {
            path: self.path.clone(),
            room_id: self.room_id.clone(),
            key: Zeroizing::new(key.into()),
        }
    }
}

/// Complete builder for [`RoomIndex`] on disk.
pub struct UnencryptedPhysicalRoomIndexBuilder {
    path: PathBuf,
    room_id: OwnedRoomId,
}

impl UnencryptedPhysicalRoomIndexBuilder {
    /// Build the [`RoomIndex`]
    pub fn build(&self) -> Result<RoomIndex, IndexError> {
        let path = self.path.join(index_folder_name(&self.room_id));
        let mmap_dir = match MmapDirectory::open(path) {
            Ok(dir) => Ok(dir),
            Err(err) => match err {
                OpenDirectoryError::DoesNotExist(path) => {
                    fs::create_dir_all(path.clone()).map_err(|err| {
                        OpenDirectoryError::IoError {
                            io_error: Arc::new(err),
                            directory_path: path.to_path_buf(),
                        }
                    })?;
                    MmapDirectory::open(path)
                }
                _ => Err(err),
            },
        }?;
        let schema = RoomMessageSchema::new();
        let index = Index::open_or_create(mmap_dir, schema.as_tantivy_schema())?;
        Ok(RoomIndex::new_with(index, schema, &self.room_id))
    }
}

/// Complete builder for [`RoomIndex`] on disk.
pub struct EncryptedPhysicalRoomIndexBuilder {
    path: PathBuf,
    room_id: OwnedRoomId,
    key: Zeroizing<String>,
}

impl EncryptedPhysicalRoomIndexBuilder {
    /// Build the [`RoomIndex`].
    ///
    /// An existing index that can't be opened, e.g. because it was encrypted
    /// with another key or in an older format, is deleted and recreated.
    pub fn build(&self) -> Result<RoomIndex, IndexError> {
        let path = self.path.join(index_folder_name(&self.room_id));

        // Any failure to open recreates the index, as it can't tell a wrong
        // key from other errors.
        self.open(&path).or_else(|err| {
            warn!(room_id = %self.room_id, "Recreating the search index: {err}");
            fs::remove_dir_all(&path)?;
            self.open(&path)
        })
    }

    fn open(&self, path: &Path) -> Result<RoomIndex, IndexError> {
        let mmap_dir = EncryptedMmapDirectory::open_or_create(path, &self.key)?;
        let schema = RoomMessageSchema::new();
        let index = Index::open_or_create(mmap_dir, schema.as_tantivy_schema())?;
        Ok(RoomIndex::new_with(index, schema, &self.room_id))
    }
}

/// Builder for [`RoomIndex`] in memory
pub struct MemoryRoomIndexBuilder {
    room_id: OwnedRoomId,
}

impl MemoryRoomIndexBuilder {
    /// Make an new [`MemoryIndexBuilder`]
    pub(crate) fn new(room_id: OwnedRoomId) -> MemoryRoomIndexBuilder {
        MemoryRoomIndexBuilder { room_id }
    }

    /// Build the [`RoomIndex`]
    pub fn build(&self) -> RoomIndex {
        let schema = RoomMessageSchema::new();
        let index = Index::create_in_ram(schema.as_tantivy_schema());
        RoomIndex::new_with(index, schema, &self.room_id)
    }
}

#[cfg(test)]
mod tests {
    use percent_encoding::percent_decode_str;
    use ruma::room_id;

    use super::*;

    #[test]
    fn folder_names_are_valid_on_windows_and_unique() {
        for id in [
            "!abc:example.org",
            "!a%3A:x",
            "!5KTLlATGHQP6EkpyGaa0qFAPLMfLE6t3iqRpElqPEgQ",
            "!wéird<>|?*\"\\:\u{1}x",
            "!abc:example.org.",
            "!abc:example.org..",
            "!abc:example.org ",
        ] {
            let name = folder_name(id, true);
            assert!(
                !name.contains(|c: char| "<>:\"/\\|?*".contains(c) || c.is_ascii_control()),
                "{name}"
            );
            assert!(!name.ends_with(['.', ' ']), "{name}");
            assert_eq!(percent_decode_str(&name).decode_utf8().unwrap(), id);
            assert_eq!(folder_name(id, false), id, "other platforms keep the room ID");
        }
        assert_eq!(folder_name("!abc:example.org", true), "!abc%3Aexample.org");
        assert_eq!(folder_name("!abc:example.org.", true), "!abc%3Aexample.org%2E");
        assert_eq!(
            folder_name("!5KTLlATGHQP6EkpyGaa0qFAPLMfLE6t3iqRpElqPEgQ", true),
            "!5KTLlATGHQP6EkpyGaa0qFAPLMfLE6t3iqRpElqPEgQ"
        );
    }

    #[test]
    fn room_ids_differing_in_a_final_dot_get_their_own_directory() {
        let dir = tempfile::tempdir().unwrap();
        for room in [room_id!("!abc:example.org"), room_id!("!abc:example.org.")] {
            let path = dir.path().join(index_folder_name(room));
            assert!(!path.exists());
            RoomIndexBuilder::new_on_disk(dir.path().to_path_buf(), room)
                .unencrypted()
                .build()
                .expect("opens");
            assert!(path.is_dir());
        }
    }

    #[test]
    fn index_opens_on_disk_for_any_room_id() {
        let dir = std::env::temp_dir().join(format!("mss-folders-{}", std::process::id()));
        for room in
            [room_id!("!abc:example.org"), room_id!("!5KTLlATGHQP6EkpyGaa0qFAPLMfLE6t3iqRpElqPEgQ")]
        {
            RoomIndexBuilder::new_on_disk(dir.clone(), room)
                .encrypted("pw")
                .build()
                .expect("opens");
            assert!(dir.join(index_folder_name(room)).is_dir());
        }
        fs::remove_dir_all(&dir).ok();
    }
}
