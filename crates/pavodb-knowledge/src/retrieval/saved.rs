use super::*;
use std::fs::File;
use std::io::{Read, Write};

fn io(e: std::io::Error) -> Error {
    Error::new("storage", e.to_string())
}

impl KnowledgeIndex {
    /// Owner-only directory. The last file is the completion marker.
    pub fn save_new(
        &self,
        owner: &Knowledge,
        view: &View,
        rules: &RuleSet,
        dir: impl AsRef<Path>,
        budget: &Budget,
    ) -> Result<()> {
        self.check(owner, view, rules)?;
        budget.check()?;
        let dir = dir.as_ref();
        let meta =
            serde_json::to_vec(&self.coverage).map_err(|_| invalid("cannot encode coverage"))?;
        if meta.len() > 65536 {
            return Err(invalid("coverage exceeds 64 KiB"));
        }
        budget.charge(meta.len())?;
        std::fs::create_dir(dir).map_err(io)?;
        self.search.save(dir.join("search.index"))?;
        budget.check()?;
        let mut marker = File::create_new(dir.join("coverage.json")).map_err(io)?;
        marker.write_all(&meta).map_err(io)?;
        marker.sync_all().map_err(io)
    }
}
pub(super) fn open(
    dir: &Path,
    s: &pavodb::Session,
    expected: &Coverage,
    b: &Budget,
) -> Result<SearchIndex> {
    let path = dir.join("coverage.json");
    if !dir.symlink_metadata().map_err(io)?.is_dir()
        || !path.symlink_metadata().map_err(io)?.is_file()
    {
        return Err(invalid("expected a private index directory"));
    }
    b.check()?;
    let mut data = vec![];
    File::open(path)
        .map_err(io)?
        .take(65537)
        .read_to_end(&mut data)
        .map_err(io)?;
    b.charge(3 * data.len())?;
    if data.len() > 65536 {
        return Err(stale());
    }
    let coverage: Coverage = serde_json::from_slice(&data).map_err(|_| stale())?;
    if expected != &coverage {
        return Err(stale());
    }
    s.open_search_index(dir.join("search.index"), b)
}
