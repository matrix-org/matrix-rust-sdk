// Copyright 2024 The Matrix.org Foundation C.I.C.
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

/// A module for building a [`RoomIndex`]
pub mod builder;

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use once_cell::sync::OnceCell;
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UInt,
};
use tantivy::{
    DateTime, Index, IndexReader, Order, ReloadPolicy, TantivyDocument,
    collector::{Count, MultiCollector, TopDocs},
    directory::error::OpenDirectoryError,
    query::QueryParser,
    schema::Value,
};
use tracing::{debug, error, warn};

use crate::{
    OpStamp, TANTIVY_INDEX_MEMORY_BUDGET,
    error::IndexError,
    schema::{MatrixSearchIndexSchema, RoomMessageSchema},
    writer::SearchIndexWriter,
};

/// The result type for a search operation.
#[derive(Debug)]
pub struct SearchResult {
    /// The total count of search results that were found.
    ///
    /// Might be bigger than the length of [`SearchResult::events`] as the
    /// search is paginated.
    pub total_count: usize,

    /// A list of search results.
    ///
    /// Each entry contains the timestamp and the ID of the event that matched
    /// the search query, newest first. The list may be incomplete because the
    /// search results are paginated; use [`SearchResult::total_count`] to
    /// determine the total number of matching results.
    pub events: Vec<(MilliSecondsSinceUnixEpoch, OwnedEventId)>,
}

/// The subset of an event's data required to index it and later retrieve it.
///
/// Produced by the matrix-sdk layer, which knows how to extract searchable text
/// from each event type. This crate stays agnostic to Matrix event content.
#[derive(Clone)]
pub struct IndexableEvent {
    /// The event's own id (primary key).
    pub(crate) event_id: OwnedEventId,
    /// The id used as the deletion key: the original event id for edits,
    /// otherwise the event's own id.
    pub(crate) original_event_id: OwnedEventId,
    /// The sender of the event.
    pub(crate) sender: OwnedUserId,
    /// The origin server timestamp of the event.
    ///
    /// Please use the `matrix_sdk_common::TimelineEvent::timestamp` as much as
    /// possible as it protects against malformed `origin_server_ts`. At worst,
    /// use the `matrix_sdk_common::serde_helpers::extract_timestamp` function.
    pub(crate) timestamp: Option<MilliSecondsSinceUnixEpoch>,
    /// The text to index for this event.
    pub(crate) body: String,
}

impl fmt::Debug for IndexableEvent {
    /// Don't log bodies
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IndexableEvent")
            .field("event_id", &self.event_id)
            .field("original_event_id", &self.original_event_id)
            .field("sender", &self.sender)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Maximum value for the timestamp to not overflow when converted to
/// nanoseconds by Tantivy. See [`IndexableEvent::new`] to learn more.
const MAX_MILLISECONDS: u64 = (i64::MAX / 1_000_000).cast_unsigned();

impl IndexableEvent {
    /// Create a new [`IndexableEvent`].
    pub fn new(
        event_id: OwnedEventId,
        original_event_id: OwnedEventId,
        sender: OwnedUserId,
        mut timestamp: Option<MilliSecondsSinceUnixEpoch>,
        body: String,
    ) -> Self {
        // Tantivy will transform the number of milliseconds to nanoseconds by
        // multiplying by 1_000_000 ([1]). If the number of milliseconds is too
        // big, the multiplication will overflow.
        //
        // To avoid this panic, we cap the number of milliseconds to a maximum
        // value.
        //
        // [1]: https://github.com/quickwit-oss/tantivy/blob/31ca1a8ba290b425f871d2e2384592045ec01b8d/common/src/datetime.rs#L62-L67
        if let Some(timestamp) = &mut timestamp {
            *timestamp = MilliSecondsSinceUnixEpoch(
                timestamp.get().min(UInt::new_saturating(MAX_MILLISECONDS)),
            );
        }

        Self { event_id, original_event_id, sender, timestamp, body }
    }
}

/// A struct to represent the operations on a [`RoomIndex`]
#[derive(Debug, Clone)]
pub enum RoomIndexOperation {
    /// Add this event to the index.
    Add(IndexableEvent),
    /// Remove all documents in the index where
    /// `MatrixSearchIndexSchema::deletion_key()` matches this event id.
    Remove(OwnedEventId),
    /// Replace all documents in the index where
    /// `MatrixSearchIndexSchema::deletion_key()` matches this event id with the
    /// new event.
    Edit(OwnedEventId, IndexableEvent),
    /// Do nothing.
    Noop,
}

/// A struct that holds all data pertaining to a particular room's message
/// index.
pub struct RoomIndex {
    index: Index,
    schema: RoomMessageSchema,
    query_parser: QueryParser,
    room_id: OwnedRoomId,
    /// Events added but not yet committed, mapping each document's primary key
    /// (event id) to its deletion key (original event id). The deletion key is
    /// needed so that a [`RoomIndex::remove`] in the same uncommitted batch,
    /// which deletes by that key, can reconcile these entries too.
    uncommitted_adds: HashMap<OwnedEventId, OwnedEventId>,
    uncommitted_removes: HashSet<OwnedEventId>,
    /// Cached [`IndexReader`].
    ///
    /// It is costly to create one, so let's keep it in memory when needed; see
    /// [`RoomIndex::reader`] to learn more.
    reader: OnceCell<IndexReader>,
}

impl fmt::Debug for RoomIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomIndex")
            .field("schema", &self.schema)
            .field("room_id", &self.room_id)
            .finish()
    }
}

impl RoomIndex {
    pub(crate) fn new_with(index: Index, schema: RoomMessageSchema, room_id: &RoomId) -> RoomIndex {
        let query_parser = QueryParser::for_index(&index, schema.default_search_fields());
        Self {
            index,
            schema,
            query_parser,
            room_id: room_id.to_owned(),
            uncommitted_adds: HashMap::new(),
            uncommitted_removes: HashSet::new(),
            reader: OnceCell::new(),
        }
    }

    /// Get a [`SearchIndexWriter`] for this index.
    fn writer(&self) -> Result<SearchIndexWriter, IndexError> {
        let writer = self.index.writer(TANTIVY_INDEX_MEMORY_BUDGET)?;
        Ok(SearchIndexWriter::new(writer, self.schema.clone()))
    }

    /// Get or create the cached [`IndexReader`] for this index.
    ///
    /// The reload policy is [`ReloadPolicy::Manual`]: we are the only writer of
    /// this index, and every commit goes through
    /// [`RoomIndex::commit_and_reload`], which reloads explicitly. Tantivy's
    /// default policy would instead spawn one meta file watcher thread per
    /// index, i.e. one per room, and panics if that thread cannot be spawned.
    fn reader(&self) -> Result<&IndexReader, IndexError> {
        self.reader.get_or_try_init(|| {
            Ok(self.index.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()?)
        })
    }

    /// Do the costly part of opening this index ahead of the first search, i.e.
    /// opening all its segments.
    pub fn warm_up(&self) -> Result<(), IndexError> {
        self.reader().map(|_| ())
    }

    /// Commit added events to [`RoomIndex`]. The changes are not reflected in
    /// the search results until the serchers are reloaded.
    ///
    /// Use [`RoomIndex::commit_and_reload`] for this purpose.
    fn commit(&mut self, writer: &mut SearchIndexWriter) -> Result<OpStamp, IndexError> {
        let last_commit_opstamp = writer.commit()?; // TODO: This is blocking. Handle it.
        self.uncommitted_adds.clear();
        self.uncommitted_removes.clear();
        Ok(last_commit_opstamp)
    }

    /// Commit added events to [`RoomIndex`] and update searchers so that they
    /// reflect the state of the last `.commit()`.
    ///
    /// Every commit should be rapidly reflected on your `IndexReader` and you
    /// should not need to call `reload()` at all.
    ///
    /// This automatic reload can take 10s of milliseconds to kick in however,
    /// and in unit tests it can be nice to deterministically force the reload
    /// of searchers.
    fn commit_and_reload(&mut self, writer: &mut SearchIndexWriter) -> Result<OpStamp, IndexError> {
        debug!(
            "RoomIndex: committing and reloading: uncommitted: {:?}, {:?}",
            self.uncommitted_adds, self.uncommitted_removes
        );
        let last_commit_opstamp = self.commit(writer)?;
        self.reader()?.reload()?;
        Ok(last_commit_opstamp)
    }

    /// Search the [`RoomIndex`] for some query. Returns a list of results with
    /// a maximum given length. If `pagination_offset` is set then the results
    /// will start there, i.e.
    ///
    /// if `max_number_of_results = 3` and `pagination_offset = 10` (and there
    /// are a surplus of results) then this will return results `11, 12, 13`
    pub fn search(
        &self,
        query: &str,
        max_number_of_results: usize,
        pagination_offset: Option<usize>,
    ) -> Result<SearchResult, IndexError> {
        let query = self.query_parser.parse_query(query)?;
        let searcher = self.reader()?.searcher();

        let offset = pagination_offset.unwrap_or(0);

        let top_docs = TopDocs::with_limit(max_number_of_results)
            .and_offset(offset)
            .order_by_fast_field::<DateTime>("date", Order::Desc);

        let mut multi = MultiCollector::new();
        let count_handle = multi.add_collector(Count);
        let top_docs_handle = multi.add_collector(top_docs);

        let mut results = searcher.search(&query, &multi)?;
        let mut ret: Vec<(MilliSecondsSinceUnixEpoch, OwnedEventId)> = Vec::new();
        let pk = self.schema.primary_key();

        let result_count = count_handle.extract(&mut results);

        for (date, doc_address) in top_docs_handle.extract(&mut results) {
            // Timestamps are indexed from a `MilliSecondsSinceUnixEpoch`, so
            // they are never negative.
            let timestamp = MilliSecondsSinceUnixEpoch(UInt::new_saturating(
                date.map_or(0, DateTime::into_timestamp_millis).cast_unsigned(),
            ));
            let retrieved_doc: TantivyDocument = searcher.doc(doc_address)?;
            match retrieved_doc.get_first(pk).and_then(|maybe_value| maybe_value.as_str()) {
                Some(value) => match OwnedEventId::try_from(value) {
                    Ok(event_id) => ret.push((timestamp, event_id)),
                    Err(err) => error!("error while parsing event_id from search result: {err:?}"),
                },
                _ => error!("unexpected value type while searching documents"),
            }
        }

        Ok(SearchResult { total_count: result_count, events: ret })
    }

    fn events_to_be_removed(&self, event_id: &EventId) -> Result<Vec<OwnedEventId>, IndexError> {
        Ok(self
            .search(
                format!(
                    "{}:\"{event_id}\"",
                    self.schema.get_field_name(self.schema.deletion_key())
                )
                .as_str(),
                10000,
                None,
            )?
            .events
            .into_iter()
            .map(|(_, id)| id)
            .collect())
    }

    fn add(
        &mut self,
        writer: &mut SearchIndexWriter,
        event: IndexableEvent,
    ) -> Result<(), IndexError> {
        if !self.contains(&event.event_id) {
            writer.add(self.schema.make_doc(event.clone())?)?;
        }
        self.uncommitted_removes.remove(&event.event_id);
        self.uncommitted_adds.insert(event.event_id, event.original_event_id);
        Ok(())
    }

    fn remove(
        &mut self,
        writer: &mut SearchIndexWriter,
        event_id: OwnedEventId,
    ) -> Result<(), IndexError> {
        let events = self.events_to_be_removed(&event_id)?;

        writer.remove(&event_id);

        // Committed documents matching the deletion key.
        for event in events.into_iter() {
            self.uncommitted_adds.remove(&event);
            self.uncommitted_removes.insert(event);
        }

        // Uncommitted documents added in this same batch also get deleted by
        // the term above, so reconcile them too. Otherwise `contains` would
        // still report them as present and a subsequent re-add (e.g. from an
        // edit) would be wrongly skipped, leaving the document deleted.
        let uncommitted: Vec<_> = self
            .uncommitted_adds
            .iter()
            .filter(|(_, deletion_key)| **deletion_key == event_id)
            .map(|(primary_key, _)| primary_key.clone())
            .collect();
        for event in uncommitted {
            self.uncommitted_adds.remove(&event);
            self.uncommitted_removes.insert(event);
        }

        Ok(())
    }

    fn execute_impl(
        &mut self,
        writer: &mut SearchIndexWriter,
        operation: &RoomIndexOperation,
    ) -> Result<(), IndexError> {
        debug!("INDEX: executing {operation:?}");
        match operation.clone() {
            RoomIndexOperation::Add(event) => {
                self.add(writer, event)?;
            }
            RoomIndexOperation::Remove(event_id) => {
                self.remove(writer, event_id)?;
            }
            RoomIndexOperation::Edit(remove_event_id, event) => {
                self.remove(writer, remove_event_id)?;
                self.add(writer, event)?;
            }
            RoomIndexOperation::Noop => {}
        }
        Ok(())
    }

    /// Execute [`RoomIndexOperation`] with retry
    fn execute_with_retry(
        &mut self,
        writer: &mut SearchIndexWriter,
        operation: &RoomIndexOperation,
        retries: usize,
    ) -> Result<(), IndexError> {
        let mut num_tries = 0;

        while let Err(err) = self.execute_impl(writer, operation) {
            if num_tries == retries {
                return Err(err);
            }
            match err {
                // Retry
                IndexError::TantivyError(_)
                | IndexError::IndexSchemaError(_)
                | IndexError::IndexWriteError(_)
                | IndexError::IO(_) => {
                    num_tries += 1;
                }
                IndexError::OpenDirectoryError(ref e) => match e {
                    // Retry
                    OpenDirectoryError::IoError { io_error: _, directory_path: _ } => {
                        num_tries += 1;
                    }
                    // Bubble
                    OpenDirectoryError::DoesNotExist(_)
                    | OpenDirectoryError::FailedToCreateTempDir(_)
                    | OpenDirectoryError::NotADirectory(_) => return Err(err),
                },
                // Bubble
                IndexError::QueryParserError(_) => return Err(err),
                // Ignore
                IndexError::CannotIndexRedactedMessage
                | IndexError::EmptyMessage
                | IndexError::MessageTypeNotSupported => break,
            }
            debug!("Failed to execute operation in room index (try {num_tries}): {err}");
        }
        Ok(())
    }

    /// Execute [`RoomIndexOperation`]
    ///
    /// If an error occurs, retry 5 times if possible.
    ///
    /// This which will add/remove/edit an event in the index based on the
    /// operation.
    ///
    /// Prefer [`RoomIndex::bulk_execute`] for multiple operations.
    pub fn execute(&mut self, operation: RoomIndexOperation) -> Result<(), IndexError> {
        let mut writer = self.writer()?;
        self.execute_with_retry(&mut writer, &operation, 5)?;
        self.commit_and_reload(&mut writer)?;
        Ok(())
    }

    /// Bulk execute [`RoomIndexOperation`]s
    ///
    /// If an error occurs in the batch it retries 5 times if possible.
    ///
    /// This which will add/remove/edit an events in the index based on the
    /// operations.
    ///
    /// Waits for background merge threads to prevent racing with subsequent
    /// calls.
    pub fn bulk_execute(&mut self, operations: Vec<RoomIndexOperation>) -> Result<(), IndexError> {
        let mut writer = self.writer()?;
        let mut operations = operations.into_iter();
        let mut next_operation = operations.next();

        while let Some(ref operation) = next_operation {
            self.execute_with_retry(&mut writer, operation, 5)?;
            next_operation = operations.next();
        }

        self.commit_and_reload(&mut writer)?;
        writer.wait_merging_threads()?;

        Ok(())
    }

    fn contains(&self, event_id: &EventId) -> bool {
        let search_result = self.search(
            format!("{}:\"{event_id}\"", self.schema.get_field_name(self.schema.primary_key()))
                .as_str(),
            1,
            None,
        );
        match search_result {
            Ok(results) => {
                !self.uncommitted_removes.contains(event_id)
                    && (!results.events.is_empty() || self.uncommitted_adds.contains_key(event_id))
            }
            Err(err) => {
                warn!("Failed to check if event has been indexed, assuming it has: {err}");
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, error::Error};

    use matrix_sdk_test::event_factory::EventFactory;
    use ruma::{
        EventId, event_id,
        events::{
            AnySyncMessageLikeEvent,
            room::message::{
                MessageType, OriginalSyncRoomMessageEvent, Relation,
                RoomMessageEventContentWithoutRelation,
            },
        },
        room_id, user_id,
    };

    use super::{
        IndexableEvent, MAX_MILLISECONDS, MilliSecondsSinceUnixEpoch, RoomIndex,
        RoomIndexOperation, UInt, builder::RoomIndexBuilder,
    };
    use crate::error::IndexError;

    /// Build an [`IndexableEvent`] from a text room message (tests only handle
    /// text).
    fn to_indexable(event: &OriginalSyncRoomMessageEvent) -> IndexableEvent {
        let MessageType::Text(content) = &event.content.msgtype else {
            panic!("test helper only supports text messages")
        };
        let original_event_id = match &event.content.relates_to {
            Some(Relation::Replacement(replacement)) => replacement.event_id.clone(),
            _ => event.event_id.clone(),
        };

        IndexableEvent::new(
            event.event_id.clone(),
            original_event_id,
            event.sender.clone(),
            Some(event.origin_server_ts),
            content.body.clone(),
        )
    }

    /// Helper function to add a regular message to the index
    ///
    /// # Panic
    ///
    /// Panics when event is not an [`OriginalSyncRoomMessageEvent`] with no
    /// relations.
    fn index_message(
        index: &mut RoomIndex,
        event: AnySyncMessageLikeEvent,
    ) -> Result<(), IndexError> {
        if let AnySyncMessageLikeEvent::RoomMessage(ev) = event
            && let Some(ev) = ev.as_original()
            && ev.content.relates_to.is_none()
        {
            return index.execute(RoomIndexOperation::Add(to_indexable(ev)));
        }
        panic!("Event was not a relationless OriginalSyncRoomMessageEvent.")
    }

    /// Helper function to remove events to the index
    fn index_remove(index: &mut RoomIndex, event_id: &EventId) -> Result<(), IndexError> {
        index.execute(RoomIndexOperation::Remove(event_id.to_owned()))
    }

    /// Helper function to edit events in index
    ///
    /// Edit event with `event_id` into new [`OriginalSyncRoomMessageEvent`]
    fn index_edit(
        index: &mut RoomIndex,
        event_id: &EventId,
        new: OriginalSyncRoomMessageEvent,
    ) -> Result<(), IndexError> {
        index.execute(RoomIndexOperation::Edit(event_id.to_owned(), to_indexable(&new)))
    }

    #[test]
    fn test_add_event() {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event = EventFactory::new()
            .text_msg("event message")
            .event_id(event_id!("$event_id:localhost"))
            .room(room_id)
            .sender(user_id!("@user_id:localhost"))
            .into_any_sync_message_like_event();

        index_message(&mut index, event).expect("failed to add event");
    }

    #[test]
    fn test_encrypted_index_is_recreated_with_another_key() {
        let tmpdir = tempfile::tempdir().unwrap();
        let room_id = room_id!("!r");
        let add = RoomIndexOperation::Add(IndexableEvent::new(
            event_id!("$ev").to_owned(),
            event_id!("$ev").to_owned(),
            user_id!("@mnt_io:matrix.org").to_owned(),
            None,
            "body".to_owned(),
        ));

        let mut index = RoomIndexBuilder::new_on_disk(tmpdir.path().to_path_buf(), room_id)
            .encrypted("key")
            .build()
            .unwrap();
        index.execute(add).unwrap();
        assert_eq!(index.search("body", 10, None).unwrap().events.len(), 1);
        drop(index);

        // The index can't be decrypted with another key, so it's
        // recreated, empty.
        let index = RoomIndexBuilder::new_on_disk(tmpdir.path().to_path_buf(), room_id)
            .encrypted("another key")
            .build()
            .unwrap();
        assert!(index.search("body", 10, None).unwrap().events.is_empty());
    }

    #[test]
    fn test_commits_are_merged_into_a_single_segment() {
        let tmpdir = tempfile::tempdir().unwrap();
        let mut index = RoomIndexBuilder::new_on_disk(tmpdir.path().to_path_buf(), room_id!("!r"))
            .unencrypted()
            .build()
            .unwrap();

        for nth in 0..10 {
            let event_id = EventId::parse(format!("$ev{nth}")).unwrap();
            index
                .bulk_execute(vec![RoomIndexOperation::Add(IndexableEvent::new(
                    event_id.clone(),
                    event_id,
                    user_id!("@mnt_io:matrix.org").to_owned(),
                    None,
                    "body".to_owned(),
                ))])
                .unwrap();
        }

        assert_eq!(index.index.searchable_segment_ids().unwrap().len(), 1);
        assert_eq!(index.search("body", 100, None).unwrap().events.len(), 10);
    }

    #[test]
    fn test_bulk_remove_and_add_merges_into_a_single_segment() {
        let tmpdir = tempfile::tempdir().unwrap();
        let mut index = RoomIndexBuilder::new_on_disk(tmpdir.path().to_path_buf(), room_id!("!r"))
            .unencrypted()
            .build()
            .unwrap();

        let make_add = |event_id: &EventId| {
            RoomIndexOperation::Add(IndexableEvent::new(
                event_id.to_owned(),
                event_id.to_owned(),
                user_id!("@mnt_io:matrix.org").to_owned(),
                None,
                "body".to_owned(),
            ))
        };

        let ev0 = event_id!("$ev0");
        let ev1 = event_id!("$ev1");
        let ev2 = event_id!("$ev2");

        index.execute(make_add(ev0)).unwrap();
        index.execute(make_add(ev1)).unwrap();

        index
            .bulk_execute(vec![RoomIndexOperation::Remove(ev0.to_owned()), make_add(ev2)])
            .unwrap();

        assert_eq!(index.index.searchable_segment_ids().unwrap().len(), 1);
        assert_eq!(index.search("body", 100, None).unwrap().events.len(), 2);
    }

    #[test]
    fn test_add_event_with_no_timestamp() {
        let mut index = RoomIndexBuilder::new_in_memory(room_id!("!r")).build();

        index
            .execute(RoomIndexOperation::Add(IndexableEvent::new(
                event_id!("$ev").to_owned(),
                event_id!("$ev").to_owned(),
                user_id!("@mnt_io:matrix.org").to_owned(),
                None,
                "body".to_owned(),
            )))
            .expect("failed to add event");
    }

    #[test]
    fn test_add_event_with_raw_malformed_timestamp_must_not_panic() {
        let mut index = RoomIndexBuilder::new_in_memory(room_id!("!r")).build();

        index
            .execute(RoomIndexOperation::Add(IndexableEvent::new(
                event_id!("$ev").to_owned(),
                event_id!("$ev").to_owned(),
                user_id!("@mnt_io:matrix.org").to_owned(),
                Some(MilliSecondsSinceUnixEpoch(UInt::new(151393755000000).unwrap())),
                "body".to_owned(),
            )))
            .expect("failed to add event");
    }

    #[test]
    fn test_add_event_with_malformed_timestamp_must_not_panic() {
        let room_id = room_id!("!r");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let body = "body".to_owned();
        let event = EventFactory::new()
            .server_ts(151393755000000)
            .text_msg(body.clone())
            .event_id(event_id!("$ev"))
            .room(room_id)
            .sender(user_id!("@mnt_io:matrix.org"))
            .into_event();

        index
            .execute(RoomIndexOperation::Add(IndexableEvent::new(
                event.event_id().unwrap().to_owned(),
                event.event_id().unwrap().to_owned(),
                event.sender().unwrap(),
                event.timestamp(),
                body,
            )))
            .expect("failed to add event");
    }

    #[test]
    fn test_indexable_event_timestamp_is_capped() {
        let event_id = event_id!("$ev").to_owned();
        let sender = user_id!("@mnt_io:matrix.org").to_owned();
        let body = "body".to_owned();

        // Not capped.
        let event = IndexableEvent::new(
            event_id.clone(),
            event_id.clone(),
            sender.clone(),
            Some(MilliSecondsSinceUnixEpoch(UInt::new(MAX_MILLISECONDS).unwrap())),
            body.clone(),
        );
        assert_eq!(event.timestamp.unwrap().get(), UInt::new(MAX_MILLISECONDS).unwrap());

        // Capped!
        let event = IndexableEvent::new(
            event_id.clone(),
            event_id,
            sender,
            Some(MilliSecondsSinceUnixEpoch(UInt::new(MAX_MILLISECONDS + 42).unwrap())),
            body,
        );
        assert_eq!(event.timestamp.unwrap().get(), UInt::new(MAX_MILLISECONDS).unwrap());
    }

    #[test]
    fn test_search_populated_index() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id_1 = event_id!("$event_id_1:localhost");
        let event_id_2 = event_id!("$event_id_2:localhost");
        let event_id_3 = event_id!("$event_id_3:localhost");
        let user_id = user_id!("@user_id:localhost");
        let f = EventFactory::new().room(room_id).sender(user_id);

        index_message(
            &mut index,
            f.text_msg("This is a sentence")
                .event_id(event_id_1)
                .into_any_sync_message_like_event(),
        )?;

        index_message(
            &mut index,
            f.text_msg("All new words").event_id(event_id_2).into_any_sync_message_like_event(),
        )?;

        index_message(
            &mut index,
            f.text_msg("A similar sentence")
                .event_id(event_id_3)
                .into_any_sync_message_like_event(),
        )?;

        let result = index.search("sentence", 10, None).expect("search failed with: {result:?}");
        let result: HashSet<_> = result.events.iter().map(|(_, id)| id).collect();

        let true_value = [event_id_1.to_owned(), event_id_3.to_owned()];
        let true_value: HashSet<_> = true_value.iter().collect();

        assert_eq!(result, true_value, "search result not correct: {result:?}");

        Ok(())
    }

    #[test]
    fn test_search_empty_index() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let index = RoomIndexBuilder::new_in_memory(room_id).build();

        let result = index.search("sentence", 10, None).expect("search failed with: {result:?}");

        assert!(result.events.is_empty(), "search result not empty: {result:?}");

        Ok(())
    }

    #[test]
    fn test_index_contains_false() {
        let room_id = room_id!("!room_id:localhost");
        let index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id = event_id!("$event_id:localhost");

        assert!(!index.contains(event_id), "Index should not contain event");
    }

    #[test]
    fn test_index_contains_true() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id = event_id!("$event_id:localhost");
        let event = EventFactory::new()
            .text_msg("This is a sentence")
            .event_id(event_id)
            .room(room_id)
            .sender(user_id!("@user_id:localhost"))
            .into_any_sync_message_like_event();

        index_message(&mut index, event)?;

        assert!(index.contains(event_id), "Index should contain event");

        Ok(())
    }

    #[test]
    fn test_index_add_idempotency() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id = event_id!("$event_id:localhost");
        let event = EventFactory::new()
            .text_msg("This is a sentence")
            .event_id(event_id)
            .room(room_id)
            .sender(user_id!("@user_id:localhost"))
            .into_any_sync_message_like_event();

        index_message(&mut index, event.clone())?;

        assert!(index.contains(event_id), "Index should contain event");

        // indexing again should do nothing
        index_message(&mut index, event)?;

        assert!(index.contains(event_id), "Index should still contain event");

        let result = index.search("sentence", 10, None).expect("search failed with: {result:?}");

        assert_eq!(result.events.len(), 1, "Index should have ignored second indexing");

        Ok(())
    }

    #[test]
    fn test_remove_event() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let event_id = event_id!("$event_id:localhost");
        let user_id = user_id!("@user_id:localhost");
        let f = EventFactory::new().room(room_id).sender(user_id);

        let event =
            f.text_msg("This is a sentence").event_id(event_id).into_any_sync_message_like_event();

        index_message(&mut index, event)?;

        assert!(index.contains(event_id), "Index should contain event");

        index_remove(&mut index, event_id)?;

        assert!(!index.contains(event_id), "Index should not contain event");

        Ok(())
    }

    #[test]
    fn test_edit_removes_old_and_adds_new_event() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let old_event_id = event_id!("$old_event_id:localhost");
        let user_id = user_id!("@user_id:localhost");
        let f = EventFactory::new().room(room_id).sender(user_id);

        let old_event = f
            .text_msg("This is a sentence")
            .event_id(old_event_id)
            .into_any_sync_message_like_event();

        index_message(&mut index, old_event)?;

        assert!(index.contains(old_event_id), "Index should contain event");

        let new_event_id = event_id!("$new_event_id:localhost");
        let edit = f
            .text_msg("This is a brand new sentence!")
            .edit(
                old_event_id,
                RoomMessageEventContentWithoutRelation::text_plain("This is a brand new sentence!"),
            )
            .event_id(new_event_id)
            .into_original_sync_room_message_event();

        index_edit(&mut index, old_event_id, edit)?;

        assert!(!index.contains(old_event_id), "Index should not contain old event");
        assert!(index.contains(new_event_id), "Index should contain edited event");

        Ok(())
    }

    #[test]
    fn test_bulk_add_then_edit_same_event_keeps_it_indexed() -> Result<(), Box<dyn Error>> {
        let room_id = room_id!("!room_id:localhost");
        let mut index = RoomIndexBuilder::new_in_memory(room_id).build();

        let original_id = event_id!("$original:localhost");
        let edit_id = event_id!("$edit:localhost");
        let user_id = user_id!("@user_id:localhost");
        let f = EventFactory::new().room(room_id).sender(user_id);

        let edit = f
            .text_msg("* brand new sentence")
            .edit(
                original_id,
                RoomMessageEventContentWithoutRelation::text_plain("brand new sentence"),
            )
            .event_id(edit_id)
            .into_original_sync_room_message_event();
        let edit = to_indexable(&edit);

        // An original and its edit arriving in the same batch produce an `Add`
        // and an `Edit` of the same document. The `Edit`'s removal must not
        // drop the document added earlier in the same uncommitted batch.
        index.bulk_execute(vec![
            RoomIndexOperation::Add(edit.clone()),
            RoomIndexOperation::Edit(original_id.to_owned(), edit),
        ])?;

        assert!(index.contains(edit_id), "Edited document should be indexed");

        let result = index.search("sentence", 10, None)?;
        assert_eq!(result.total_count, 1, "Search should return the total count of results it got");
        assert_eq!(
            result.events.len(),
            1,
            "Search should find the edited document, got {result:?}"
        );
        assert_eq!(result.events[0].1, edit_id, "unexpected event id: {result:?}");

        Ok(())
    }
}
