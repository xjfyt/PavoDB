//! Components, local structure and community discovery over a read-only projection.
use super::*;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

mod partition;
pub use partition::louvain_unweighted;
#[cfg(test)]
mod tests;

pub const NAMES: &[&str] = &[
    "algo.wcc",
    "algo.scc",
    "algo.label_propagation",
    "algo.louvain",
    "algo.triangles",
    "algo.clustering",
    "algo.kcore",
    "algo.jaccard",
    "algo.link_prediction",
    "algo.recommend_links",
];

fn charge_workspace(n: usize, budget: &Budget) -> Result<()> {
    budget.tick(n)?;
    budget.charge(n.saturating_mul(96))
}

pub fn run(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    let accepted: &[&str] = match name {
        "algo.label_propagation" => &["maxIterations"],
        "algo.louvain" => &["maxIterations", "maxLevels", "resolution"],
        "algo.jaccard" | "algo.link_prediction" => &["source", "target"],
        "algo.recommend_links" => &["source", "limit"],
        "algo.wcc" | "algo.scc" | "algo.kcore" | "algo.triangles" | "algo.clustering" => &[],
        _ => return Err(invalid("unknown community procedure")),
    };
    check_keys(opts, accepted)?;
    let weighted = matches!(name, "algo.label_propagation" | "algo.louvain");
    if !weighted && opts.contains_key("weight") {
        return Err(invalid("this procedure requires an unweighted projection"));
    }
    charge_workspace(g.ids.len(), budget)?;
    if weighted {
        return partition::detect(name, g, opts, budget);
    }
    if matches!(name, "algo.wcc" | "algo.scc") {
        let components = components(g, name == "algo.scc" && g.directed, budget)?;
        return groups(
            g,
            &components,
            &["nodeId", "componentId", "size"],
            &[],
            budget,
        );
    }
    let adj = simple(g, budget)?;
    match name {
        "algo.kcore" => cores(g, &adj, budget),
        "algo.triangles" | "algo.clustering" => triangles(g, &adj, budget),
        _ => links(name, g, &adj, opts, budget),
    }
}

fn charge_groups(n: usize, cols: &[&str], budget: &Budget) -> Result<()> {
    budget.charge(n.saturating_mul(32 + cols.len() * size_of::<Value>()))
}

// Report minimum original identity, never an internal index or a transient label.
fn groups(
    g: &Projection<'_>,
    classes: &[usize],
    cols: &[&str],
    extra: &[Value],
    budget: &Budget,
) -> Result<Output> {
    let n = classes.len();
    charge_groups(n, cols, budget)?;
    let mut sizes = vec![0usize; n];
    let mut keys = vec![u64::MAX; n];
    for (&id, &class) in g.ids.iter().zip(classes) {
        budget.tick(1)?;
        sizes[class] += 1;
        keys[class] = keys[class].min(id);
    }
    let mut rows = Vec::with_capacity(n);
    for (&id, &class) in g.ids.iter().zip(classes) {
        budget.tick(1)?;
        let mut row = Vec::with_capacity(cols.len());
        row.extend([json!(id), json!(keys[class]), json!(sizes[class])]);
        row.extend_from_slice(extra);
        rows.push(row);
    }
    Ok(output(cols, rows))
}

// Iterative Kosaraju avoids consuming the process stack on long paths.
// Weak connectivity needs just the second pass, with both edge directions.
fn components(g: &Projection<'_>, strong: bool, budget: &Budget) -> Result<Vec<usize>> {
    let n = g.ids.len();
    let mut order = Vec::with_capacity(n);
    if strong {
        let mut seen = vec![false; n];
        let mut dfs: Vec<(usize, usize)> = Vec::new();
        for (root, _) in g.ids.iter().enumerate() {
            if seen[root] {
                continue;
            }
            seen[root] = true;
            dfs.push((root, 0));
            while let Some((u, next)) = dfs.last_mut() {
                budget.tick(1)?;
                if let Some(e) = g.adj[*u].get(*next) {
                    *next += 1;
                    if !seen[e.to] {
                        seen[e.to] = true;
                        dfs.push((e.to, 0));
                    }
                } else {
                    order.push(*u);
                    dfs.pop();
                }
            }
        }
    } else {
        order.extend(0..n);
    }
    let mut groups = vec![usize::MAX; n];
    let mut stack = Vec::new();
    for root in order.into_iter().rev() {
        if groups[root] != usize::MAX {
            continue;
        }
        groups[root] = root;
        stack.push(root);
        while let Some(i) = stack.pop() {
            budget.tick(1)?;
            let forward: &[ArcEdge] = if strong || !g.directed {
                &[]
            } else {
                g.adj[i].as_slice()
            };
            for edge in g.rev[i].iter().chain(forward) {
                budget.tick(1)?;
                if groups[edge.to] == usize::MAX {
                    groups[edge.to] = root;
                    stack.push(edge.to);
                }
            }
        }
    }
    Ok(groups)
}

// For local structural scores use an undirected, loop-free simple graph.
type Simple = [BTreeSet<usize>];

fn simple(g: &Projection<'_>, budget: &Budget) -> Result<Vec<BTreeSet<usize>>> {
    let mut adj = vec![BTreeSet::new(); g.ids.len()];
    for (i, row) in g.adj.iter().enumerate() {
        for edge in row {
            budget.tick(1)?;
            if i != edge.to && adj[i].insert(edge.to) {
                budget.charge(96)?;
                adj[edge.to].insert(i);
            }
        }
    }
    Ok(adj)
}

fn cores(g: &Projection<'_>, adj: &Simple, budget: &Budget) -> Result<Output> {
    budget.charge(adj.len().saturating_mul(112))?;
    let mut degree: Vec<_> = adj.iter().map(BTreeSet::len).collect();
    let mut heap: BinaryHeap<_> = degree
        .iter()
        .enumerate()
        .map(|(i, &d)| Reverse((d, i)))
        .collect();
    // Degrees never fall below the peel level. Every removed vertex therefore
    // has its final core number, and later peels cannot decrease it.
    while let Some(Reverse((d, u))) = heap.pop() {
        budget.tick(1)?;
        if degree[u] != d {
            continue;
        }
        for &v in &adj[u] {
            budget.tick(1)?;
            if degree[v] > d {
                degree[v] -= 1;
                budget.charge(size_of::<(usize, usize)>())?;
                heap.push(Reverse((degree[v], v)));
            }
        }
    }
    budget.tick(g.ids.len())?;
    let rows = g
        .ids
        .iter()
        .zip(degree)
        .map(|(&id, d)| vec![json!(id), json!(d)])
        .collect();
    Ok(output(&["nodeId", "core"], rows))
}

fn triangles(g: &Projection<'_>, adj: &Simple, budget: &Budget) -> Result<Output> {
    let n = adj.len();
    budget.charge(n.saturating_mul(176))?;
    let mut counts = vec![0u64; n];
    // Orient by degree and then dense id. Every triangle has exactly one
    // lowest vertex u and middle vertex v in this ordering.
    let mut forward = vec![Vec::new(); n];
    for (u, set) in adj.iter().enumerate() {
        for &v in set {
            budget.tick(1)?;
            if (set.len(), u) < (adj[v].len(), v) {
                budget.charge(2 * size_of::<usize>())?;
                forward[u].push(v);
            }
        }
    }
    let mut stamp = vec![usize::MAX; n];
    for (u, targets) in forward.iter().enumerate() {
        budget.tick(targets.len())?;
        for &v in targets {
            stamp[v] = u;
        }
        for &v in targets {
            budget.tick(1)?;
            for &w in &forward[v] {
                budget.tick(1)?;
                if stamp[w] == u {
                    counts[u] += 1;
                    counts[v] += 1;
                    counts[w] += 1;
                }
            }
        }
    }
    let mut rows = Vec::with_capacity(n);
    for (i, t) in counts.into_iter().enumerate() {
        budget.tick(1)?;
        let degree = adj[i].len() as f64;
        let coefficient = if degree >= 2.0 {
            2.0 * t as f64 / (degree * (degree - 1.0))
        } else {
            0.0
        };
        rows.push(vec![json!(g.ids[i]), json!(t), json!(coefficient)]);
    }
    Ok(output(&["nodeId", "triangles", "coefficient"], rows))
}

#[derive(Default)]
struct Score {
    common: usize,
    adamic: f64,
    resource: f64,
}
impl Score {
    fn add(&mut self, degree: usize) {
        // A common neighbor of distinct vertices has at least degree two.
        self.common += 1;
        self.adamic += 1.0 / (degree as f64).ln();
        self.resource += 1.0 / degree as f64;
    }
    fn row(
        &self,
        g: &Projection<'_>,
        adj: &Simple,
        u: usize,
        v: usize,
        only_jaccard: bool,
    ) -> Vec<Value> {
        let union = adj[u].len() + adj[v].len() - self.common;
        let similarity = if union == 0 {
            0.0
        } else {
            self.common as f64 / union as f64
        };
        let mut row = vec![json!(g.ids[u]), json!(g.ids[v]), json!(similarity)];
        if !only_jaccard {
            row.extend([
                json!(self.common),
                json!(self.adamic),
                json!(self.resource),
                json!(adj[u].len() as u64 * adj[v].len() as u64),
            ]);
        }
        row
    }
}

fn links(
    name: &str,
    g: &Projection<'_>,
    adj: &Simple,
    opts: &Props,
    budget: &Budget,
) -> Result<Output> {
    let cols = [
        "source",
        "target",
        "jaccard",
        "commonNeighbors",
        "adamicAdar",
        "resourceAllocation",
        "preferentialAttachment",
    ];
    let u = vertex(g, opts, "source")?;
    if name != "algo.recommend_links" {
        let v = vertex(g, opts, "target")?;
        if u == v {
            return Err(invalid("source and target must be distinct"));
        }
        let mut score = Score::default();
        for &w in &adj[u] {
            budget.tick(1)?;
            if adj[v].contains(&w) {
                score.add(adj[w].len());
            }
        }
        let one = name == "algo.jaccard";
        let row = score.row(g, adj, u, v, one);
        return Ok(output(if one { &cols[..3] } else { &cols }, vec![row]));
    }
    let top = limit(opts, "limit", 10, 1000)?;
    let mut candidates = BTreeMap::<usize, Score>::new();
    for &w in &adj[u] {
        budget.tick(1)?;
        for &v in &adj[w] {
            budget.tick(1)?;
            if v != u && !adj[u].contains(&v) {
                let score = candidates.entry(v).or_default();
                if score.common == 0 {
                    budget.charge(160)?;
                }
                score.add(adj[w].len());
            }
        }
    }
    let mut ranked: Vec<_> = candidates.into_iter().collect();
    budget.tick(
        ranked
            .len()
            .saturating_mul(ranked.len().checked_ilog2().unwrap_or(0) as usize),
    )?;
    ranked.sort_unstable_by(|(a, x), (b, y)| y.adamic.total_cmp(&x.adamic).then(a.cmp(b)));
    budget.charge(top.min(ranked.len()) * 320)?;
    let rows = ranked
        .into_iter()
        .take(top)
        .map(|(v, s)| s.row(g, adj, u, v, false))
        .collect();
    Ok(output(&cols, rows))
}
