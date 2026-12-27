//! Physical ids remain stable across projections. Algorithms use dense local offsets.
use super::*;
use std::collections::BTreeSet;
#[derive(Debug, Clone, Copy)]
pub struct ArcEdge {
    pub to: usize,
    pub id: u64,
    pub weight: f64,
}

// Shared with algorithms that accept already numbered, unfiltered inputs.
pub(super) const NODE_BYTES: usize =
    2 * size_of::<Vec<ArcEdge>>() + size_of::<u64>() + size_of::<&Value>();
pub(super) const ARC_BYTES: usize = 2 * size_of::<ArcEdge>();

#[derive(Debug)]
pub struct Projection<'a> {
    pub graph: &'a Graph,
    pub ids: Vec<u64>,
    pub nodes: Vec<&'a Value>,
    pub adj: Vec<Vec<ArcEdge>>,
    pub rev: Vec<Vec<ArcEdge>>,
    pub directed: bool,
}

fn labels<'a>(
    graph: &Graph,
    opts: &'a Props,
    key: &str,
    node: bool,
) -> Result<Option<BTreeSet<&'a str>>> {
    let Some(raw) = opts.get(key) else {
        return Ok(None);
    };
    let arr = raw
        .as_array()
        .ok_or_else(|| invalid(format!("{key} must be an array")))?;
    let mut set = BTreeSet::new();
    for item in arr {
        let label = item
            .as_str()
            .ok_or_else(|| invalid("expected a table name"))?;
        if graph.tables.get(label).is_none_or(|t| t.is_node() != node) {
            return Err(invalid(format!(
                "unknown or incompatible table {label} in {key}"
            )));
        }
        set.insert(label);
    }
    Ok(Some(set))
}

fn include(v: &Value, labels: &Option<BTreeSet<&str>>, instant: Option<i64>) -> Result<bool> {
    if let Some(set) = labels
        && !set.contains(
            v["_label"]
                .as_str()
                .ok_or_else(|| invalid("entity label missing"))?,
        )
    {
        return Ok(false);
    }
    let Some(t) = instant else { return Ok(true) };
    let bound = |key: &str| -> Result<Option<i64>> {
        match v.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_i64()
                .map(Some)
                .ok_or_else(|| invalid(format!("{key} must be INT64 when asOf is supplied"))),
        }
    };
    let start = bound("validFrom")?;
    let end = bound("validTo")?;
    if matches!((start,end),(Some(a),Some(b)) if a>=b) {
        return Err(invalid("invalid validity interval"));
    }
    Ok(start.is_none_or(|s| s <= t) && end.is_none_or(|e| t < e))
}

impl<'a> Projection<'a> {
    pub fn index(&self, id: u64) -> Result<usize> {
        self.ids
            .binary_search(&id)
            .map_err(|_| invalid(format!("node {id} outside projection")))
    }
    pub fn new(graph: &'a Graph, opts: &Props, budget: &Budget) -> Result<Self> {
        Self::build(graph, opts, budget, true)
    }
    pub(super) fn build(
        graph: &'a Graph,
        opts: &Props,
        budget: &Budget,
        adjacency: bool,
    ) -> Result<Self> {
        let directed = flag(opts, "directed", true)?;
        let node_labels = labels(graph, opts, "nodeLabels", true)?;
        let edge_labels = labels(graph, opts, "edgeLabels", false)?;
        let instant = opts
            .get("asOf")
            .map(|t| t.as_i64().ok_or_else(|| invalid("asOf must be INT64")))
            .transpose()?;
        let weight = text(opts, "weight", "")?;
        if opts.contains_key("weight") && (weight.is_empty() || weight.starts_with('_')) {
            return Err(invalid("weight must name an edge property"));
        }
        let mut ids = Vec::new();
        let mut nodes = Vec::new();
        for (&id, v) in &graph.nodes {
            budget.tick(1)?;
            if include(v, &node_labels, instant)? {
                budget.charge(NODE_BYTES)?;
                ids.push(id);
                nodes.push(v);
            }
        }
        // Keep public projections complete. For rag.search, validate and bill
        // every edge exactly as before, without materializing unused neighbors.
        let slots = if adjacency { ids.len() } else { 0 };
        let mut adj = vec![Vec::new(); slots];
        let mut rev = vec![Vec::new(); slots];
        for (&id, edge) in &graph.edges {
            budget.tick(1)?;
            if !include(edge, &edge_labels, instant)? {
                continue;
            }
            let endpoint = |k: &str| edge[k].as_u64().ok_or_else(|| invalid("invalid endpoint"));
            let (Ok(a), Ok(b)) = (
                ids.binary_search(&endpoint("_src")?),
                ids.binary_search(&endpoint("_dst")?),
            ) else {
                continue;
            };
            let cost = if weight.is_empty() {
                1.
            } else {
                edge[weight]
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.)
                    .ok_or_else(|| {
                        invalid(format!("edge {id} needs finite nonnegative {weight}"))
                    })?
            };
            let mut pair = |from: usize, to: usize| -> Result<()> {
                budget.charge(ARC_BYTES)?;
                if !adjacency {
                    return Ok(());
                }
                adj[from].push(ArcEdge {
                    to,
                    id,
                    weight: cost,
                });
                rev[to].push(ArcEdge {
                    to: from,
                    id,
                    weight: cost,
                });
                Ok(())
            };
            pair(a, b)?;
            if !directed && a != b {
                pair(b, a)?;
            }
        }
        Ok(Self {
            graph,
            ids,
            nodes,
            adj,
            rev,
            directed,
        })
    }
}
