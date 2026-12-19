//! 单独生成候选原生数据库。已有路径必须有正确标志及可读的引擎数据。
use super::{Failure, Result};
use relate::{Database, DurabilityMode, OpenOptions};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

const MARKER: &[u8] = b"PAVO-RELATE-1.2.0\n";

fn writable(path: &str) -> Result<Database> {
    Ok(Database::open_with(
        path,
        OpenOptions {
            durability_mode: Some(DurabilityMode::Full),
            logical_graph_size_limit: Some(128 * 1024 * 1024),
            ..Default::default()
        },
    )?)
}

pub fn open(path: &str) -> Result<Database> {
    if path == ":memory:" {
        return writable(path);
    }
    let root = Path::new(path);
    let format = root.join("FORMAT");
    let bundle = root.join("graph.rl");
    let refuse = || {
        Failure(
            "storage",
            "expected an intact PavoDB Relate prototype directory".into(),
        )
    };
    let uri = bundle.to_str().ok_or_else(refuse)?;
    if path.is_empty() || path.contains("://") {
        return Err(refuse());
    }
    match fs::create_dir(root) {
        Ok(()) => {
            let db = writable(uri)?;
            db.checkpoint()?;
            fs::write(format, MARKER).map_err(|e| Failure("storage", e.to_string()))?;
            Ok(db)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            if root.is_symlink()
                || !root.is_dir()
                || format.is_symlink()
                || bundle.is_symlink()
                || !bundle.is_file()
                || !format.is_file()
                || fs::metadata(&format).map_err(|_| refuse())?.len() != MARKER.len() as u64
                || fs::read(format).map_err(|_| refuse())? != MARKER
            {
                return Err(refuse());
            }
            drop(Database::open_read_only(uri)?);
            writable(uri)
        }
        Err(e) => Err(Failure("storage", e.to_string())),
    }
}
