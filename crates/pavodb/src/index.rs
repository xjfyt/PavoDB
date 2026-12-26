use super::*;
use pavodb_analytics::index::Index;
pub use pavodb_analytics::index::IndexBuildTiming;
use std::sync::Weak;

/// Optional BM25 and HNSW accelerator for one immutable snapshot and one node table.
/// Persist separately from the database. A saved index includes indexed text and vectors.
pub struct SearchIndex {
    snapshot: Weak<Graph>,
    index: Index,
}

impl SearchIndex {
    /// Write a new file, refusing to overwrite existing files.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        self.index.save(path.as_ref())
    }
}

impl Session {
    fn index_snapshot(&self) -> Result<Arc<Graph>> {
        if self.failed {
            return Err(transaction("rollback required"));
        }
        match &self.txn {
            None => self.store.snapshot(),
            Some(Transaction::Read(view)) => Ok(Arc::clone(view)),
            Some(Transaction::Write(_)) => Err(transaction(
                "search indexes require a committed read snapshot",
            )),
        }
    }

    /// Build from text fields and/or one JSON vector STRING field, scoped to a single label.
    pub fn build_search_index(
        &self,
        label: &str,
        fields: &[&str],
        embedding: Option<&str>,
        budget: &Budget,
    ) -> Result<SearchIndex> {
        let graph = self.index_snapshot()?;
        Ok(SearchIndex {
            snapshot: Arc::downgrade(&graph),
            index: Index::build(&graph, label, fields, embedding, budget)?,
        })
    }
    /// Build once and separately measure input extraction, vector decoding,
    /// lexical postings, HNSW construction and final metadata preparation.
    /// Snapshot acquisition is outside the clock. See [Self::build_search_index].
    pub fn build_search_index_with_timing(
        &self,
        label: &str,
        fields: &[&str],
        embedding: Option<&str>,
        budget: &Budget,
    ) -> Result<(SearchIndex, IndexBuildTiming)> {
        let graph = self.index_snapshot()?;
        let (index, timing) = Index::build_with_timing(&graph, label, fields, embedding, budget)?;
        Ok((
            SearchIndex {
                snapshot: Arc::downgrade(&graph),
                index,
            },
            timing,
        ))
    }
    /// Reopen a trusted index after comparing its inputs with the pinned graph.
    pub fn open_search_index(
        &self,
        path: impl AsRef<Path>,
        budget: &Budget,
    ) -> Result<SearchIndex> {
        let graph = self.index_snapshot()?;
        Ok(SearchIndex {
            snapshot: Arc::downgrade(&graph),
            index: Index::open(&graph, path.as_ref(), budget)?,
        })
    }
    /// Use within a read transaction if further queries will reference returned IDs.
    /// A stale handle is always rejected; explicitly reopen or rebuild after a commit.
    pub fn search_index(
        &self,
        index: &SearchIndex,
        options: Params,
        budget: &Budget,
    ) -> Result<Output> {
        let graph = self.index_snapshot()?;
        if !index.snapshot.ptr_eq(&Arc::downgrade(&graph)) {
            return Err(transaction("search index belongs to a different snapshot"));
        }
        index.index.search(&options, budget)
    }
}
