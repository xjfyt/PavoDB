//! Index repair requires an explicit subcommand and an existing offline file.
use super::{Budget, Result, StoreOptions, once};
use pavodb::{IndexAudit, RecordReader, Value, json};
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

pub(super) fn audit_summary(a: &IndexAudit, open: Duration) -> Value {
    let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
    json!({
        "nodes":a.nodes, "edges":a.edges, "primaryKeys":a.nodes,
        "propertyKeys":a.property_keys, "outgoingKeys":a.edges, "incomingKeys":a.edges,
        "endpointChecks":a.endpoint_checks, "endpointHits":a.endpoint_hits,
        "denseEdges":a.dense_edges, "packedEdges":a.packed_edges,
        "wideEdges":a.wide_edges, "directEdges":a.direct_edges,
        "nodePassNs":ns(a.node_pass), "edgePassNs":ns(a.edge_pass),
        "finishNs":ns(a.finish), "auditNs":ns(a.elapsed), "openNs":ns(open),
    })
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let [mode, path, rest @ ..] = args else {
        return Err("--indexes requires verify or rebuild and an existing file".into());
    };
    if path == ":memory:" || path.is_empty() || path.starts_with("--") {
        return Err("expected a file path after index operation".into());
    }
    let (mut options, mut bytes) = (None, None);
    let mut profile = false;
    let (mut fields, mut clear) = (Vec::new(), false);
    let mut args = rest.iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .map(String::as_str)
                .filter(|s| !s.starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag.as_str() {
            "--profile" if mode == "verify" && !profile => profile = true,
            "--property" if mode == "rebuild" && !clear => fields.push((value()?, value()?)),
            "--clear-properties" if mode == "rebuild" && fields.is_empty() && !clear => {
                clear = true
            }
            "--max-graph-bytes" => once(
                &mut options,
                StoreOptions::new(value()?.parse()?)?,
                "duplicate --max-graph-bytes",
            )?,
            "--query-bytes" => once(
                &mut bytes,
                value()?.parse::<NonZeroUsize>()?.get(),
                "duplicate --query-bytes",
            )?,
            _ => return Err(format!("invalid index option: {flag}").into()),
        }
    }
    let options = options.unwrap_or_default();
    let budget = Budget::new(usize::MAX, bytes.unwrap_or(usize::MAX));
    let mut reply = json!({"operation":mode,"ok":true});
    match mode.as_str() {
        "verify" if profile => {
            let start = Instant::now();
            let reader = RecordReader::open_with_options(path, options)?;
            let audit = reader.verify_indexes_profiled(&budget)?;
            reply["openAudit"] = audit_summary(&audit, start.elapsed());
        }
        "verify" => RecordReader::open_with_options(path, options)?.verify_indexes(&budget)?,
        "rebuild" if clear || !fields.is_empty() => {
            RecordReader::replace_property_indexes(path, options, &fields, &budget)?
        }
        "rebuild" => RecordReader::rebuild_indexes(path, options, &budget)?,
        _ => return Err("expected verify or rebuild".into()),
    }
    println!("{reply}");
    Ok(())
}
