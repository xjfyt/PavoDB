//! 单写者与不可变读快照。内存写时复制，磁盘按记录增量提交。
#![forbid(unsafe_code)]

mod disk;
mod index;
mod reader;
mod records;
pub use reader::{
    IndexAudit, PointSnapshot, PointWriter, ReadAccess, ReadCounts, RecordInfo, RecordKind,
    RecordReader,
};

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use disk::{Disk, Mode};
use pavodb_contracts::{Budget, Error, Graph, Result};

fn storage(err: impl std::fmt::Display) -> Error {
    Error::new("storage", err.to_string())
}

/// Per-open policy for the sum of serialized v2 table definitions, nodes and
/// relationships. Never stored in the file. This is not a memory limit:
/// all records and their indexes are still loaded at open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreOptions {
    max_graph_bytes: u64,
    max_open_records: Option<u64>,
}

impl StoreOptions {
    pub const DEFAULT_MAX_GRAPH_BYTES: u64 = 256 * 1024 * 1024;
    /// Opt-in ceiling. Avoid accepting more bytes than the platform can
    /// represent in CommitStats, even for a full snapshot import.
    pub const MAX_GRAPH_BYTES: u64 = if usize::BITS >= 64 {
        4 * 1024 * 1024 * 1024
    } else {
        Self::DEFAULT_MAX_GRAPH_BYTES
    };

    /// Validate a nonzero v2 logical size limit before touching any file.
    pub fn new(max_graph_bytes: u64) -> Result<Self> {
        if !(1..=Self::MAX_GRAPH_BYTES).contains(&max_graph_bytes) {
            return Err(storage(format!(
                "max_graph_bytes must be between 1 and {}",
                Self::MAX_GRAPH_BYTES
            )));
        }
        Ok(Self {
            max_graph_bytes,
            max_open_records: None,
        })
    }

    pub fn max_graph_bytes(self) -> u64 {
        self.max_graph_bytes
    }

    /// Reject full opens that need more than this number of nodes and
    /// relationships. Zero accepts empty v2 graphs. Legacy v1 has no
    /// independently checkable counts and is rejected with this option.
    /// It never limits writes or record-at-a-time access. This is not an
    /// allocator limit: use a process memory cap when required.
    #[must_use]
    pub fn with_max_open_records(self, records: u64) -> Self {
        Self {
            max_open_records: Some(records),
            ..self
        }
    }

    /// The optional full-open record count threshold for this handle.
    pub fn max_open_records(self) -> Option<u64> {
        self.max_open_records
    }

    fn check(self, size: u64) -> Result<()> {
        if size > self.max_graph_bytes {
            return Err(storage(format!(
                "v2 combined record values exceed max_graph_bytes={}",
                self.max_graph_bytes
            )));
        }
        Ok(())
    }
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            max_graph_bytes: Self::DEFAULT_MAX_GRAPH_BYTES,
            max_open_records: None,
        }
    }
}

#[derive(Clone)]
pub struct Store(Arc<Inner>);

struct Inner {
    // None 表示持久化中断，必须关闭重开以确定最新提交。
    current: RwLock<Option<Arc<Graph>>>,
    writing: AtomicBool,
    indexes_verified: AtomicBool,
    disk: Option<Disk>,
    options: StoreOptions,
}

impl Store {
    pub fn memory() -> Self {
        Self::new(Graph::default(), None, StoreOptions::default())
    }

    /// 新建 v2 或打开现有本地文件。v1 只读，不自动升级。
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_options(path, StoreOptions::default())
    }

    /// Same as [`Self::open`] with an explicit v2 size policy.
    pub fn open_with_options(path: &Path, options: StoreOptions) -> Result<Self> {
        Self::open_mode(path, Mode::OpenOrCreate, options)
    }

    /// Atomically create an exclusively locked v2 file. Never open an existing path.
    pub fn create_new(path: &Path) -> Result<Self> {
        Self::create_new_with_options(path, StoreOptions::default())
    }

    /// Same as [`Self::create_new`] with an explicit v2 size policy.
    pub fn create_new_with_options(path: &Path, options: StoreOptions) -> Result<Self> {
        Self::open_mode(path, Mode::CreateNew, options)
    }

    /// Exclusively lock an existing database. Never create a missing path.
    pub fn open_existing(path: &Path) -> Result<Self> {
        Self::open_existing_with_options(path, StoreOptions::default())
    }

    /// Same as [`Self::open_existing`] with an explicit v2 size policy.
    pub fn open_existing_with_options(path: &Path, options: StoreOptions) -> Result<Self> {
        Self::open_mode(path, Mode::Existing, options)
    }

    /// Open an existing file without creation, recovery, or write access.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        Self::open_read_only_with_options(path, StoreOptions::default())
    }

    /// Same as [`Self::open_read_only`] with an explicit v2 size policy.
    pub fn open_read_only_with_options(path: &Path, options: StoreOptions) -> Result<Self> {
        Self::open_mode(path, Mode::ReadOnly, options)
    }

    fn open_mode(path: &Path, mode: Mode, options: StoreOptions) -> Result<Self> {
        let (disk, graph) = Disk::open(path, mode, options)?;
        Ok(Self::new(graph, Some(disk), options))
    }

    /// Policy held by this owner and all its clones. The limit applies to
    /// v2 storage only, not an in-memory graph or the legacy v1 reader.
    pub fn options(&self) -> StoreOptions {
        self.0.options
    }

    pub fn is_read_only(&self) -> bool {
        self.0.disk.as_ref().is_some_and(Disk::is_read_only)
    }

    fn new(graph: Graph, disk: Option<Disk>, options: StoreOptions) -> Self {
        Self(Arc::new(Inner {
            current: RwLock::new(Some(Arc::new(graph))),
            writing: AtomicBool::new(false),
            indexes_verified: AtomicBool::new(false),
            disk,
            options,
        }))
    }

    /// 固定一个已提交版本。返回后不再持有任何锁。
    pub fn snapshot(&self) -> Result<Arc<Graph>> {
        self.0
            .current
            .read()
            .map_err(storage)?
            .clone()
            .ok_or_else(|| storage("commit outcome uncertain; reopen the store"))
    }

    /// Current v2 optional index definitions. Reading them does not verify
    /// every index key. Replacement requires an exclusive offline operation.
    pub fn active_property_indexes(&self) -> Result<Vec<(String, String)>> {
        let graph = self.snapshot()?;
        match &self.0.disk {
            Some(disk) => disk.active_properties(&graph, self.options()),
            None => Ok(Vec::new()),
        }
    }

    /// 写者已存在时立即报错。写事务可独立于发起它的 Store 继续存活。
    pub fn begin(&self) -> Result<WriteTxn> {
        if self.is_read_only() {
            return Err(Error::new("transaction", "read-only database"));
        }
        self.0
            .writing
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| Error::new("transaction", "another writer is active"))?;
        // 在第一个可能失败的步骤之前接管写者标志。
        let lease = Writer(self.0.clone());
        let graph = self.snapshot()?;
        Ok(WriteTxn { lease, graph })
    }
}

struct Writer(Arc<Inner>);

impl Drop for Writer {
    fn drop(&mut self) {
        self.0.writing.store(false, Ordering::Release);
    }
}

#[must_use = "dropping a write transaction rolls it back"]
pub struct WriteTxn {
    lease: Writer,
    graph: Arc<Graph>,
}

/// Logical data changes in a v2 disk commit. Excludes metadata, keys and storage overhead.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CommitStats {
    /// Count of inserted, replaced or deleted schema/entity records.
    pub changed_records: usize,
    /// JSON value bytes written. Deletions contribute zero.
    pub encoded_bytes: usize,
}

impl WriteTxn {
    pub fn view(&self) -> &Graph {
        &self.graph
    }

    pub fn graph(&mut self) -> &mut Graph {
        // The committed baseline stays pinned until this writer publishes.
        if Arc::get_mut(&mut self.graph).is_none() {
            self.graph = Arc::new(self.graph.fork_for_write());
        }
        Arc::make_mut(&mut self.graph)
    }

    /// 校验和序列化失败时直接回滚。同步写入阶段失败时封存句柄。
    pub fn commit(self) -> Result<()> {
        self.commit_with_stats().map(drop)
    }

    pub fn commit_with_stats(self) -> Result<CommitStats> {
        self.commit_inner(None)
    }

    /// As for commit(), but let a cancelled import stop after validation,
    /// before staging any changes. A durable commit is never interrupted.
    #[doc(hidden)]
    pub fn commit_with_budget(self, budget: &Budget) -> Result<()> {
        budget.check()?;
        self.commit_inner(Some(budget)).map(drop)
    }

    fn commit_inner(mut self, budget: Option<&Budget>) -> Result<CommitStats> {
        // The writer lease makes this baseline stable until publication.
        let baseline = self
            .lease
            .0
            .current
            .read()
            .map_err(storage)?
            .clone()
            .ok_or_else(|| storage("commit outcome uncertain; reopen the store"))?;
        if Arc::ptr_eq(&baseline, &self.graph) {
            return Ok(CommitStats::default());
        }
        self.graph.validate_for_commit(&baseline)?;
        if let Some(budget) = budget {
            budget.check()?;
        }
        // A typed SET to the existing value, a write with no matches, and
        // CREATE IF NOT EXISTS can all request a mutable graph without any
        // changes. Committed schemas cannot be replaced. Empty journals
        // prove both record roots are untouched. Retain the old snapshot
        // and avoid starting a synchronous disk transaction in that case.
        if self.graph.epoch == baseline.epoch
            && self.graph.next_id() == baseline.next_id()
            && self
                .graph
                .nodes
                .touched_since(&baseline.nodes)
                .is_some_and(|ids| ids.is_empty())
            && self
                .graph
                .edges
                .touched_since(&baseline.edges)
                .is_some_and(|ids| ids.is_empty())
        {
            return Ok(CommitStats::default());
        }
        if let Some(disk) = &self.lease.0.disk {
            // All subsequent commits maintain the verified indexes under
            // this same exclusive file lock. No extra work for empty commits.
            let owner = &self.lease.0;
            if let Disk::Writable(db) = disk
                && !owner.indexes_verified.load(Ordering::Acquire)
            {
                index::verify_snapshot(db, &baseline, owner.options)?;
                owner.indexes_verified.store(true, Ordering::Release);
                if let Some(budget) = budget {
                    budget.check()?;
                }
            }
            let (txn, stats) = disk.stage(&baseline, &self.graph, self.lease.0.options)?;
            Arc::make_mut(&mut self.graph).forget_changes();
            self.publish(|| txn.commit().map_err(storage))?;
            Ok(stats)
        } else {
            Arc::make_mut(&mut self.graph).forget_changes();
            self.publish(|| Ok(()))?;
            Ok(CommitStats::default())
        }
    }

    fn publish(&self, persist: impl FnOnce() -> Result<()>) -> Result<()> {
        publish_after_commit(&self.lease.0.current, || {
            persist()?;
            Ok(self.graph.clone())
        })
    }
}

// Both owners exclude competing writers before staging. Readers keep pinning
// the previous snapshot throughout the flush and installation of the next one.
fn publish_after_commit<T>(
    current: &RwLock<Option<Arc<T>>>,
    persist: impl FnOnce() -> Result<Arc<T>>,
) -> Result<()> {
    let mut pending = PendingCommit {
        current,
        published: false,
    };
    let next = persist()
        .map_err(|err| storage(format!("commit outcome uncertain; reopen the store: {err}")))?;
    // Exchange only the pointer under the lock. Release the retired snapshot
    // after dropping the write guard.
    let _retired = current.write().map_err(storage)?.replace(next);
    pending.published = true;
    Ok(())
}

// Once the durable commit starts, an error or unwind leaves its outcome
// unknown. Seal the handle before the writer lease can be released.
struct PendingCommit<'a, T> {
    current: &'a RwLock<Option<Arc<T>>>,
    published: bool,
}

impl<T> Drop for PendingCommit<'_, T> {
    fn drop(&mut self) {
        if !self.published {
            let _retired = self
                .current
                .write()
                .unwrap_or_else(|err| err.into_inner())
                .take();
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn cancelled_import_releases_the_writer_before_publication() -> Result<()> {
    let fixture = tests::Fixture::new();
    let db = Store::create_new(&fixture.0)?;
    let mut tx = db.begin()?;
    tests::seed(tx.graph())?;
    let budget = Budget::default();
    budget.cancel();
    assert_eq!(
        tx.commit_with_budget(&budget).unwrap_err().stage,
        "cancelled"
    );
    assert!(db.snapshot()?.tables.is_empty());
    drop(db);
    let db = Store::open_existing(&fixture.0)?;
    assert!(db.snapshot()?.tables.is_empty());
    let mut retry = db.begin()?;
    tests::seed(retry.graph())?;
    retry.commit_with_budget(&Budget::default())?;
    assert_eq!(db.snapshot()?.edges.len(), 3);
    Ok(())
}
