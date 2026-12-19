//! Directed, read-only rule evaluation over the caller's projected snapshot.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

mod infer;
#[cfg(test)]
mod tests;
mod validate;

pub const NAMES: &[&str] = &[
    "ontology.hierarchy",
    "ontology.types",
    "ontology.infer",
    "ontology.validate",
];

pub fn run(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    budget.check()?;
    if !g.directed || opts.contains_key("weight") {
        return Err(invalid("ontology requires directed, unweighted projection"));
    }
    let mut keys = vec!["subClassOf", "className"];
    match name {
        "ontology.hierarchy" => keys.push("source"),
        "ontology.types" => keys.extend(["instanceOf", "source"]),
        "ontology.validate" => {
            keys.extend(["instanceOf", "shapes", "disjoint", "required", "properties"])
        }
        "ontology.infer" => return infer::closure(g, opts, budget),
        _ => return Err(invalid("unknown ontology procedure")),
    }
    check_keys(opts, &keys)?;
    let labels = Labels {
        parent: identifier(text(opts, "subClassOf", "SUBCLASS_OF")?)?,
        instance: identifier(text(opts, "instanceOf", "INSTANCE_OF")?)?,
        field: identifier(text(opts, "className", "name")?)?,
    };
    if name != "ontology.hierarchy" && labels.parent == labels.instance {
        return Err(invalid("subClassOf and instanceOf must differ"));
    }
    if name == "ontology.validate" {
        return validate::constraints(g, &labels, opts, budget);
    }
    let first = if name == "ontology.hierarchy" {
        labels.parent
    } else {
        labels.instance
    };
    let sources = if opts.contains_key("source") {
        let one = vertex(g, opts, "source")?;
        one..one + 1
    } else {
        0..g.ids.len()
    };
    let mut rows = Vec::new();
    for source in sources {
        let paths = ancestors(g, source, first, labels.parent, budget)?;
        for (i, hop) in paths.iter().enumerate() {
            let name = g.nodes[hop.node][labels.field].as_str();
            budget.charge(256 + name.map_or(0, str::len))?;
            let proof = evidence(&paths, i, budget)?;
            rows.push(vec![
                json!(g.ids[source]),
                json!(g.ids[hop.node]),
                json!(name),
                json!(hop.depth),
                proof,
            ]);
        }
    }
    Ok(output(
        &["source", "classId", "className", "depth", "evidence"],
        rows,
    ))
}

struct Labels<'a> {
    parent: &'a str,
    instance: &'a str,
    field: &'a str,
}

fn identifier(value: &str) -> Result<&str> {
    if value.trim().is_empty() || value.len() > 4096 {
        Err(invalid("expected a nonempty name of at most 4096 bytes"))
    } else {
        Ok(value)
    }
}

fn relation<'a>(g: &'a Projection<'_>, edge: u64) -> Result<&'a str> {
    g.graph
        .edges
        .get(&edge)
        .and_then(|e| e["_label"].as_str())
        .ok_or_else(|| Error::new("execute", "invalid projected relationship"))
}

struct Hop {
    node: usize,
    via: u64,
    previous: Option<usize>,
    depth: usize,
}

// A non-empty path back to the seed is significant for hierarchy validation.
// Delaying the visited mark until the first edge makes self loops visible.
fn ancestors(
    g: &Projection<'_>,
    source: usize,
    first: &str,
    parent: &str,
    budget: &Budget,
) -> Result<Vec<Hop>> {
    let mut seen = BTreeSet::new();
    let mut queue = Vec::<Hop>::new();
    let mut cursor = 0usize;
    loop {
        budget.tick(1)?;
        let previous = cursor.checked_sub(1);
        let (node, label, depth) = match previous {
            None => (source, first, 1),
            Some(i) => (queue[i].node, parent, queue[i].depth + 1),
        };
        for arc in &g.adj[node] {
            budget.tick(1)?;
            if relation(g, arc.id)? == label && seen.insert(arc.to) {
                budget.charge(128)?;
                queue.push(Hop {
                    node: arc.to,
                    via: arc.id,
                    previous,
                    depth,
                });
            }
        }
        if cursor == queue.len() {
            break;
        }
        cursor += 1;
    }
    Ok(queue)
}

fn evidence(paths: &[Hop], i: usize, budget: &Budget) -> Result<Value> {
    let depth = paths[i].depth;
    budget.tick(depth)?;
    budget.charge(depth.saturating_mul(size_of::<Value>()))?;
    let mut result = Vec::with_capacity(depth);
    let mut index = Some(i);
    while let Some(k) = index {
        result.push(json!(paths[k].via));
        index = paths[k].previous;
    }
    result.reverse();
    Ok(Value::Array(result))
}
