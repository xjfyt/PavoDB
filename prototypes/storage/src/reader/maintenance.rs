//! Offline maintenance. Never trust the accelerator to enumerate the records
//! that should appear in it. Each walk pins a single committed snapshot.
use super::*;
use redb::Durability;

impl RecordReader {
    fn walk(
        &self,
        budget: &Budget,
        mut visit: impl FnMut(RecordKind, u64, &Value) -> Result<()>,
    ) -> Result<()> {
        budget.check()?;
        let mut bytes = 0;
        for kind in [RecordKind::Node, RecordKind::Edge] {
            for pair in self.tables(kind).0.iter().map_err(storage)? {
                budget.tick(1)?;
                let (key, raw) = pair.map_err(storage)?;
                let id = key.value();
                records::account(&mut bytes, raw.value().len(), self.entity_bytes)?;
                let (row, _) = self.decode(kind, id, raw.value(), budget, None)?;
                visit(kind, id, &row)?;
            }
        }
        if bytes != self.entity_bytes {
            return Err(inconsistent());
        }
        budget.check()
    }

    /// Validate every entity, endpoint, primary key and both adjacency indexes.
    /// Unindexed v2 files require an explicit rebuild first. Never repairs data.
    pub fn verify_indexes(&self, budget: &Budget) -> Result<()> {
        budget.check()?;
        let tables = self
            .indexes
            .as_ref()
            .ok_or_else(|| storage("v2 indexes unavailable"))?;
        // Counts were verified on open. One distinct key per authoritative
        // record, mapping to the exact ID, also excludes extra entries.
        let mut counts = tables
            .properties
            .as_ref()
            .map(|p| p.counters())
            .unwrap_or_default();
        self.walk(budget, |kind, id, row| {
            match kind {
                RecordKind::Node => {
                    let label = row["_label"].as_str().ok_or_else(inconsistent)?;
                    let pk = self.catalogue.tables[label]
                        .primary_key
                        .as_ref()
                        .ok_or_else(inconsistent)?;
                    let key = index::primary_key(label, &row[pk], budget)?;
                    if tables
                        .primary
                        .get(key.as_slice())
                        .map_err(storage)?
                        .map(|v| v.value())
                        != Some(id)
                    {
                        return Err(storage(format!("primary index disagrees with node {id}")));
                    }
                    if let Some(properties) = &tables.properties {
                        properties.check(&mut counts, row, id, budget)?;
                    }
                }
                RecordKind::Edge => {
                    for (name, table) in [("_src", &tables.outgoing), ("_dst", &tables.incoming)] {
                        let endpoint = row[name].as_u64().ok_or_else(inconsistent)?;
                        if table.get((endpoint, id)).map_err(storage)?.is_none() {
                            return Err(storage(format!(
                                "adjacency index {name} disagrees with edge {id}"
                            )));
                        }
                    }
                }
            }
            Ok(())
        })?;
        if let Some(properties) = &tables.properties {
            properties.check_counts(&counts)?;
        }
        Ok(())
    }

    /// Exclusively rebuild derived tables on a closed v2 file. Entity records
    /// are validated as they stream through a single synchronous transaction.
    /// A final commit error requires reopening and checking the result.
    pub fn rebuild_indexes(
        path: impl AsRef<Path>,
        options: StoreOptions,
        budget: &Budget,
    ) -> Result<()> {
        Self::rebuild(path.as_ref(), options, None, budget)
    }

    /// Atomically replace the complete set of optional property indexes.
    /// Supply an empty slice to remove them. The primary and both adjacency
    /// indexes are always rebuilt and validated in the same transaction.
    pub fn replace_property_indexes(
        path: impl AsRef<Path>,
        options: StoreOptions,
        fields: &[(&str, &str)],
        budget: &Budget,
    ) -> Result<()> {
        Self::rebuild(path.as_ref(), options, Some(fields), budget)
    }

    fn rebuild(
        path: &Path,
        options: StoreOptions,
        fields: Option<&[(&str, &str)]>,
        budget: &Budget,
    ) -> Result<()> {
        budget.check()?;
        let db = disk::open_maintenance(path)?;
        let read = db.begin_read().map_err(storage)?;
        let reader = Self::from_records(&read, options)?;
        let mut tx = db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        reader.stage_rebuild(&tx, fields, budget)?;
        drop(reader);
        drop(read);
        budget.check()?;
        tx.commit().map_err(|e| {
            storage(format!(
                "index commit outcome uncertain; reopen and verify: {e}"
            ))
        })
    }

    fn stage_rebuild(
        &self,
        tx: &redb::WriteTransaction,
        fields: Option<&[(&str, &str)]>,
        budget: &Budget,
    ) -> Result<()> {
        let mut meta = tx.open_table(records::META).map_err(storage)?;
        let raw = meta
            .get(records::KEY)
            .map_err(storage)?
            .ok_or_else(inconsistent)?;
        let mut writer = index::Writer::replacement(tx, &self.catalogue, raw.value(), fields)?;
        drop(raw);
        self.walk(budget, |kind, _, row| {
            writer.change(&self.catalogue, kind == RecordKind::Node, row, true)
        })?;
        let stamp = writer.seal(self.stamp())?;
        meta.insert(records::KEY, stamp.as_slice())
            .map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn index_rebuild_process_exit_before_commit_recovers_previous_tables() -> Result<()> {
    use crate::{
        Store,
        tests::{Fixture, seed},
    };
    use std::process::{self, Command};
    const CHILD: &str = "PAVODB_TEST_EXIT_BEFORE_INDEX_COMMIT";
    let options = StoreOptions::default();
    let budget = Budget::default();
    if std::env::var_os(CHILD).is_some() {
        // Child exclusively creates its own file in the parent's temporary directory.
        let path = Path::new("db.pavo");
        let mut writer = Store::create_new(path)?.begin()?;
        seed(writer.graph())?;
        writer.commit()?;
        let db = disk::open_maintenance(path)?;
        let tx = db.begin_write().map_err(storage)?;
        {
            let mut meta = tx.open_table(records::META).map_err(storage)?;
            let mut bytes = meta
                .get(records::KEY)
                .map_err(storage)?
                .unwrap()
                .value()
                .to_vec();
            assert_eq!(bytes.pop(), Some(b'\n'));
            meta.insert(records::KEY, bytes.as_slice())
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        let reader = RecordReader::from_records(&db.begin_read().map_err(storage)?, options)?;
        let mut tx = db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        reader.stage_rebuild(&tx, None, &budget)?;
        // Do not run transaction rollback or database destructors.
        process::exit(73);
    }
    let f = Fixture::new();
    let status = Command::new(std::env::current_exe().unwrap())
        .arg("index_rebuild_process_exit_before_commit_recovers_previous_tables")
        .env(CHILD, "1")
        .current_dir(f.0.parent().unwrap())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let snapshot = Store::open_existing(&f.0)?.snapshot()?;
    assert_eq!((snapshot.nodes.len(), snapshot.edges.len()), (2, 3));
    assert!(!RecordReader::open(&f.0)?.has_indexes());
    RecordReader::rebuild_indexes(&f.0, options, &budget)?;
    RecordReader::open(&f.0)?.verify_indexes(&budget)
}
