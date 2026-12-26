//! Insert-only projection of one batch on a pinned, audited v2 snapshot.
//! Absent primary/adjacency hits are evidence only after the full audit.
use super::*;
use std::collections::BTreeMap;

/// Read-only import preview over an indexed [RecordReader]. Never takes a
/// writer lease, persists receipts, or falls back to a full open.
/// Each preview starts from the same audited snapshot, including receipts.
pub struct DiskImport<'a>(&'a RecordReader);

impl<'a> DiskImport<'a> {
    /// Verify all records, endpoints and indexes once. The budget for this
    /// streaming pass is independent of the one passed to each batch.
    pub fn new(reader: &'a RecordReader, audit_budget: &Budget) -> Result<Self> {
        reader.verify_indexes(audit_budget)?;
        audit_budget.check()?;
        Ok(Self(reader))
    }

    /// Read the committed position without materializing the receipt table.
    pub fn import_position(&self, source: &str, budget: &Budget) -> Result<u64> {
        budget.check()?;
        let reader = self.0;
        let catalogue = reader.catalogue();
        check_source(catalogue, source)?;
        let Some(table) = catalogue.tables.get(TABLE) else {
            return Ok(0);
        };
        if table != &schema()
            || reader
                .get_by_primary_key(TABLE, &json!("format"), budget)?
                .is_none_or(|r| r["digest"] != MAGIC)
        {
            return Err(invalid("existing PavoImportV1 is not an import journal"));
        }
        // The snapshot's total node count is a safe upper bound even when
        // this file contains receipts for many independent sources.
        last_receipt(reader.info().nodes, |mid| {
            Ok(reader
                .get_by_primary_key(TABLE, &ticket(source, mid), budget)?
                .is_some())
        })
    }

    /// Preview one batch (1..=4096 nodes and edges combined). Same-sequence
    /// replay uses the original digest. New batches accept inserts and
    /// unchanged matches only. Corrections and tables with additional UNIQUE
    /// keys are rejected. This does not reserve space or advance the source.
    pub fn preview_batch(
        &self,
        source: &str,
        sequence: u64,
        nodes: &[BulkNode],
        edges: &[BulkEdge],
        budget: &Budget,
    ) -> Result<ImportReport> {
        let mut report = ImportReport::new(self.import_position(source, budget)?);
        let batch = Batch {
            source,
            sequence,
            nodes,
            edges,
            budget,
        };
        let Some(receipt) = batch.prepare(&mut report, |r| {
            Ok(self
                .0
                .get_by_primary_key(TABLE, &r.key, budget)?
                .map(|row| row["digest"] == r.digest))
        })?
        else {
            return Ok(report);
        };
        // The projection does not include unrelated rows. It cannot prove
        // uniqueness of extra keys, even if some properties happen to match.
        let tables = &self.0.catalogue().tables;
        let labels = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| ("node", i, n.label))
            .chain(edges.iter().enumerate().map(|(i, e)| ("edge", i, e.label)));
        for (group, i, name) in labels {
            budget.check()?;
            if tables
                .get(name)
                .is_some_and(|s| !s.constraints.unique.is_empty())
            {
                report.reject(
                    group,
                    Some(i + 1),
                    invalid("disk preview does not support additional UNIQUE keys"),
                );
            }
        }
        if report.status == ImportStatus::Rejected {
            return Ok(report);
        }
        let mut projection = batch.project(self.0)?;
        batch.stage(
            &mut projection,
            &mut report,
            receipt,
            |change| match change {
                RowChange::Updated => Err(invalid("disk preview does not support corrections")),
                other => Ok(other),
            },
        )?;
        if report.status == ImportStatus::Ready {
            projection.validate()?;
        }
        budget.check()?;
        Ok(report)
    }
}

#[derive(Clone, Copy, PartialOrd, Ord, PartialEq, Eq)]
enum Key<'a> {
    Integer(i64),
    Text(&'a str),
}

fn key(value: &Value) -> Option<Key<'_>> {
    match value {
        Value::String(text) => Some(Key::Text(text)),
        _ => value.as_i64().map(Key::Integer),
    }
}

fn id(row: &Value, field: &str) -> Result<u64> {
    row[field]
        .as_u64()
        .ok_or_else(|| Error::new("storage", "missing record identity"))
}

// The reader charges serialized bytes, including nonmatching rows. For each
// retained row also account for decoded slots, sparse pages and index keys.
fn retain(row: &Value, budget: &Budget) -> Result<()> {
    let fields = row
        .as_object()
        .ok_or_else(|| Error::new("storage", "invalid record"))?;
    budget.tick(1 + fields.len())?;
    budget.charge(512 + fields.len() * (64 + size_of::<Value>()))?;
    for value in fields.values() {
        if let Some(text) = value.as_str() {
            budget.charge(text.len())?;
        }
    }
    Ok(())
}

impl<'a> Batch<'a> {
    // Keep the declared endpoint pairs even when the batch uses only one
    // pair. Never clone unrelated catalogue entries into the working graph.
    fn schemas(&self, catalogue: &Graph) -> Result<BTreeMap<String, Schema>> {
        let mut names = BTreeSet::from([TABLE]);
        names.extend(self.nodes.iter().map(|n| n.label));
        for e in self.edges {
            names.extend([e.label, e.source.0, e.target.0]);
        }
        let mut tables = BTreeMap::new();
        let b = self.budget;
        while let Some(name) = names.pop_first() {
            let Some(s) = catalogue.tables.get(name) else {
                continue;
            };
            if tables.contains_key(name) {
                continue;
            }
            b.tick(1 + s.fields.len() + s.endpoints.len())?;
            b.charge(256 + name.len() * 2 + s.primary_key.as_ref().map_or(0, String::len))?;
            for f in &s.fields {
                b.charge(96 + f.name.len() + f.ty.len())?;
            }
            for (a, z) in &s.endpoints {
                b.charge(128 + a.len() + z.len())?;
                names.extend([a.as_str(), z.as_str()]);
            }
            for key in s
                .constraints
                .required
                .iter()
                .chain(s.constraints.unique.iter().flatten())
            {
                b.charge(96 + key.len())?;
            }
            tables.insert(name.to_owned(), s.clone());
        }
        Ok(tables)
    }

    fn project(&self, reader: &RecordReader) -> Result<Graph> {
        let budget = self.budget;
        let catalogue = reader.catalogue();
        let count = self.nodes.len() + 2 * self.edges.len();
        // Batch length was checked before any input-sized scratch allocation.
        budget.tick(count)?;
        budget.charge(count * 384)?;
        let tables = self.schemas(catalogue)?;
        let mut keys = BTreeMap::new();
        let mut want = |name: &'a str, value: &'a Value| {
            if name != TABLE
                && let Some(k) = key(value)
            {
                keys.insert((name, k), (value, None));
            }
        };
        for node in self.nodes {
            if let Some(schema) = catalogue.tables.get(node.label)
                && let Some(pk) = schema.primary_key.as_deref()
                && let Some(value) = node.properties.get(pk)
            {
                want(node.label, value);
            }
        }
        for edge in self.edges {
            if edge.label != TABLE && tables.get(edge.label).is_some_and(|s| !s.is_node()) {
                // Keep both endpoints even for a wrong label pair so the
                // shared validator still distinguishes missing from invalid.
                want(edge.source.0, &edge.source.1);
                want(edge.target.0, &edge.target.1);
            }
        }
        let mut nodes = BTreeMap::new();
        for (&(label, _), (value, slot)) in &mut keys {
            if let Some(row) = reader.get_by_primary_key(label, value, budget)? {
                retain(&row, budget)?;
                let identity = id(&row, "_id")?;
                *slot = Some(identity);
                nodes.insert(identity, row);
            }
        }
        // New or missing endpoints cannot be part of any pre-existing edge.
        // The shared row logic resolves these after staging the new nodes.
        let resolve = |(label, v): &(&str, Value)| keys.get(&(*label, key(v)?))?.1;
        let mut targets = Vec::with_capacity(self.edges.len());
        for edge in self.edges {
            let Some(schema) = tables.get(edge.label) else {
                continue;
            };
            let (Some(src), Some(dst)) = (resolve(&edge.source), resolve(&edge.target)) else {
                continue;
            };
            // No existing record in the audited graph can have a forbidden
            // endpoint pair. Defer the row diagnostic to the ordered stage.
            budget.tick(schema.endpoints.len())?;
            if schema
                .endpoints
                .iter()
                .any(|(a, z)| a == edge.source.0 && z == edge.target.0)
            {
                targets.push(EdgeKey {
                    src,
                    dst,
                    label: edge.label,
                });
            }
        }
        targets.sort_unstable();
        targets.dedup();
        let edges = project_edges(reader, &targets, budget)?;
        budget.check()?;
        // Epoch counts the schemas in this private graph. Keep the actual
        // watermark so new IDs cannot alias an old or deleted identity.
        Graph::from_records(
            tables.len() as u64,
            reader.info().high_water_mark,
            tables,
            nodes,
            edges,
        )
    }
}

// Choose the direction with fewer distinct anchors. Unlike a degree estimate,
// this needs no extra graph scan. A miss or a single match requires walking
// the entire bucket. Two matches are sufficient to prove ambiguity.
fn project_edges(
    reader: &RecordReader,
    targets: &[EdgeKey<'_>],
    budget: &Budget,
) -> Result<BTreeMap<u64, Value>> {
    let mut sources = BTreeMap::<u64, usize>::new();
    let mut destinations = BTreeMap::<u64, usize>::new();
    for key in targets {
        *sources.entry(key.src).or_default() += 1;
        *destinations.entry(key.dst).or_default() += 1;
    }
    // A pair can have several requested labels. If neither endpoint is
    // shared with another pair, one intersection covers all those labels.
    let mut edges = BTreeMap::new();
    let mut counts = vec![0u8; targets.len()];
    for pair in targets.chunk_by(|a, b| a.src == b.src && a.dst == b.dst) {
        let EdgeKey { src, dst, .. } = pair[0];
        if sources.get(&src) == Some(&pair.len()) && destinations.get(&dst) == Some(&pair.len()) {
            sources.remove(&src);
            destinations.remove(&dst);
            collect_matches(
                reader.edges_between(src, dst, 0, budget)?,
                pair.len(),
                targets,
                &mut counts,
                &mut edges,
                budget,
            )?;
        }
    }
    let (anchors, direction) = if sources.len() < destinations.len() {
        (sources, Direction::Out)
    } else {
        (destinations, Direction::In)
    };
    for (anchor, unresolved) in anchors {
        collect_matches(
            reader.adjacent_edges(anchor, direction, 0, budget)?,
            unresolved,
            targets,
            &mut counts,
            &mut edges,
            budget,
        )?;
    }
    Ok(edges)
}

// Only stop early once every requested key in this cursor is ambiguous.
fn collect_matches(
    rows: impl Iterator<Item = Result<Value>>,
    mut unresolved: usize,
    targets: &[EdgeKey<'_>],
    counts: &mut [u8],
    edges: &mut BTreeMap<u64, Value>,
    budget: &Budget,
) -> Result<()> {
    for row in rows {
        let row = row?;
        let key = EdgeKey {
            src: id(&row, "_src")?,
            dst: id(&row, "_dst")?,
            label: row["_label"]
                .as_str()
                .ok_or_else(|| Error::new("storage", "missing relationship label"))?,
        };
        if let Ok(slot) = targets.binary_search_by(|k| k.cmp(&key))
            && counts[slot] < 2
        {
            retain(&row, budget)?;
            edges.insert(id(&row, "_id")?, row);
            counts[slot] += 1;
            if counts[slot] == 2 {
                unresolved -= 1;
                if unresolved == 0 {
                    break;
                }
            }
        }
    }
    Ok(())
}
