//! Read-only traversals. Vertex positions never escape the projection.
use super::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

pub const NAMES: &[&str] = &[
    "algo.bfs",
    "algo.dfs",
    "algo.reachable",
    "algo.dijkstra",
    "algo.k_shortest",
    "algo.topological",
    "algo.mst",
];

pub fn run(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    budget.check()?;
    match name {
        "algo.bfs" | "algo.dfs" | "algo.reachable" => traverse(name, g, opts, budget),
        "algo.dijkstra" | "algo.k_shortest" => shortest(name, g, opts, budget),
        "algo.topological" => topological(g, opts, budget),
        "algo.mst" => forest(g, opts, budget),
        _ => Err(invalid("unknown path algorithm")),
    }
}

fn max_depth(g: &Projection<'_>, opts: &Props) -> Result<usize> {
    // All supported walks visit each vertex at most once per path.
    let bound = g.ids.len().saturating_sub(1);
    match opts.get("maxDepth") {
        Some(val) => val
            .as_u64()
            .map(|n| n.min(bound as u64) as usize)
            .ok_or_else(|| invalid("maxDepth must be a nonnegative integer")),
        None => Ok(bound),
    }
}

const ROW_BYTES: usize = size_of::<Vec<Value>>() + 5 * size_of::<Value>();

#[derive(Clone, Copy)]
struct Visit {
    node: usize,
    depth: usize,
    parent: Option<(usize, u64)>,
    next: usize,
}

fn traverse(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    let dfs = name == "algo.dfs";
    let (target, cap) = if name == "algo.reachable" {
        check_keys(opts, &["source", "target", "maxDepth"])?;
        (Some(vertex(g, opts, "target")?), usize::MAX)
    } else {
        check_keys(opts, &["source", "limit", "maxDepth"])?;
        (None, limit(opts, "limit", 100_000, 100_000)?)
    };
    let source = vertex(g, opts, "source")?;
    let max = max_depth(g, opts)?;
    let mut rows = Vec::new();
    budget.charge(g.ids.len().saturating_mul(1 + size_of::<Visit>()))?;
    let mut visited = vec![false; g.ids.len()];
    let mut queue = VecDeque::from([Visit {
        node: source,
        depth: 0,
        parent: None,
        next: 0,
    }]);
    visited[source] = true;
    // DFS keeps the current frame on the stack and resumes at its next
    // edge. Siblings are only marked when discovered, like recursive DFS.
    while let Some(frame) = queue.front_mut() {
        let Visit {
            node,
            depth,
            parent,
            next,
        } = *frame;
        budget.tick(1)?;
        if next == 0 {
            if target == Some(node) {
                return Ok(output(
                    &["reachable", "hops"],
                    vec![vec![json!(true), json!(depth)]],
                ));
            }
            if target.is_none() {
                budget.charge(ROW_BYTES)?;
                rows.push(vec![
                    json!(g.ids[node]),
                    json!(depth),
                    json!(parent.map(|(v, _)| g.ids[v])),
                    json!(parent.map(|(_, e)| e)),
                ]);
                if rows.len() == cap {
                    break;
                }
            }
        }
        if depth >= max || next == g.adj[node].len() {
            queue.pop_front();
            continue;
        }
        let edge = g.adj[node][next];
        frame.next += 1;
        if !visited[edge.to] {
            visited[edge.to] = true;
            let child = Visit {
                node: edge.to,
                depth: depth + 1,
                parent: Some((node, edge.id)),
                next: 0,
            };
            if dfs {
                queue.push_front(child)
            } else {
                queue.push_back(child)
            }
        }
    }
    if target.is_some() {
        return Ok(output(
            &["reachable", "hops"],
            vec![vec![json!(false), Value::Null]],
        ));
    }
    Ok(output(&["nodeId", "depth", "parentId", "edgeId"], rows))
}

// A compact arena shares prefixes without cloning a vector at each hop.
// Records reference earlier records only. No recursion is needed for drop.
#[derive(Clone, Copy)]
struct Prefix {
    node: usize,
    parent: Option<(usize, u64)>,
}

fn includes(paths: &[Prefix], mut cursor: usize, vertex: usize, budget: &Budget) -> Result<bool> {
    loop {
        budget.tick(1)?;
        let current = paths[cursor];
        if current.node == vertex {
            return Ok(true);
        }
        match current.parent {
            Some((previous, _)) => cursor = previous,
            None => return Ok(false),
        }
    }
}

fn evidence(
    g: &Projection<'_>,
    paths: &[Prefix],
    mut cursor: usize,
    hops: usize,
    cost: f64,
    budget: &Budget,
) -> Result<Vec<Value>> {
    let target = g.ids[paths[cursor].node];
    budget.charge(ROW_BYTES.saturating_add(size_of::<Value>().saturating_mul(2 * hops + 1)))?;
    let mut nodes = Vec::with_capacity(hops + 1);
    let mut edges = Vec::with_capacity(hops);
    loop {
        budget.tick(1)?;
        let prefix = paths[cursor];
        nodes.push(json!(g.ids[prefix.node]));
        if let Some((previous, edge)) = prefix.parent {
            cursor = previous;
            edges.push(json!(edge));
        } else {
            break;
        }
    }
    nodes.reverse();
    edges.reverse();
    Ok(vec![
        json!(target),
        json!(cost),
        Value::Array(nodes),
        Value::Array(edges),
    ])
}

// Lower bounds are on hops, not weight. An unreachable branch cannot
// contain a viable simple path even without the current visited set.
fn hops_to(g: &Projection<'_>, target: usize, budget: &Budget) -> Result<Vec<usize>> {
    budget.charge(g.ids.len().saturating_mul(2 * size_of::<usize>()))?;
    let mut hops = vec![usize::MAX; g.ids.len()];
    let mut queue = VecDeque::from([target]);
    hops[target] = 0;
    while let Some(v) = queue.pop_front() {
        budget.tick(1)?;
        for edge in &g.rev[v] {
            budget.tick(1)?;
            if hops[edge.to] == usize::MAX {
                hops[edge.to] = hops[v] + 1;
                queue.push_back(edge.to);
            }
        }
    }
    Ok(hops)
}

fn shortest(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    let source = vertex(g, opts, "source")?;
    let (target, cap, multi) = if name == "algo.k_shortest" {
        check_keys(opts, &["source", "target", "k", "maxDepth"])?;
        (
            Some(vertex(g, opts, "target")?),
            limit(opts, "k", 3, 100)?,
            true,
        )
    } else if opts.contains_key("target") {
        check_keys(opts, &["source", "target"])?;
        (Some(vertex(g, opts, "target")?), 1, false)
    } else {
        check_keys(opts, &["source", "limit"])?;
        (None, limit(opts, "limit", 100_000, 100_000)?, false)
    };
    let max = max_depth(g, opts)?;
    let remaining = match target {
        Some(v) if multi && v != source => Some(hops_to(g, v, budget)?),
        _ => None,
    };
    let mut best = if multi {
        Vec::new()
    } else {
        budget.charge(g.ids.len().saturating_mul(size_of::<(u64, usize)>()))?;
        let mut labels = vec![(u64::MAX, usize::MAX); g.ids.len()];
        labels[source] = (0, 0);
        labels
    };
    // Nonnegative finite f64 bits have the same order as their values.
    // The keys are cost, hop count and insertion order. For k paths,
    // keep distinct prefixes even if they end at the same vertex.
    type Key = (u64, usize, usize);
    const ENTRY: usize = 2 * (size_of::<Key>() + size_of::<Prefix>());
    budget.charge(ENTRY)?;
    let mut paths = vec![Prefix {
        node: source,
        parent: None,
    }];
    let mut queue = BinaryHeap::<Reverse<Key>>::from([Reverse((0, 0, 0))]);
    let mut rows = Vec::new();
    while let Some(Reverse((bits, hops, cursor))) = queue.pop() {
        budget.tick(1)?;
        let node = paths[cursor].node;
        if !multi && best[node] != (bits, hops) {
            continue;
        }
        let cost = f64::from_bits(bits);
        if target.is_none() || target == Some(node) {
            rows.push(evidence(g, &paths, cursor, hops, cost, budget)?);
            if rows.len() == cap {
                break;
            }
            if target.is_some() {
                continue;
            }
        }
        if hops >= max {
            continue;
        }
        for edge in &g.adj[node] {
            budget.tick(1)?;
            if remaining
                .as_ref()
                .is_some_and(|lower| lower[edge.to] >= max - hops)
                || (multi && includes(&paths, cursor, edge.to, budget)?)
            {
                continue;
            }
            let next_cost = cost + edge.weight;
            if !next_cost.is_finite() {
                return Err(Error::new("execute", "path cost overflow"));
            }
            let key = (next_cost.to_bits(), hops + 1);
            if !multi {
                if best[edge.to] <= key {
                    continue;
                }
                best[edge.to] = key;
            }
            budget.charge(ENTRY)?;
            queue.push(Reverse((key.0, key.1, paths.len())));
            paths.push(Prefix {
                node: edge.to,
                parent: Some((cursor, edge.id)),
            });
        }
    }
    Ok(output(&["nodeId", "cost", "nodes", "edges"], rows))
}

fn topological(g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    check_keys(opts, &[])?;
    if !g.directed {
        return Err(invalid("topological order requires directed:true"));
    }
    budget.charge(
        g.ids
            .len()
            .saturating_mul(3 * size_of::<usize>() + ROW_BYTES),
    )?;
    let mut ready = BinaryHeap::new();
    let mut incoming = Vec::with_capacity(g.ids.len());
    for (node, arcs) in g.rev.iter().enumerate() {
        budget.tick(1)?;
        incoming.push(arcs.len());
        if arcs.is_empty() {
            ready.push(Reverse(node))
        }
    }
    let mut rows = Vec::with_capacity(g.ids.len());
    while let Some(Reverse(v)) = ready.pop() {
        budget.tick(1)?;
        rows.push(vec![json!(g.ids[v]), json!(rows.len())]);
        for edge in &g.adj[v] {
            budget.tick(1)?;
            incoming[edge.to] -= 1;
            if incoming[edge.to] == 0 {
                ready.push(Reverse(edge.to))
            }
        }
    }
    if rows.len() != g.ids.len() {
        // Every remaining node has a remaining predecessor. Mark these
        // using an impossible in-degree. The first repeated node lies
        // on the cycle, even if we started downstream of it.
        let mut node = incoming
            .iter()
            .position(|n| *n > 0)
            .ok_or_else(|| Error::new("execute", "inconsistent projection"))?;
        while incoming[node] != usize::MAX {
            incoming[node] = usize::MAX;
            budget.tick(1)?;
            let mut parent = None;
            for edge in &g.rev[node] {
                budget.tick(1)?;
                if incoming[edge.to] > 0 {
                    parent = Some(edge.to);
                    break;
                }
            }
            node = parent.ok_or_else(|| Error::new("execute", "inconsistent projection"))?;
        }
        return Err(Error::new(
            "execute",
            format!("directed cycle through node {}", g.ids[node]),
        ));
    }
    Ok(output(&["nodeId", "position"], rows))
}

// Prim starts at the lowest remaining ID in every component, including
// isolated vertices. Parallel edges compete by cost and then by edge ID.
fn forest(g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    check_keys(opts, &[])?;
    if g.directed {
        return Err(invalid("mst requires directed:false"));
    }
    type Key = (u64, u64, usize, usize);
    budget.charge(g.ids.len().saturating_mul(ROW_BYTES + 1))?;
    let mut seen = vec![false; g.ids.len()];
    let mut rows = Vec::with_capacity(g.ids.len());
    let mut queue = BinaryHeap::<Reverse<Key>>::new();
    for root in 0..g.ids.len() {
        budget.tick(1)?;
        if seen[root] {
            continue;
        }
        seen[root] = true;
        rows.push(vec![
            json!(g.ids[root]),
            json!(g.ids[root]),
            Value::Null,
            Value::Null,
            json!(0.0),
        ]);
        let mut current = root;
        loop {
            for edge in &g.adj[current] {
                budget.tick(1)?;
                if !seen[edge.to] {
                    budget.charge(2 * size_of::<Key>())?;
                    let weight = edge.weight + 0.0; // normalize negative zero
                    queue.push(Reverse((weight.to_bits(), edge.id, current, edge.to)));
                }
            }
            let picked = loop {
                budget.tick(1)?;
                match queue.pop() {
                    Some(Reverse(item)) if !seen[item.3] => break Some(item),
                    Some(_) => continue,
                    None => break None,
                }
            };
            let Some((bits, edge, from, to)) = picked else {
                break;
            };
            seen[to] = true;
            rows.push(vec![
                json!(g.ids[root]),
                json!(g.ids[to]),
                json!(g.ids[from]),
                json!(edge),
                json!(f64::from_bits(bits)),
            ]);
            current = to;
        }
    }
    Ok(output(
        &["componentRoot", "nodeId", "parentId", "edgeId", "weight"],
        rows,
    ))
}

#[cfg(test)]
mod tests;
