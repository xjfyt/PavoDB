//! PavoDB 专属文件头位于 redb 地址空间之前。所有磁盘偏移均相对有效载荷。
use super::storage;
use pavodb_contracts::{Graph, Result};
use redb::{
    BackendError, Database, Durability, ReadableDatabase, ReadableTable, StorageBackend,
    TableDefinition,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

const MAGIC: &[u8; 8] = b"PavoDB\r\n";
const VERSION: u64 = 1;
const HEADER_SIZE: u64 = 16;
const TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("pavodb");
const ROOT: &str = "graph";
const MAX_GRAPH: usize = 64 * 1024 * 1024;

pub(super) struct Disk(Database);

pub(super) fn encode(graph: &Graph) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(graph).map_err(storage)?;
    if bytes.len() > MAX_GRAPH {
        return Err(storage("M1 graph exceeds 64 MiB serialized size"));
    }
    Ok(bytes)
}

impl Disk {
    pub(super) fn open(path: &Path) -> Result<(Self, Graph)> {
        let (backend, fresh) = Payload::open(path)?;
        let db = Database::builder()
            .set_cache_size(16 * 1024 * 1024)
            .set_check_integrity_on_open(true)
            .create_with_backend(backend)
            .map_err(storage)?;
        let disk = Self(db);
        let graph = if fresh {
            let graph = Graph::default();
            disk.save(&encode(&graph)?)?;
            graph
        } else {
            disk.load()?
        };
        Ok((disk, graph))
    }

    fn load(&self) -> Result<Graph> {
        let tx = self.0.begin_read().map_err(storage)?;
        let table = tx.open_table(TABLE).map_err(storage)?;
        let payload = table
            .get(ROOT)
            .map_err(storage)?
            .ok_or_else(|| storage("missing graph snapshot"))?;
        let bytes = payload.value();
        if bytes.len() > MAX_GRAPH {
            return Err(storage("oversized graph snapshot"));
        }
        let mut graph: Graph = serde_json::from_slice(bytes).map_err(storage)?;
        graph.rebuild().map_err(storage)?;
        graph.validate().map_err(storage)?;
        Ok(graph)
    }

    pub(super) fn save(&self, bytes: &[u8]) -> Result<()> {
        let mut tx = self.0.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        {
            let mut table = tx.open_table(TABLE).map_err(storage)?;
            table.insert(ROOT, bytes).map_err(storage)?;
        }
        tx.commit().map_err(storage)
    }
}

#[derive(Debug)]
struct Payload(Mutex<File>);

impl Payload {
    fn open(path: &Path) -> Result<(Self, bool)> {
        let (mut file, fresh) = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(file) => (file, true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(path).map_err(storage)?.is_file() {
                    return Err(storage("expected a regular PavoDB file"));
                }
                (
                    OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(path)
                        .map_err(storage)?,
                    false,
                )
            }
            Err(e) => return Err(storage(e)),
        };
        // 先获得整文件独占锁，再验证同一描述符。redb 只获知去掉 16 字节前缀的视图。
        file.try_lock().map_err(storage)?;
        if fresh {
            file.write_all(MAGIC).map_err(storage)?;
            file.write_all(&VERSION.to_le_bytes()).map_err(storage)?;
            file.sync_all().map_err(storage)?;
        } else {
            let mut magic = [0; 8];
            let mut version = [0; 8];
            file.read_exact(&mut magic).map_err(storage)?;
            file.read_exact(&mut version).map_err(storage)?;
            if &magic != MAGIC {
                return Err(storage("not a PavoDB file"));
            }
            if u64::from_le_bytes(version) != VERSION {
                return Err(storage("unsupported PavoDB format version"));
            }
            if file.metadata().map_err(storage)?.len() <= HEADER_SIZE {
                return Err(storage("missing redb payload"));
            }
        }
        Ok((Self(Mutex::new(file)), fresh))
    }

    fn file(&self) -> io::Result<MutexGuard<'_, File>> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("file lock poisoned"))
    }

    fn offset(n: u64) -> io::Result<u64> {
        HEADER_SIZE
            .checked_add(n)
            .ok_or_else(|| io::Error::other("file offset overflow"))
    }
}

// redb 默认 ExclusiveWriter 模式允许后端自行保证单进程独占。
// 同一个 File 持有 OS 锁直至析构，互斥锁保护跨平台 seek + I/O。
impl StorageBackend for Payload {
    fn len(&self) -> redb::Result<u64, BackendError> {
        self.file()?
            .metadata()?
            .len()
            .checked_sub(HEADER_SIZE)
            .ok_or_else(|| io::Error::other("truncated file header").into())
    }

    fn set_len(&self, len: u64) -> redb::Result<(), BackendError> {
        self.file()?.set_len(Self::offset(len)?)?;
        Ok(())
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> redb::Result<(), BackendError> {
        let mut file = self.file()?;
        file.seek(SeekFrom::Start(Self::offset(offset)?))?;
        file.read_exact(out)?;
        Ok(())
    }

    fn write(&self, offset: u64, data: &[u8]) -> redb::Result<(), BackendError> {
        let mut file = self.file()?;
        file.seek(SeekFrom::Start(Self::offset(offset)?))?;
        file.write_all(data)?;
        Ok(())
    }

    fn sync_data(&self) -> redb::Result<(), BackendError> {
        self.file()?.sync_all()?;
        Ok(())
    }
}
