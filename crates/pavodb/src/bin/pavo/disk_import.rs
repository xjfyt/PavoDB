//! One UTF-8 batch against an existing, closed v2 file. This command has no
//! write mode and never calls a Database constructor.
use super::{Budget, File, Params, Read, Result, StoreOptions, Value, Write, io, once};
use pavodb::{BulkEdge, BulkNode, DiskImport, ImportStatus, RecordReader, json};
use std::num::NonZeroUsize;

const MAX_BYTES: u64 = 4 * 1024 * 1024;

// The parsed JSON tree can have fewer members than the original only if
// a repeated name was overwritten. Count separators outside strings after
// the JSON parser has already accepted the syntax, including escaped names.
fn members(value: &Value) -> usize {
    match value {
        Value::Object(map) => map.len() + map.values().map(members).sum::<usize>(),
        Value::Array(rows) => rows.iter().map(members).sum(),
        _ => 0,
    }
}

fn read(path: &str) -> Result<Value> {
    let mut raw = Vec::new();
    File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_BYTES {
        return Err("batch exceeds 4 MiB".into());
    }
    pavodb::check_json_integers(&raw)?;
    let tree = std::str::from_utf8(&raw)?.parse::<Value>()?;
    let mut bytes = raw.into_iter();
    let mut quoted = false;
    let mut fields = 0;
    while let Some(b) = bytes.next() {
        match b {
            b'"' => quoted = !quoted,
            b'\\' if quoted => {
                bytes.next();
            }
            b':' if !quoted => fields += 1,
            _ => {}
        }
    }
    if fields != members(&tree) {
        return Err("duplicate JSON field in batch".into());
    }
    Ok(tree)
}

fn label(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "expected a nonempty table label".into())
}

fn endpoint(v: &Value) -> Result<(&str, Value)> {
    match v.as_array().map(Vec::as_slice) {
        Some([table, key]) if key.is_i64() || key.is_string() => Ok((label(table)?, key.clone())),
        _ => Err("expected [label, INT64 or STRING primary key]".into()),
    }
}

fn properties(v: &Value) -> Result<Params> {
    v.as_object()
        .cloned()
        .ok_or_else(|| "expected properties object".into())
}

fn node(row: &Value) -> Result<BulkNode<'_>> {
    if row.as_object().is_none_or(|m| m.len() != 2) {
        return Err("expected only label and properties".into());
    }
    Ok(BulkNode {
        label: label(&row["label"])?,
        properties: properties(&row["properties"])?,
    })
}

fn edge(row: &Value) -> Result<BulkEdge<'_>> {
    if row.as_object().is_none_or(|m| m.len() != 4) {
        return Err("expected only label, source, target and properties".into());
    }
    Ok(BulkEdge {
        label: label(&row["label"])?,
        source: endpoint(&row["source"])?,
        target: endpoint(&row["target"])?,
        properties: properties(&row["properties"])?,
    })
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let [path, rest @ ..] = args else {
        return Err("--disk-import-preview requires an existing v2 file".into());
    };
    if path == ":memory:" || path.is_empty() || path.starts_with("--") {
        return Err("expected an existing v2 file".into());
    }
    let (mut source, mut sequence, mut input) = (None, None, None);
    let (mut options, mut steps, mut bytes) = (None, None, None);
    let mut args = rest.iter();
    while let Some(flag) = args.next() {
        let v = args
            .next()
            .filter(|s| !s.starts_with("--"))
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--source" => once(&mut source, v, "duplicate --source")?,
            "--sequence" => once(&mut sequence, v.parse::<u64>()?, "duplicate --sequence")?,
            "--input" => once(&mut input, v, "duplicate --input")?,
            "--max-graph-bytes" => once(
                &mut options,
                StoreOptions::new(v.parse()?)?,
                "duplicate --max-graph-bytes",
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
    let sequence = sequence.ok_or("missing --sequence")?;
    let doc = read(input.ok_or("missing --input")?)?;
    if doc.as_object().is_none_or(|m| m.len() != 2) {
        return Err("expected only nodes and edges arrays".into());
    }
    let ns = doc["nodes"].as_array().ok_or("expected nodes array")?;
    let es = doc["edges"].as_array().ok_or("expected edges array")?;
    if ns.len() + es.len() > 4096 {
        return Err("preview input exceeds 4096 rows".into());
    }
    let mut nodes = Vec::with_capacity(ns.len());
    for (i, row) in ns.iter().enumerate() {
        nodes.push(node(row).map_err(|e| format!("node row {}: {e}", i + 1))?);
    }
    let mut edges = Vec::with_capacity(es.len());
    for (i, row) in es.iter().enumerate() {
        edges.push(edge(row).map_err(|e| format!("edge row {}: {e}", i + 1))?);
    }
    let policy = options.unwrap_or_default().with_max_open_records(0);
    let reader = RecordReader::open_with_options(path, policy)?;
    let preview = DiskImport::new(&reader, &Budget::new(usize::MAX, usize::MAX))?;
    let budget = Budget::new(
        steps.unwrap_or(2_000_000),
        bytes.unwrap_or(128 * 1024 * 1024),
    );
    let r = preview.preview_batch(source, sequence, &nodes, &edges, &budget)?;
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
    let report = json!({
        "status":status, "position":r.position, "inserted":r.inserted,
        "updated":r.updated, "unchanged":r.unchanged, "rejections":errors
    });
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{report}")?;
    stdout.flush()?;
    if r.status == ImportStatus::Rejected {
        return Err("batch rejected".into());
    }
    Ok(())
}
