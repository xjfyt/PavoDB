//! Deterministic centralities on a bounded read-only projection.
//! No adjacency matrix or per-source predecessor lists are materialized.
use super::*;

pub const NAMES: &[&str] = &[
    "algo.pagerank",
    "algo.degree",
    "algo.hits",
    "algo.eigenvector",
    "algo.katz",
    "algo.betweenness",
    "algo.closeness",
    "algo.harmonic",
];

pub fn run(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    let n = g.ids.len();
    let take = if opts.contains_key("topK") {
        limit(opts, "topK", 1, usize::MAX)?.min(n)
    } else {
        n
    };
    // Reserve numeric workspace and sorted indices before any per-vertex allocation.
    budget.tick(n)?;
    budget.charge(n.saturating_mul(96))?;
    match name {
        "algo.degree" => {
            check_keys(opts, &["topK"])?;
            degree(g, take, budget)
        }
        "algo.betweenness" | "algo.closeness" | "algo.harmonic" => {
            let scores = geodesic(name, g, opts, budget)?;
            ranked(g, take, budget, &scores, &[], |_| vec![])
        }
        "algo.pagerank" | "algo.hits" | "algo.eigenvector" | "algo.katz" => {
            let result = iterate(name, g, opts, budget)?;
            let fields: &[&str] = if result.hubs.is_some() {
                &["iterations", "converged", "hub"]
            } else {
                &["iterations", "converged"]
            };
            ranked(g, take, budget, &result.scores, fields, |i| {
                let mut values = vec![json!(result.iterations), json!(result.converged)];
                if let Some(hubs) = &result.hubs {
                    values.push(json!(hubs[i]));
                }
                values
            })
        }
        _ => Err(invalid(format!("unknown centrality {name}"))),
    }
}

fn finite(x: f64) -> Result<f64> {
    if x.is_finite() {
        Ok(x)
    } else {
        Err(Error::new("execute", "centrality arithmetic overflow"))
    }
}

fn ranked(
    g: &Projection<'_>,
    take: usize,
    budget: &Budget,
    scores: &[f64],
    extra: &[&str],
    fields: impl Fn(usize) -> Vec<Value>,
) -> Result<Output> {
    let mut indices: Vec<_> = (0..scores.len()).collect();
    let order = |&a: &usize, &b: &usize| {
        scores[b]
            .total_cmp(&scores[a])
            .then_with(|| g.ids[a].cmp(&g.ids[b]))
    };
    if take < indices.len() {
        indices.select_nth_unstable_by(take, order);
        indices.truncate(take);
    }
    budget.tick(take.saturating_mul(1 + take.checked_ilog2().unwrap_or(0) as usize))?;
    indices.sort_unstable_by(order);
    let mut columns = vec!["nodeId", "score"];
    columns.extend_from_slice(extra);
    budget.charge(take.saturating_mul(64 + columns.len() * size_of::<Value>()))?;
    let mut rows = Vec::with_capacity(take);
    for i in indices {
        budget.tick(1)?;
        let mut row = Vec::with_capacity(columns.len());
        row.push(json!(g.ids[i]));
        row.push(json!(finite(scores[i])?));
        row.extend(fields(i));
        rows.push(row);
    }
    Ok(output(&columns, rows))
}

fn degree(g: &Projection<'_>, take: usize, budget: &Budget) -> Result<Output> {
    let mut stats = Vec::with_capacity(g.ids.len());
    let mut scores = Vec::with_capacity(g.ids.len());
    for (i, (incoming, outgoing)) in g.rev.iter().zip(&g.adj).enumerate() {
        let count = |edges: &[ArcEdge]| -> Result<(usize, f64)> {
            budget.tick(edges.len() + 1)?;
            let mut degree = edges.len();
            let mut strength = 0.;
            for edge in edges {
                strength += edge.weight;
                // Each end of an undirected self-loop is incident to the vertex.
                if !g.directed && edge.to == i {
                    degree += 1;
                    strength += edge.weight;
                }
            }
            Ok((degree, finite(strength)?))
        };
        let (indeg, ins) = count(incoming)?;
        let (outdeg, outs) = count(outgoing)?;
        scores.push(finite(if g.directed { ins + outs } else { outs })?);
        stats.push((indeg, outdeg, ins, outs));
    }
    ranked(
        g,
        take,
        budget,
        &scores,
        &["inDegree", "outDegree", "inStrength", "outStrength"],
        |i| {
            let (indeg, outdeg, ins, outs) = stats[i];
            vec![json!(indeg), json!(outdeg), json!(ins), json!(outs)]
        },
    )
}

struct Iteration {
    scores: Vec<f64>,
    hubs: Option<Vec<f64>>,
    iterations: usize,
    converged: bool,
}

fn residual(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum()
}

fn normalize(v: &mut [f64]) -> Result<()> {
    let norm = finite(v.iter().fold(0.0_f64, |sum, x| sum.hypot(*x)))?;
    if norm > 0.0 {
        for x in v {
            *x /= norm;
        }
    }
    Ok(())
}

fn distribution(g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Vec<f64>> {
    let n = g.ids.len();
    let Some(value) = opts.get("seeds") else {
        return Ok(vec![1. / n.max(1) as f64; n]);
    };
    let seeds = value
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid("seeds must be a nonempty array of projected node IDs"))?;
    let mut prior = vec![0.; n];
    for seed in seeds {
        budget.tick(1)?;
        let id = seed
            .as_u64()
            .ok_or_else(|| invalid("seed must be a node ID"))?;
        let i = g.index(id)?;
        if prior[i] != 0. {
            return Err(invalid("duplicate PageRank seed"));
        }
        prior[i] = 1. / seeds.len() as f64;
    }
    Ok(prior)
}

fn iterate(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Iteration> {
    let mut keys = vec!["topK", "maxIterations", "tolerance"];
    match name {
        "algo.pagerank" => keys.extend(["damping", "seeds"]),
        "algo.katz" => keys.extend(["alpha", "beta"]),
        _ => {}
    }
    check_keys(opts, &keys)?;
    let cap = limit(opts, "maxIterations", 100, 10_000)?;
    let tol = number(opts, "tolerance", 1e-8)?;
    if !tol.is_finite() || tol <= 0. {
        return Err(invalid("tolerance must be positive and finite"));
    }
    let n = g.ids.len();
    let init = 1. / (n.max(1) as f64).sqrt();
    let mut result = Iteration {
        scores: vec![init; n],
        hubs: (name == "algo.hits").then(|| vec![init; n]),
        iterations: 0,
        converged: false,
    };
    let mut next = vec![0.; n];
    match name {
        "algo.pagerank" => {
            let damp = number(opts, "damping", 0.85)?;
            if !(0.0..1.0).contains(&damp) {
                return Err(invalid("damping must be in [0,1)"));
            }
            let prior = distribution(g, opts, budget)?;
            let out = out_strength(g, budget)?;
            result.scores.copy_from_slice(&prior);
            for step in 1..=cap {
                let mut dangling = 0.;
                next.fill(0.);
                for (i, edges) in g.adj.iter().enumerate() {
                    budget.tick(edges.len() + 1)?;
                    if out[i] == 0. {
                        dangling += result.scores[i];
                        continue;
                    }
                    for edge in edges {
                        next[edge.to] += damp * result.scores[i] * (edge.weight / out[i]);
                    }
                }
                let restart = 1. - damp + damp * dangling;
                for (x, p) in next.iter_mut().zip(&prior) {
                    *x += restart * p;
                }
                if result.advance(step, &mut next, 0., tol)? {
                    break;
                }
            }
        }
        "algo.katz" => {
            let max_out = out_strength(g, budget)?.into_iter().fold(0., f64::max);
            // ||alpha A^T||_1 < 1 is sufficient for contraction, including multigraphs.
            let alpha = number(opts, "alpha", 0.9 / max_out.max(1.))?;
            let beta = number(opts, "beta", 1.)?;
            if !alpha.is_finite()
                || alpha < 0.
                || alpha * max_out >= 1.
                || !beta.is_finite()
                || beta <= 0.
            {
                return Err(invalid(
                    "Katz requires alpha >= 0, alpha * maxOutStrength < 1 and beta > 0",
                ));
            }
            result.scores.fill(beta);
            for step in 1..=cap {
                next.fill(beta);
                for (i, edges) in g.adj.iter().enumerate() {
                    budget.tick(edges.len() + 1)?;
                    for edge in edges {
                        next[edge.to] += result.scores[i] * (alpha * edge.weight);
                    }
                }
                if result.advance(step, &mut next, 0., tol)? {
                    break;
                }
            }
        }
        _ => {
            let mut scale = 0.0_f64;
            for edges in &g.adj {
                budget.tick(edges.len() + 1)?;
                for edge in edges {
                    scale = scale.max(edge.weight);
                }
            }
            if scale == 0. {
                result.scores.fill(0.);
                if let Some(hubs) = &mut result.hubs {
                    hubs.fill(0.);
                }
                result.converged = true;
                return Ok(result);
            }
            let mut scratch = vec![0.; n];
            for step in 1..=cap {
                let mut hub_delta = 0.;
                if let Some(hubs) = &mut result.hubs {
                    next.fill(0.);
                    multiply(&g.adj, hubs, &mut next, scale, budget)?;
                    scratch.fill(0.);
                    multiply(&g.rev, &next, &mut scratch, scale, budget)?;
                    hub_delta = residual(hubs, &scratch);
                    std::mem::swap(hubs, &mut scratch);
                } else {
                    // The identity shift preserves eigenvectors and removes the
                    // sign oscillation of the dominant pair in bipartite graphs.
                    next.copy_from_slice(&result.scores);
                    multiply(&g.adj, &result.scores, &mut next, scale, budget)?;
                }
                if result.advance(step, &mut next, hub_delta, tol)? {
                    break;
                }
            }
        }
    }
    Ok(result)
}

impl Iteration {
    fn advance(&mut self, step: usize, next: &mut Vec<f64>, extra: f64, tol: f64) -> Result<bool> {
        let change = finite(residual(&self.scores, next) + extra)?;
        std::mem::swap(&mut self.scores, next);
        self.iterations = step;
        self.converged = change <= tol;
        Ok(self.converged)
    }
}

fn out_strength(g: &Projection<'_>, budget: &Budget) -> Result<Vec<f64>> {
    g.adj
        .iter()
        .map(|edges| {
            budget.tick(edges.len() + 1)?;
            finite(edges.iter().map(|edge| edge.weight).sum())
        })
        .collect()
}

fn multiply(
    adj: &[Vec<ArcEdge>],
    input: &[f64],
    acc: &mut [f64],
    scale: f64,
    budget: &Budget,
) -> Result<()> {
    for (x, edges) in input.iter().zip(adj) {
        budget.tick(edges.len() + 1)?;
        for edge in edges {
            acc[edge.to] += x * (edge.weight / scale);
        }
    }
    normalize(acc)
}

// BFS discovery order is also a topological ordering of the shortest-path DAG.
// Brandes dependencies are accumulated in reverse order over the transposed graph.
fn geodesic(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Vec<f64>> {
    let between = name == "algo.betweenness";
    if between {
        check_keys(opts, &["topK", "normalized"])?;
    } else {
        check_keys(opts, &["topK", "normalized", "incoming"])?;
    }
    if opts.contains_key("weight") {
        return Err(invalid(
            "distance centralities require an unweighted projection",
        ));
    }
    let normalized = flag(opts, "normalized", true)?;
    let adj = if flag(opts, "incoming", false)? {
        &g.rev
    } else {
        &g.adj
    };
    let n = g.ids.len();
    let mut scores = vec![0.; n];
    let mut queue = Vec::with_capacity(n);
    let mut distance = vec![usize::MAX; n];
    let mut paths = vec![0.; n];
    let mut dependency = vec![0.; n];
    for source in 0..n {
        budget.tick(n)?;
        queue.clear();
        distance.fill(usize::MAX);
        paths.fill(0.);
        dependency.fill(0.);
        queue.push(source);
        distance[source] = 0;
        paths[source] = 1.;
        let mut head = 0;
        while head < queue.len() {
            let i = queue[head];
            head += 1;
            budget.tick(adj[i].len() + 1)?;
            for edge in &adj[i] {
                let j = edge.to;
                if distance[j] == usize::MAX {
                    queue.push(j);
                    distance[j] = distance[i] + 1;
                }
                if between && distance[j] == distance[i] + 1 {
                    paths[j] = finite(paths[j] + paths[i])?;
                }
            }
        }
        let count = queue.len() - 1;
        if count == 0 {
            continue;
        }
        if between {
            for &j in queue[1..].iter().rev() {
                budget.tick(g.rev[j].len() + 1)?;
                for edge in &g.rev[j] {
                    let i = edge.to;
                    if distance[i] == distance[j] - 1 {
                        dependency[i] += (paths[i] / paths[j]) * (1. + dependency[j]);
                    }
                }
                scores[j] += dependency[j];
            }
        } else {
            let hops = queue[1..].iter().map(|&v| distance[v] as f64);
            scores[source] = if name == "algo.harmonic" {
                let sum = hops.map(|d| 1. / d).sum::<f64>();
                if normalized {
                    sum / (n - 1) as f64
                } else {
                    sum
                }
            } else {
                let local = count as f64 / hops.sum::<f64>();
                if normalized {
                    local * (count as f64 / (n - 1) as f64)
                } else {
                    local
                }
            };
        }
    }
    if between && n > 2 {
        let divisor = if normalized {
            (n - 1) as f64 * (n - 2) as f64
        } else if g.directed {
            1.
        } else {
            2.
        };
        for score in &mut scores {
            *score /= divisor;
        }
    }
    Ok(scores)
}

#[cfg(test)]
mod tests;
