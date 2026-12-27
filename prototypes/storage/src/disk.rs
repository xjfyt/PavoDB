//! The redb address space starts after the versioned PavoDB header.
use super::{CommitStats, StoreOptions, records, storage};
use pavodb_contracts::{Budget, Graph, Result};
use redb::{
    BackendError, Database, DatabaseError, ReadOnlyDatabase, ReadTransaction, ReadableDatabase,
    ReadableTable, StorageBackend, TableDefinition, WriteTransaction,
};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

const MAGIC: &[u8; 8] = b"PavoDB\r\n";
const VERSION: u64 = 2;
// Prevent a flipped version number on a v1 snapshot from reaching a writable redb handle.
const RECORDS: &[u8; 8] = b"RECORDS\0";
const TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("pavodb");

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    CreateNew,
    Existing,
    OpenOrCreate,
    ReadOnly,
}

pub(super) enum Disk {
    Writable(Box<Database>),
    ReadOnly {
        handle: ReadOnlyDatabase,
        legacy: bool,
    },
}

pub(super) fn open_reader(path: &Path) -> Result<ReadOnlyDatabase> {
    let (backend, _) = Payload::open(path, Mode::ReadOnly)?;
    if backend.header_size == 16 {
        return Err(storage("record access requires a v2 file"));
    }
    Database::builder()
        .set_cache_size(16 * 1024 * 1024)
        .set_check_integrity_on_open(true)
        .open_read_only_with_backend(backend)
        .map_err(storage)
}

fn maintenance_payload(path: &Path) -> Result<Payload> {
    let (backend, _) = Payload::open(path, Mode::Existing)?;
    if backend.header_size == 16 {
        return Err(storage("index maintenance requires a v2 file"));
    }
    Ok(backend)
}

/// Take one exclusive lock for the entire maintenance operation. Unlike a
/// normal writable open this does not materialize the graph or create a file.
pub(super) fn open_maintenance(path: &Path) -> Result<Database> {
    Database::builder()
        .set_cache_size(16 * 1024 * 1024)
        .set_check_integrity_on_open(true)
        .create_with_backend(maintenance_payload(path)?)
        .map_err(storage)
}

/// Reject an ineligible, cleanly closed snapshot before redb can perform a
/// repair or update its shutdown marker. Keep the *same* exclusive lock
/// across both opens, including the interval when no redb handle exists.
pub(super) fn open_point_writer(
    path: &Path,
    budget: &Budget,
    preflight: impl FnOnce(&ReadTransaction) -> Result<()>,
) -> Result<Database> {
    let payload = Arc::new(maintenance_payload(path)?);
    let mut builder = Database::builder();
    builder
        .set_cache_size(16 * 1024 * 1024)
        .set_check_integrity_on_open(true);
    match builder.open_read_only_with_backend(Probe(Arc::clone(&payload))) {
        Ok(reader) => {
            preflight(&reader.begin_read().map_err(storage)?)?;
            reader.close().map_err(storage)?;
            // The read-only open has already checked the committed trees.
            // No path lookup or lock handoff can change the verified file.
            builder.set_check_integrity_on_open(false);
        }
        // A read-only handle cannot recover an interrupted writer. Only this
        // case goes through the existing integrity-checked repair path.
        Err(DatabaseError::RepairAborted) => {}
        Err(err) => return Err(storage(err)),
    }
    let backend = Arc::try_unwrap(payload).map_err(|_| storage("point probe still active"))?;
    budget.check()?;
    builder.create_with_backend(backend).map_err(storage)
}

// Closing the probe does not drop the shared Payload, whose Unix destructor
// would explicitly unlock the file even if another descriptor still existed.
#[derive(Debug)]
struct Probe(Arc<Payload>);

impl StorageBackend for Probe {
    fn len(&self) -> redb::Result<u64, BackendError> {
        self.0.len()
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> redb::Result<(), BackendError> {
        self.0.read(offset, out)
    }

    fn set_len(&self, _: u64) -> redb::Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }

    fn write(&self, _: u64, _: &[u8]) -> redb::Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }

    fn sync_data(&self) -> redb::Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }
}

impl Disk {
    pub(super) fn open(path: &Path, mode: Mode, options: StoreOptions) -> Result<(Self, Graph)> {
        let (backend, fresh) = Payload::open(path, mode)?;
        let mut builder = Database::builder();
        builder
            .set_cache_size(16 * 1024 * 1024)
            .set_check_integrity_on_open(true);
        let legacy = backend.header_size == 16;
        if legacy && options.max_open_records().is_some() {
            return Err(storage("max_open_records requires v2 record counts"));
        }
        if mode == Mode::ReadOnly || legacy {
            let handle = builder
                .open_read_only_with_backend(backend)
                .map_err(storage)?;
            let txn = handle.begin_read().map_err(storage)?;
            let graph = if legacy {
                let table = txn.open_table(TABLE).map_err(storage)?;
                let payload = table
                    .get("graph")
                    .map_err(storage)?
                    .ok_or_else(|| storage("missing legacy graph"))?;
                if payload.value().len() > 64 * 1024 * 1024 {
                    return Err(storage("oversized legacy graph"));
                }
                let mut graph: Graph = serde_json::from_slice(payload.value()).map_err(storage)?;
                graph.rebuild().map_err(storage)?;
                graph
            } else {
                records::load(&txn, options)?
            };
            return Ok((Self::ReadOnly { handle, legacy }, graph));
        }
        let db = builder.create_with_backend(backend).map_err(storage)?;
        let graph = if fresh {
            let graph = Graph::default();
            let (txn, _) = records::stage(&db, None, &graph, options)?;
            txn.commit().map_err(storage)?;
            graph
        } else {
            records::load(&db.begin_read().map_err(storage)?, options)?
        };
        Ok((Self::Writable(Box::new(db)), graph))
    }

    pub(super) fn active_properties(
        &self,
        graph: &Graph,
        options: StoreOptions,
    ) -> Result<Vec<(String, String)>> {
        let txn = match self {
            Self::ReadOnly { legacy: true, .. } => return Ok(Vec::new()),
            Self::ReadOnly { handle, .. } => handle.begin_read(),
            Self::Writable(handle) => handle.begin_read(),
        }
        .map_err(storage)?;
        let stamp = records::read_stamp(&txn, options)?;
        let tables = super::index::open(&txn, stamp, graph)?;
        Ok(tables
            .and_then(|t| t.properties)
            .map(|index| {
                index
                    .statistics()
                    .map(|(label, field, _, _)| (label.to_owned(), field.to_owned()))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub(super) fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly { .. })
    }

    pub(super) fn stage(
        &self,
        before: &Graph,
        after: &Graph,
        options: StoreOptions,
    ) -> Result<(WriteTransaction, CommitStats)> {
        let Self::Writable(db) = self else {
            return Err(storage("read-only database"));
        };
        records::stage(db, Some(before), after, options)
    }
}

#[derive(Debug)]
struct Payload {
    file: Mutex<File>,
    header_size: u64,
}

impl Payload {
    fn open(path: &Path, mode: Mode) -> Result<(Self, bool)> {
        let read_only = mode == Mode::ReadOnly;
        let created = if matches!(mode, Mode::ReadOnly | Mode::Existing) {
            None
        } else {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(file) => Some(file),
                Err(e)
                    if mode == Mode::OpenOrCreate && e.kind() == io::ErrorKind::AlreadyExists =>
                {
                    None
                }
                Err(e) => return Err(storage(e)),
            }
        };
        let (file, fresh, header_size) = if let Some(mut file) = created {
            file.try_lock().map_err(storage)?;
            file.write_all(MAGIC).map_err(storage)?;
            file.write_all(&VERSION.to_le_bytes()).map_err(storage)?;
            file.write_all(RECORDS).map_err(storage)?;
            file.sync_all().map_err(storage)?;
            (file, true, 24)
        } else {
            // Inspect and lock the same descriptor used by redb. Never probe
            // existence or follow the final symlink before a second open.
            let mut options = OpenOptions::new();
            options.read(true).write(!read_only);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                // A named pipe must not block before the regular-file check.
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
                options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
            }
            let mut file = options.open(path).map_err(storage)?;
            let metadata = file.metadata().map_err(storage)?;
            if !metadata.is_file() {
                return Err(storage("expected a regular PavoDB file"));
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(storage("expected a regular PavoDB file"));
                }
            }
            if read_only {
                file.try_lock_shared().map_err(storage)?;
            } else {
                file.try_lock().map_err(storage)?;
            }
            let mut magic = [0; 8];
            let mut version = [0; 8];
            file.read_exact(&mut magic).map_err(storage)?;
            file.read_exact(&mut version).map_err(storage)?;
            if &magic != MAGIC {
                return Err(storage("not a PavoDB file"));
            }
            let size = match u64::from_le_bytes(version) {
                1 => 16,
                VERSION => {
                    let mut marker = [0; 8];
                    file.read_exact(&mut marker).map_err(storage)?;
                    if &marker != RECORDS {
                        return Err(storage("invalid v2 format marker"));
                    }
                    24
                }
                _ => return Err(storage("unsupported PavoDB format version")),
            };
            if file.metadata().map_err(storage)?.len() <= size {
                return Err(storage("missing redb payload"));
            }
            (file, false, size)
        };
        Ok((
            Self {
                file: Mutex::new(file),
                header_size,
            },
            fresh,
        ))
    }

    fn file(&self) -> io::Result<MutexGuard<'_, File>> {
        self.file
            .lock()
            .map_err(|_| io::Error::other("file lock poisoned"))
    }

    fn offset(&self, n: u64) -> io::Result<u64> {
        self.header_size
            .checked_add(n)
            .ok_or_else(|| io::Error::other("file offset overflow"))
    }
}

// Closing a descriptor alone can leave a Unix flock alive while a concurrently
// spawned child still has its duplicate. At this point redb has released its
// last backend reference. Unlock our own open file description explicitly.
#[cfg(unix)]
impl Drop for Payload {
    fn drop(&mut self) {
        let file = self.file.get_mut().unwrap_or_else(|err| err.into_inner());
        let _ = file.unlock();
    }
}

impl StorageBackend for Payload {
    fn len(&self) -> redb::Result<u64, BackendError> {
        self.file()?
            .metadata()?
            .len()
            .checked_sub(self.header_size)
            .ok_or_else(|| io::Error::other("truncated file header").into())
    }

    fn set_len(&self, len: u64) -> redb::Result<(), BackendError> {
        self.file()?.set_len(self.offset(len)?)?;
        Ok(())
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> redb::Result<(), BackendError> {
        let mut file = self.file()?;
        file.seek(SeekFrom::Start(self.offset(offset)?))?;
        file.read_exact(out)?;
        Ok(())
    }

    fn write(&self, offset: u64, data: &[u8]) -> redb::Result<(), BackendError> {
        let mut file = self.file()?;
        file.seek(SeekFrom::Start(self.offset(offset)?))?;
        file.write_all(data)?;
        Ok(())
    }

    fn sync_data(&self) -> redb::Result<(), BackendError> {
        self.file()?.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn test_payload(path: &Path) -> Result<impl StorageBackend> {
    maintenance_payload(path)
}

#[cfg(test)]
pub(super) fn make_legacy(path: &Path, graph: &Graph) -> Result<()> {
    let mut file = File::create_new(path).map_err(storage)?;
    file.write_all(MAGIC).map_err(storage)?;
    file.write_all(&1u64.to_le_bytes()).map_err(storage)?;
    let db = Database::builder()
        .create_with_backend(Payload {
            file: Mutex::new(file),
            header_size: 16,
        })
        .map_err(storage)?;
    let txn = db.begin_write().map_err(storage)?;
    let bytes = serde_json::to_vec(graph).map_err(storage)?;
    txn.open_table(TABLE)
        .map_err(storage)?
        .insert("graph", bytes.as_slice())
        .map_err(storage)?;
    txn.commit().map_err(storage)
}

#[cfg(all(test, unix))]
#[test]
fn closing_the_backend_releases_its_lock_even_with_a_duplicate_descriptor() -> Result<()> {
    use super::tests::Fixture;
    let fixture = Fixture::new();
    drop(super::Store::create_new(&fixture.0)?);
    let (first, _) = Payload::open(&fixture.0, Mode::ReadOnly)?;
    let (second, _) = Payload::open(&fixture.0, Mode::ReadOnly)?;
    drop(first);
    assert!(Payload::open(&fixture.0, Mode::Existing).is_err());
    drop(second);
    for mode in [Mode::ReadOnly, Mode::Existing] {
        let (backend, _) = Payload::open(&fixture.0, mode)?;
        // Emulate the descriptor held between fork and exec by a different
        // thread's child, without forking the test harness.
        let inherited = backend
            .file()
            .map_err(storage)?
            .try_clone()
            .map_err(storage)?;
        assert!(Payload::open(&fixture.0, Mode::Existing).is_err());
        drop(backend);
        let (writer, _) = Payload::open(&fixture.0, Mode::Existing)?;
        drop(inherited);
        assert!(Payload::open(&fixture.0, Mode::ReadOnly).is_err());
        drop(writer);
    }
    Ok(())
}
