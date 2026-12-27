//! Deterministic in-process procedures over one transaction snapshot.
#![forbid(unsafe_code)]
use pavodb_contracts::*;
pub mod index;
mod projection;
pub use projection::{ArcEdge, Projection};

pub mod communities;
pub mod ontology;
pub mod paths;
pub mod rag;
pub mod rank;

type Handler = fn(&str, &Projection<'_>, &Props, &Budget) -> Result<Output>;
const FAMILIES: &[(&[&str], Handler)] = &[
    (paths::NAMES, paths::run),
    (rank::NAMES, rank::run),
    (communities::NAMES, communities::run),
    (rag::NAMES, rag::run),
    (ontology::NAMES, ontology::run),
];

/// List only compiled procedures.
pub fn names() -> impl Iterator<Item = &'static str> {
    FAMILIES.iter().flat_map(|(names, _)| names.iter().copied())
}

pub fn call(name: &str, graph: &Graph, opts: &Props, budget: &Budget) -> Result<Output> {
    budget.check()?;
    let name = name.to_ascii_lowercase();
    let (_, run) = FAMILIES
        .iter()
        .find(|(names, _)| names.contains(&name.as_str()))
        .ok_or_else(|| invalid(format!("unknown procedure {name}")))?;
    // Only the flat search consumes neither outgoing nor incoming arcs.
    let projection = Projection::build(graph, opts, budget, name != "rag.search")?;
    let output = run(&name, &projection, opts, budget)?;
    budget.check()?;
    Ok(output)
}
fn output(cols: &[&str], rows: Vec<Vec<Value>>) -> Output {
    Output {
        columns: cols.iter().map(|s| (*s).to_owned()).collect(),
        rows,
    }
}
fn invalid(message: impl Into<String>) -> Error {
    Error::new("bind", message)
}
fn check_keys(opts: &Props, allowed: &[&str]) -> Result<()> {
    for key in opts.keys() {
        if !matches!(
            key.as_str(),
            "nodeLabels" | "edgeLabels" | "directed" | "weight" | "asOf"
        ) && !allowed.contains(&key.as_str())
        {
            return Err(invalid(format!("unknown option {key}")));
        }
    }
    Ok(())
}
fn number(opts: &Props, key: &str, default: f64) -> Result<f64> {
    opts.get(key).map_or(Ok(default), |v| {
        v.as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| invalid(format!("{key} requires a finite number")))
    })
}
fn limit(opts: &Props, key: &str, default: usize, max: usize) -> Result<usize> {
    opts.get(key).map_or(Ok(default), |v| {
        v.as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| invalid(format!("{key} must be an integer between 1 and {max}")))
    })
}
fn flag(opts: &Props, key: &str, default: bool) -> Result<bool> {
    opts.get(key).map_or(Ok(default), |v| {
        v.as_bool()
            .ok_or_else(|| invalid(format!("{key} requires a boolean")))
    })
}
fn text<'a>(opts: &'a Props, key: &str, default: &'a str) -> Result<&'a str> {
    opts.get(key).map_or(Ok(default), |v| {
        v.as_str()
            .ok_or_else(|| invalid(format!("{key} requires a string")))
    })
}
fn vertex(g: &Projection<'_>, opts: &Props, key: &str) -> Result<usize> {
    let value = opts
        .get(key)
        .ok_or_else(|| invalid(format!("missing {key}")))?;
    if let Some(id) = value.as_u64() {
        return g.index(id);
    }
    if let Some(obj) = value.as_object()
        && obj.len() == 2
        && let (Some(label), Some(pk)) = (value["label"].as_str(), obj.get("key"))
    {
        let n = g
            .graph
            .lookup(label, pk)
            .ok_or_else(|| invalid(format!("unknown {key} business key")))?;
        return g.index(
            n["_id"]
                .as_u64()
                .ok_or_else(|| invalid("invalid entity id"))?,
        );
    }
    Err(invalid(format!(
        "{key} requires a node id or label/key pair"
    )))
}
