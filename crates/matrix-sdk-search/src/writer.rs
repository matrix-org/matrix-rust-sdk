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

use std::sync::{Arc, OnceLock};

use ruma::EventId;
use tantivy::{
    IndexWriter, SegmentMeta, TantivyDocument, TantivyError, Term,
    merge_policy::{LogMergePolicy, MergeCandidate, MergePolicy},
};

use crate::{
    OpStamp,
    error::IndexError,
    schema::{MatrixSearchIndexSchema, RoomMessageSchema},
};

#[derive(Clone, Debug, Default)]
struct PostCommitMergePolicy(Arc<OnceLock<LogMergePolicy>>);

impl MergePolicy for PostCommitMergePolicy {
    fn compute_merge_candidates(&self, segments: &[SegmentMeta]) -> Vec<MergeCandidate> {
        self.0.get().map_or_else(Vec::new, |policy| policy.compute_merge_candidates(segments))
    }
}

pub(crate) struct SearchIndexWriter {
    inner: IndexWriter,
    merge_policy: PostCommitMergePolicy,
    schema: RoomMessageSchema,
}

impl SearchIndexWriter {
    pub(crate) fn new(writer: IndexWriter, schema: RoomMessageSchema) -> Self {
        let merge_policy = PostCommitMergePolicy::default();
        writer.set_merge_policy(Box::new(merge_policy.clone()));
        Self { inner: writer, merge_policy, schema }
    }

    pub(crate) fn add(&self, document: TantivyDocument) -> Result<OpStamp, IndexError> {
        Ok(self.inner.add_document(document)?) // TODO: This is blocking. Handle it.
    }

    pub(crate) fn remove(&self, event_id: &EventId) {
        self.inner
            .delete_term(Term::from_field_text(self.schema.deletion_key(), event_id.as_str()));
    }

    pub(crate) fn commit(&mut self) -> Result<OpStamp, TantivyError> {
        let prepared = self.inner.prepare_commit()?; // TODO: This is blocking. Handle it.
        self.merge_policy.0.get_or_init(|| {
            let mut policy = LogMergePolicy::default();
            policy.set_min_num_segments(2);
            policy
        });
        prepared.commit()
    }

    pub(crate) fn wait_merging_threads(self) -> Result<(), TantivyError> {
        self.inner.wait_merging_threads()
    }
}
