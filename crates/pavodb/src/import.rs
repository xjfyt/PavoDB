//! Bounded business-key upserts with a transactional, source-scoped receipt.
//! The receipt table is deliberately visible in unfiltered graph queries.
use super::*;
use pavodb_contracts::{Field, Schema};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const TABLE: &str = "PavoImportV1";
const MAGIC: &str = "pavodb/import/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportMode {
    Preview,
    Commit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportStatus {
    Ready,
    Committed,
    Duplicate,
    Rejected,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRejection {
    pub group: &'static str,
    /// One-based within the group. None means the whole batch.
    pub row: Option<usize>,
    pub error: Error,
}
#[must_use = "check status, including rejected data and replay"]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportReport {
    pub status: ImportStatus,
    /// Last committed sequence for this source, including any later batches.
    pub position: u64,
    /// Provisional counts in Preview. Rejected and replayed batches count zero.
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub rejections: Vec<ImportRejection>,
}
impl ImportReport {
    pub fn new(position: u64) -> Self {
        Self {
            position,
            status: ImportStatus::Ready,
            inserted: 0,
            updated: 0,
            unchanged: 0,
            rejections: vec![],
        }
    }
    pub fn reject(&mut self, group: &'static str, row: Option<usize>, error: Error) {
        self.status = ImportStatus::Rejected;
        self.inserted = 0;
        self.updated = 0;
        self.unchanged = 0;
        self.rejections.push(ImportRejection { group, row, error });
    }
    fn batch_error(mut self, error: Error) -> Self {
        self.reject("batch", None, error);
        self
    }
}

fn invalid(message: &str) -> Error {
    Error::new("import", message)
}

fn schema() -> Schema {
    Schema {
        name: TABLE.into(),
        primary_key: Some("ticket".into()),
        endpoints: vec![],
        fields: ["ticket", "digest"]
            .map(|name| Field {
                name: name.into(),
                ty: "STRING".into(),
            })
            .into(),
        constraints: Default::default(),
    }
}
fn owned(g: &Graph) -> bool {
    g.lookup(TABLE, &json!("format"))
        .is_some_and(|v| v["digest"] == MAGIC)
        && g.tables.get(TABLE) == Some(&schema())
}

// Normal Session writes (including untyped MATCH, bulk and explicit transactions)
// must not modify receipts. Check only affected rows when a delta is available.
pub(super) fn protect(before: &Graph, after: &Graph) -> Result<()> {
    if !before.tables.contains_key(TABLE) && !after.tables.contains_key(TABLE) {
        return Ok(());
    }
    let protected = owned(before);
    if !protected && !owned(after) {
        return Ok(());
    }
    let changed =
        |(id, row): (&u64, &Value)| row["_label"] == TABLE && after.nodes.get(id) != Some(row);
    if !protected
        || !owned(after)
        || before.node_count(Some(TABLE)) != after.node_count(Some(TABLE))
        || after
            .tables
            .values()
            .any(|s| s.endpoints.iter().any(|(a, b)| a == TABLE || b == TABLE))
        || match after.nodes.touched_since(&before.nodes) {
            Some(ids) => ids
                .iter()
                .filter_map(|id| before.nodes.get(id).map(|v| (id, v)))
                .any(changed),
            None => before.nodes.unshared_pages(&after.nodes).any(changed),
        }
    {
        return Err(invalid("import receipts are reserved"));
    }
    Ok(())
}
pub(super) fn user_commit(store: &Store, tx: WriteTxn) -> Result<()> {
    if tx.view().tables.contains_key(TABLE) {
        protect(store.snapshot()?.as_ref(), tx.view())?;
    }
    tx.commit()
}

fn ticket(source: &str, seq: u64) -> Value {
    Value::String(format!("{seq}:{source}"))
}

fn position(g: &Graph, source: &str) -> Result<u64> {
    if source.trim().is_empty() || source.len() > 1024 || source.chars().any(char::is_control) {
        return Err(invalid(
            "source must be a nonblank identifier of 1..1024 bytes",
        ));
    }
    if g.tables.contains_key("PavoKnowledgeMeta") && g.tables.contains_key("PavoKnowledgeCommit") {
        return Err(invalid(
            "use the knowledge importer for a knowledge journal",
        ));
    }
    if !g.tables.contains_key(TABLE) {
        return Ok(0);
    }
    if !owned(g) {
        return Err(invalid("existing PavoImportV1 is not an import journal"));
    }
    // All sequences form a dense prefix. Never scan the user's graph to resume.
    let mut lo = 0;
    let mut hi = g.node_count(Some(TABLE)) as u64;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if g.lookup(TABLE, &ticket(source, mid)).is_some() {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Ok(lo)
}
fn record(g: &mut Graph, key: Value, digest: &str) -> Result<()> {
    g.insert_node_id(
        TABLE,
        Params::from_iter([("ticket".into(), key), ("digest".into(), json!(digest))]),
    )?;
    Ok(())
}

// Length framing prevents ambiguity between UTF-8 strings and scalar values.
// Sort names explicitly even if the consumer enables serde_json/preserve_order.
fn fingerprint(
    source: &str,
    seq: u64,
    nodes: &[BulkNode],
    edges: &[BulkEdge],
    b: &Budget,
) -> Result<String> {
    let mut hash = Sha256::new();
    let mut part = |s: &str| {
        hash.update((s.len() as u64).to_be_bytes());
        hash.update(s.as_bytes());
    };
    part(MAGIC);
    part(source);
    part(&seq.to_string());
    part(&nodes.len().to_string());
    part(&edges.len().to_string());
    let mut row = |label: &str, props: &Params, ends: &[&(&str, Value)]| -> Result<()> {
        b.tick(1 + props.len())?;
        b.charge(256 + label.len() + props.len().saturating_mul(32))?;
        part(label);
        part(&props.len().to_string());
        let mut fields: Vec<_> = props.iter().map(|(k, v)| (k.as_str(), v)).collect();
        fields.sort_unstable_by_key(|p| p.0);
        for (k, v) in fields.into_iter().chain(ends.iter().map(|(k, v)| (*k, v))) {
            if v.is_object() || v.is_array() {
                return Err(invalid("expected a scalar property or endpoint key"));
            }
            b.charge(k.len() + 64 + v.as_str().map_or(0, |s| s.len().saturating_mul(6)))?;
            part(k);
            part(&v.to_string());
        }
        Ok(())
    };
    for n in nodes {
        row(n.label, &n.properties, &[])?;
    }
    for e in edges {
        row(e.label, &e.properties, &[&e.source, &e.target])?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn upsert(
    g: &mut Graph,
    label: &str,
    props: &Params,
    edge: Option<&BulkEdge>,
    seen: &mut BTreeSet<u64>,
    b: &Budget,
) -> Result<(bool, bool)> {
    if label == TABLE {
        return Err(invalid("reserved import table"));
    }
    bulk::charge(g, label, props, edge.is_none(), b)?;
    let pk = g.tables[label].primary_key.clone();
    let id = if let Some(e) = edge {
        let endpoint = |(name, key): &(&str, Value)| {
            if *name == TABLE {
                return Err(invalid("reserved endpoint"));
            }
            g.lookup_id(name, key)
                .ok_or_else(|| invalid("missing endpoint"))
        };
        let src = endpoint(&e.source)?;
        let dst = endpoint(&e.target)?;
        let mut id = None;
        for (rel, _) in g.neighbors(src, Direction::Out) {
            b.tick(1)?;
            if rel["_label"] == label && rel["_dst"] == dst {
                if id.is_some() {
                    return Err(invalid("ambiguous parallel edges"));
                }
                id = rel["_id"].as_u64();
            }
        }
        match id {
            Some(id) => id,
            None => {
                seen.insert(g.insert_edge_id(label, src, dst, props.clone())?);
                return Ok((true, false));
            }
        }
    } else {
        let key = pk
            .as_ref()
            .and_then(|p| props.get(p))
            .ok_or_else(|| invalid("missing primary key"))?;
        match g.lookup_id(label, key) {
            Some(id) => id,
            None => {
                seen.insert(g.insert_node_id(label, props.clone())?);
                return Ok((true, false));
            }
        }
    };
    if !seen.insert(id) {
        return Err(invalid("duplicate business key in batch"));
    }
    let old = if edge.is_some() {
        &g.edges[&id]
    } else {
        &g.nodes[&id]
    };
    for (_, v) in old
        .as_object()
        .ok_or_else(|| invalid("malformed existing record"))?
    {
        b.charge(v.as_str().map_or(0, str::len))?;
    }
    let old = old.clone();
    for (key, value) in props {
        if Some(key) != pk.as_ref() {
            g.update(id, key, value.clone())?;
        }
    }
    let new = if edge.is_some() {
        &g.edges[&id]
    } else {
        &g.nodes[&id]
    };
    Ok((false, !Graph::same_entity(&old, new)))
}

impl Database {
    /// Highest committed batch number, zero before the first import.
    pub fn import_position(&self, source: &str) -> Result<u64> {
        position(self.0.snapshot()?.as_ref(), source)
    }

    /// Upsert at most 4096 nodes and directed edges (combined). Sequence numbers
    /// start at 1. Replaying identical rows is safe, including after a lost ACK.
    /// Preview uses a pinned snapshot and performs no disk writes.
    pub fn import_batch(
        &self,
        source: &str,
        sequence: u64,
        nodes: &[BulkNode],
        edges: &[BulkEdge],
        mode: ImportMode,
        budget: &Budget,
    ) -> Result<ImportReport> {
        budget.check()?;
        let mut writer = (mode == ImportMode::Commit)
            .then(|| self.0.begin())
            .transpose()?;
        let before = self.0.snapshot()?;
        let mut report = ImportReport::new(position(&before, source)?);
        if !(1..=4096).contains(&nodes.len().saturating_add(edges.len()))
            || sequence == 0
            || sequence > report.position.saturating_add(1)
        {
            return Ok(report.batch_error(invalid(
                "expected 1..4096 rows and a contiguous sequence starting at 1",
            )));
        }
        let digest = match fingerprint(source, sequence, nodes, edges, budget) {
            Ok(d) => d,
            Err(e) if e.stage == "import" => return Ok(report.batch_error(e)),
            Err(e) => return Err(e),
        };
        let key = ticket(source, sequence);
        if let Some(row) = before.lookup(TABLE, &key) {
            if row["digest"] != digest {
                return Ok(report.batch_error(invalid("sequence reused with different rows")));
            }
            report.status = ImportStatus::Duplicate;
            return Ok(report);
        }
        if sequence <= report.position {
            return Err(invalid("missing committed receipt"));
        }
        let mut preview;
        let g = match writer.as_mut() {
            Some(tx) => tx.graph(),
            None => {
                preview = before.fork_for_write();
                &mut preview
            }
        };
        let mut seen = BTreeSet::new();
        for (group, index, label, props, edge) in nodes
            .iter()
            .enumerate()
            .map(|(i, n)| ("node", i, n.label, &n.properties, None))
            .chain(
                edges
                    .iter()
                    .enumerate()
                    .map(|(i, e)| ("edge", i, e.label, &e.properties, Some(e))),
            )
        {
            match upsert(g, label, props, edge, &mut seen, budget) {
                Ok(_) if report.status == ImportStatus::Rejected => (),
                Ok((true, _)) => report.inserted += 1,
                Ok((false, true)) => report.updated += 1,
                Ok((false, false)) => report.unchanged += 1,
                Err(e) if matches!(e.stage.as_str(), "import" | "constraint" | "bind") => {
                    report.reject(group, Some(index + 1), e)
                }
                Err(e) => return Err(e),
            }
        }
        budget.check()?;
        if report.status == ImportStatus::Rejected {
            return Ok(report);
        }
        if !g.tables.contains_key(TABLE) {
            g.create_table(schema(), false)?;
            record(g, json!("format"), MAGIC)?;
        }
        record(g, key, &digest)?;
        if let Err(e) = g.validate_for_commit(&before) {
            if e.stage == "constraint" {
                return Ok(report.batch_error(e));
            }
            return Err(e);
        }
        budget.check()?;
        if let Some(tx) = writer {
            tx.commit()?;
            report.position = sequence;
            report.status = ImportStatus::Committed;
        }
        Ok(report)
    }
}
