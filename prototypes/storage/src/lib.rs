//! 单写者与不可变读快照。M1 使用整图写时复制，所有索引和目录共享一个提交点。
#![forbid(unsafe_code)]

mod disk;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use disk::Disk;
use pavodb_contracts::{Error, Graph, Result};

fn storage(err: impl std::fmt::Display) -> Error {
    Error::new("storage", err.to_string())
}

#[derive(Clone)]
pub struct Store(Arc<Inner>);

struct Inner {
    // None 表示持久化中断，必须关闭重开以确定最新提交。
    current: RwLock<Option<Arc<Graph>>>,
    writing: AtomicBool,
    disk: Option<Disk>,
}

impl Store {
    pub fn memory() -> Self {
        Self::new(Graph::default(), None)
    }

    /// 独占本地文件。只在路径不存在时初始化，已有文件必须匹配本版本。
    pub fn open(path: &Path) -> Result<Self> {
        let (disk, graph) = Disk::open(path)?;
        Ok(Self::new(graph, Some(disk)))
    }

    fn new(graph: Graph, disk: Option<Disk>) -> Self {
        Self(Arc::new(Inner {
            current: RwLock::new(Some(Arc::new(graph))),
            writing: AtomicBool::new(false),
            disk,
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

    /// 写者已存在时立即报错。写事务可独立于发起它的 Store 继续存活。
    pub fn begin(&self) -> Result<WriteTxn> {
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

impl WriteTxn {
    pub fn view(&self) -> &Graph {
        &self.graph
    }

    pub fn graph(&mut self) -> &mut Graph {
        Arc::make_mut(&mut self.graph)
    }

    /// 校验和序列化失败时直接回滚。同步写入阶段失败时封存句柄。
    pub fn commit(self) -> Result<()> {
        self.graph.validate()?;
        if let Some(disk) = &self.lease.0.disk {
            let payload = disk::encode(&self.graph)?;
            self.publish(|| disk.save(&payload))
        } else {
            self.publish(|| Ok(()))
        }
    }

    fn publish(&self, persist: impl FnOnce() -> Result<()>) -> Result<()> {
        // 只在同步提交与指针替换期间阻塞新读者。已发放的快照始终可访问。
        let mut current = self.lease.0.current.write().map_err(storage)?;
        if let Err(err) = persist() {
            *current = None;
            return Err(storage(format!(
                "commit outcome uncertain; reopen the store: {err}"
            )));
        }
        *current = Some(self.graph.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests;
