//! Two explicit read-only paths. Disk mode audits one indexed batch without
//! materializing the graph. Series mode opens one full read-only snapshot.
use super::{Budget, File, Params, Read, Result, StoreOptions, Value, Write, io, once};
use pavodb::{
    BulkEdge, BulkNode, Database, DiskImport, ImportBatch, ImportBatchPreview, ImportReport,
    ImportStatus, RecordReader, json,
};
use std::num::NonZeroUsize;

const MAX_BYTES: u64 = 4 * 1024 * 1024;

fn read(path: &str) -> Result<Value> {
    let mut raw = Vec::new();
    File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_BYTES {
        return Err("batch exceeds 4 MiB".into());
    }
    pavodb::check_json_integers(&raw)?;
    Ok(pavodb::unique_json(&raw)?)
}

fn label(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "expected a nonempty table label".into())
}

fn take_endpoint(v: &mut Value) -> Result<(Value, Value)> {
    match v.as_array_mut().map(Vec::as_mut_slice) {
        Some([table, key]) if key.is_i64() || key.is_string() => {
            label(table)?;
            Ok((table.take(), key.take()))
        }
        _ => Err("expected [label, INT64 or STRING primary key]".into()),
    }
}

// The CLI owns its parsed JSON. Move each map once instead of holding a
// second copy of every property until all batches have been checked.
fn take_properties(row: &mut Value) -> Result<Params> {
    match row.get_mut("properties").map(Value::take) {
        Some(Value::Object(properties)) => Ok(properties),
        _ => Err("expected properties object".into()),
    }
}

fn node(row: &mut Value) -> Result<BulkNode<'_>> {
    if row.as_object().is_none_or(|m| m.len() != 2) {
        return Err("expected only label and properties".into());
    }
    label(&row["label"])?;
    let properties = take_properties(row)?;
    // Only the label is borrowed. Keep its string in the input slot and
    // release the row's object and field names before opening the graph.
    *row = row["label"].take();
    Ok(BulkNode {
        properties,
        label: label(row)?,
    })
}

fn edge(row: &mut Value) -> Result<BulkEdge<'_>> {
    if row.as_object().is_none_or(|m| m.len() != 4) {
        return Err("expected only label, source, target and properties".into());
    }
    let name = row["label"].take();
    label(&name)?;
    let (source, from) = take_endpoint(&mut row["source"])?;
    let (target, to) = take_endpoint(&mut row["target"])?;
    let properties = take_properties(row)?;
    // Keep the three borrowed strings together. The keys move into the
    // edge, even when they are long strings.
    *row = Value::Array(vec![name, source, target]);
    Ok(BulkEdge {
        properties,
        label: label(&row[0])?,
        source: (label(&row[1])?, from),
        target: (label(&row[2])?, to),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Disk,
    Series,
}

struct Rows<'a> {
    nodes: Vec<BulkNode<'a>>,
    edges: Vec<BulkEdge<'a>>,
}

fn rows(doc: &mut Value) -> Result<Rows<'_>> {
    let (mut nodes, mut edges) = (None, None);
    for (field, value) in doc.as_object_mut().ok_or("expected batch object")? {
        match field.as_str() {
            "nodes" => nodes = value.as_array_mut(),
            "edges" => edges = value.as_array_mut(),
            _ => {}
        }
    }
    let ns = nodes.ok_or("expected nodes array")?;
    let es = edges.ok_or("expected edges array")?;
    if ns.len() + es.len() > 4096 {
        return Err("preview input exceeds 4096 rows".into());
    }
    let mut nodes = Vec::with_capacity(ns.len());
    for (i, row) in ns.iter_mut().enumerate() {
        nodes.push(node(row).map_err(|e| format!("node row {}: {e}", i + 1))?);
    }
    let mut edges = Vec::with_capacity(es.len());
    for (i, row) in es.iter_mut().enumerate() {
        edges.push(edge(row).map_err(|e| format!("edge row {}: {e}", i + 1))?);
    }
    Ok(Rows { nodes, edges })
}

fn report(r: ImportReport) -> Result<Value> {
    let status = match r.status {
        ImportStatus::Ready => "ready",
        ImportStatus::Duplicate => "duplicate",
        ImportStatus::Rejected => "rejected",
        ImportStatus::Committed => return Err("unexpected commit status during preview".into()),
    };
    let errors = r
        .rejections
        .into_iter()
        .map(|e| {
            json!({
                "group": e.group, "row": e.row, "stage": e.error.stage, "message": e.error.message
            })
        })
        .collect::<Vec<_>>();
    let mut output = json!({
        "status":status, "position":r.position, "inserted":r.inserted,
        "updated":r.updated, "unchanged":r.unchanged
    });
    output["rejections"] = Value::Array(errors);
    Ok(output)
}

fn series(
    path: &str,
    source: &str,
    mut doc: Value,
    policy: StoreOptions,
    budget: &Budget,
) -> Result<Vec<ImportBatchPreview>> {
    let entries = doc
        .as_object_mut()
        .filter(|m| m.len() == 1)
        .and_then(|m| m.get_mut("batches"))
        .and_then(Value::as_array_mut)
        .ok_or("expected only a batches array")?;
    if !(1..=ImportBatch::MAX_SERIES_BATCHES).contains(&entries.len()) {
        return Err(format!("expected 1 to {} batches", ImportBatch::MAX_SERIES_BATCHES).into());
    }
    // Reject malformed later batches before a full open or any output.
    let mut parsed = Vec::with_capacity(entries.len());
    let mut total = 0;
    for (i, doc) in entries.iter_mut().enumerate() {
        let sequence = doc
            .as_object()
            .filter(|m| m.len() == 3)
            .and_then(|m| m.get("sequence"))
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("batch {}: expected sequence, nodes and edges", i + 1))?;
        let part = rows(doc).map_err(|e| format!("batch {}: {e}", i + 1))?;
        total += part.nodes.len() + part.edges.len();
        if total > ImportBatch::MAX_SERIES_ROWS {
            return Err(format!("series exceeds {} rows", ImportBatch::MAX_SERIES_ROWS).into());
        }
        parsed.push((sequence, part));
    }
    let batches = parsed
        .iter()
        .map(|(seq, part)| ImportBatch {
            sequence: *seq,
            nodes: &part.nodes,
            edges: &part.edges,
        })
        .collect::<Vec<_>>();
    let db = Database::open_read_only_with_options(path, policy)?;
    Ok(db.preview_import_batches(source, &batches, budget)?)
}

// Release the input and read snapshot before constructing potentially large
// rejection lists. Move the arrays into the output without reserializing them.
fn series_report(previews: Vec<ImportBatchPreview>) -> Result<(Value, bool)> {
    let last = previews.last().ok_or("missing series preview")?;
    let position = last.report.position;
    let projected = last.projected_position;
    let mut rejected = false;
    let mut results = Vec::with_capacity(previews.len());
    for item in previews {
        rejected |= item.report.status == ImportStatus::Rejected;
        let mut out = report(item.report)?;
        out["sequence"] = json!(item.sequence);
        out["projectedPosition"] = json!(item.projected_position);
        results.push(out);
    }
    let mut output = json!({"position": position, "projectedPosition": projected});
    output["batches"] = Value::Array(results);
    Ok((output, rejected))
}

pub(super) fn run(mode: Mode, args: &[String]) -> Result<()> {
    let [path, rest @ ..] = args else {
        return Err("preview requires an existing database".into());
    };
    if path == ":memory:" || path.is_empty() || path.starts_with("--") {
        return Err("expected an existing database file".into());
    }
    let (mut source, mut sequence, mut input) = (None, None, None);
    let (mut options, mut steps, mut bytes, mut records) = (None, None, None, None);
    let mut args = rest.iter();
    while let Some(flag) = args.next() {
        let v = args
            .next()
            .filter(|s| !s.starts_with("--"))
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--source" => once(&mut source, v, "duplicate --source")?,
            "--sequence" if mode == Mode::Disk => {
                once(&mut sequence, v.parse::<u64>()?, "duplicate --sequence")?
            }
            "--input" => once(&mut input, v, "duplicate --input")?,
            "--max-graph-bytes" => once(
                &mut options,
                StoreOptions::new(v.parse()?)?,
                "duplicate --max-graph-bytes",
            )?,
            "--max-open-records" if mode == Mode::Series => once(
                &mut records,
                v.parse::<u64>()?,
                "duplicate --max-open-records",
            )?,
            "--query-steps" => once(
                &mut steps,
                v.parse::<NonZeroUsize>()?.get(),
                "duplicate --query-steps",
            )?,
            "--query-bytes" => once(
                &mut bytes,
                v.parse::<NonZeroUsize>()?.get(),
                "duplicate --query-bytes",
            )?,
            _ => return Err(format!("invalid preview option: {flag}").into()),
        }
    }
    let source = source.ok_or("missing --source")?;
    let input = input.ok_or("missing --input")?;
    let budget = Budget::new(
        steps.unwrap_or(2_000_000),
        bytes.unwrap_or(128 * 1024 * 1024),
    );
    let policy = options.unwrap_or_default();
    let (output, rejected) = match mode {
        Mode::Disk => {
            let sequence = sequence.ok_or("missing --sequence")?;
            let mut doc = read(input)?;
            if doc.as_object().is_none_or(|m| m.len() != 2) {
                return Err("expected only nodes and edges arrays".into());
            }
            let part = rows(&mut doc)?;
            let reader = RecordReader::open_with_options(path, policy.with_max_open_records(0))?;
            let preview = DiskImport::new(&reader, &Budget::new(usize::MAX, usize::MAX))?;
            let r = preview.preview_batch(source, sequence, &part.nodes, &part.edges, &budget)?;
            let rejected = r.status == ImportStatus::Rejected;
            (report(r)?, rejected)
        }
        Mode::Series => {
            let policy = records.map_or(policy, |cap| policy.with_max_open_records(cap));
            series_report(series(path, source, read(input)?, policy, &budget)?)?
        }
    };
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{output}")?;
    stdout.flush()?;
    if rejected {
        return Err("batch rejected".into());
    }
    Ok(())
}
