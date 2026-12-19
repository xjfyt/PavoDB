//! Streaming inspection of a closed v2 database. Never create or repair files.
use super::{BufWriter, Result, StoreOptions, Write, io};
use pavodb::{Budget, RecordKind, RecordReader, json};

pub(super) fn run(args: &[String]) -> Result<()> {
    let [mode, path, rest @ ..] = args else {
        return Err("--records requires info, nodes or edges and an existing file".into());
    };
    let kind = match mode.as_str() {
        "info" => None,
        "nodes" => Some(RecordKind::Node),
        "edges" => Some(RecordKind::Edge),
        _ => return Err("expected info, nodes or edges".into()),
    };
    if path == ":memory:" || path.is_empty() || path.starts_with("--") {
        return Err("expected a file path after record type".into());
    }
    let (mut after, mut limit, mut options) = (None, None, None);
    let mut args = rest.iter();
    while let Some(flag) = args.next() {
        let n = args.next().ok_or("missing numeric value")?;
        match flag.as_str() {
            "--max-graph-bytes" if options.is_none() => {
                options = Some(StoreOptions::new(n.parse()?)?)
            }
            "--after" if kind.is_some() && after.is_none() => after = Some(n.parse::<u64>()?),
            "--limit" if kind.is_some() && limit.is_none() => limit = Some(n.parse::<usize>()?),
            _ => return Err(format!("invalid or duplicate option: {flag}").into()),
        }
    }
    let db = RecordReader::open_with_options(path, options.unwrap_or_default())?;
    let mut out = BufWriter::new(io::stdout().lock());
    if let Some(kind) = kind {
        // One row at a time. The per-open limit bounds file contents, while
        // endpoint checks may read the same node many times during a full dump.
        let budget = Budget::new(usize::MAX, usize::MAX);
        let rows = db.scan(kind, after.unwrap_or(0), &budget)?;
        for row in rows.take(limit.unwrap_or(usize::MAX)) {
            writeln!(out, "{}", row?)?;
        }
    } else {
        let i = db.info();
        let fields = db.property_indexes().map(|(table,field,non_null,distinct)| {
            json!({"table":table,"field":field,"nonNull":non_null,"distinct":distinct})
        }).collect::<Vec<_>>();
        writeln!(
            out,
            "{}",
            json!({"format":2, "epoch":i.epoch,
            "highWaterMark":i.high_water_mark, "nodes":i.nodes, "edges":i.edges,
            "hasIndexes":db.has_indexes(), "propertyIndexes":fields,
            "logicalBytes":i.logical_bytes, "tables":db.schemas().collect::<Vec<_>>() })
        )?;
    }
    out.flush()?;
    Ok(())
}
