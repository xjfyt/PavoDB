//! Deterministic label propagation and multilevel Louvain.
use super::*;

type Matrix = Vec<BTreeMap<usize, f64>>;

fn add(matrix: &mut Matrix, i: usize, j: usize, w: f64, budget: &Budget) -> Result<()> {
    let value = matrix[i].entry(j).or_default();
    if *value == 0.0 {
        budget.charge(96)?;
    }
    *value += w;
    if !value.is_finite() {
        return Err(invalid("sum of community weights overflowed"));
    }
    Ok(())
}

// Each physical relationship contributes two symmetric entries, even a loop.
// On an undirected projection each non-loop already has a reverse arc.
fn matrix(g: &Projection<'_>, budget: &Budget) -> Result<Matrix> {
    let mut result = vec![BTreeMap::new(); g.ids.len()];
    let mut total = 0.0;
    for (i, edges) in g.adj.iter().enumerate() {
        for edge in edges {
            budget.tick(1)?;
            let j = edge.to;
            if edge.weight == 0.0 || (!g.directed && i > j) {
                continue;
            }
            add(&mut result, i, j, edge.weight, budget)?;
            add(&mut result, j, i, edge.weight, budget)?;
            total += 2.0 * edge.weight;
        }
    }
    if !total.is_finite() {
        return Err(invalid("sum of community weights overflowed"));
    }
    // No entries exist for a zero-sum graph.
    for row in &mut result {
        for w in row.values_mut() {
            budget.tick(1)?;
            *w /= total;
            if *w == 0.0 {
                return Err(invalid("normalized community weight underflowed"));
            }
        }
    }
    Ok(result)
}

pub(super) fn detect(
    name: &str,
    g: &Projection<'_>,
    opts: &Props,
    budget: &Budget,
) -> Result<Output> {
    let rounds = limit(opts, "maxIterations", 50, 1000)?;
    let mut graph = matrix(g, budget)?;
    let n = graph.len();
    let mut owner: Vec<_> = (0..n).collect();
    if name == "algo.label_propagation" {
        let (iterations, stable) = propagate(&graph, &mut owner, rounds, budget)?;
        return groups(
            g,
            &owner,
            &["nodeId", "communityId", "size", "iterations", "converged"],
            &[json!(iterations), json!(stable)],
            budget,
        );
    }

    let max_levels = limit(opts, "maxLevels", 10, 64)?;
    let resolution = number(opts, "resolution", 1.0)?;
    if !resolution.is_finite() || resolution <= 0.0 || resolution > 1_000_000.0 {
        return Err(invalid("resolution must be in (0,1000000]"));
    }
    let mut iterations = 0;
    let mut levels = 0;
    let mut converged = false;
    let mut quality = 0.0;
    for level in 1..=max_levels {
        levels = level;
        let (class, passes, stable) = optimize(&graph, resolution, rounds, budget)?;
        iterations += passes;
        let (class, count) = compact(&class);
        for c in &mut owner {
            budget.tick(1)?;
            *c = class[*c];
        }
        quality = modularity(&graph, &class, count, resolution, budget)?;
        if !stable || count == graph.len() || count <= 1 || level == max_levels {
            converged = stable && (count == graph.len() || count <= 1);
            break;
        }
        graph = contract(&graph, &class, count, budget)?;
    }
    groups(
        g,
        &owner,
        &[
            "nodeId",
            "communityId",
            "size",
            "modularity",
            "levels",
            "iterations",
            "converged",
        ],
        &[
            json!(quality),
            json!(levels),
            json!(iterations),
            json!(converged),
        ],
        budget,
    )
}

// Exclude self votes. Current label wins exact ties. Otherwise the smallest
// neighboring label wins among equally popular alternatives.
fn propagate(
    graph: &Matrix,
    labels: &mut [usize],
    rounds: usize,
    budget: &Budget,
) -> Result<(usize, bool)> {
    for pass in 1..=rounds {
        let mut changed = false;
        for (i, row) in graph.iter().enumerate() {
            budget.tick(1)?;
            let votes = neighbor_labels(i, row, labels, budget)?;
            let old = labels[i];
            let mut best = votes.get(&old).copied().unwrap_or(0.0);
            for (candidate, weight) in votes {
                budget.tick(1)?;
                if weight > best {
                    labels[i] = candidate;
                    best = weight;
                }
            }
            changed |= old != labels[i];
        }
        if !changed {
            return Ok((pass, true));
        }
    }
    Ok((rounds, false))
}

fn neighbor_labels(
    i: usize,
    row: &BTreeMap<usize, f64>,
    labels: &[usize],
    budget: &Budget,
) -> Result<BTreeMap<usize, f64>> {
    budget.charge(row.len().saturating_mul(64))?;
    let mut votes = BTreeMap::new();
    for (&j, &weight) in row {
        budget.tick(1)?;
        if j != i {
            *votes.entry(labels[j]).or_default() += weight;
        }
    }
    Ok(votes)
}

// The normalized matrix has total mass 1. After removing i, the part of
// delta Q/2 that varies by destination C is A(i,C) - gamma*k_i*mass(C).
// The diagonal entry of i is independent of C but contributes to k_i.
fn optimize(
    graph: &Matrix,
    gamma: f64,
    rounds: usize,
    budget: &Budget,
) -> Result<(Vec<usize>, usize, bool)> {
    let n = graph.len();
    budget.charge(n.saturating_mul(144))?;
    let mut labels: Vec<_> = (0..n).collect();
    let mut strength = Vec::with_capacity(n);
    for row in graph {
        budget.tick(row.len() + 1)?;
        strength.push(row.values().sum::<f64>());
    }
    let mut mass = strength.clone();
    let mut size = vec![1usize; n];
    let mut vacant = BTreeSet::new();
    for pass in 1..=rounds {
        let mut changed = false;
        for (i, row) in graph.iter().enumerate() {
            budget.tick(1)?;
            let k = strength[i];
            if k == 0.0 {
                continue;
            }
            let old = labels[i];
            size[old] -= 1;
            if size[old] == 0 {
                mass[old] = 0.0;
                vacant.insert(old);
            } else {
                mass[old] = (mass[old] - k).max(0.0);
            }
            let votes = neighbor_labels(i, row, &labels, budget)?;
            let mut best = old;
            let mut gain = votes.get(&old).copied().unwrap_or_default() - gamma * k * mass[old];
            let tolerance = 1e-12 * k;
            if gain < -tolerance
                && let Some(&empty) = vacant.first()
            {
                best = empty;
                gain = 0.0;
            }
            for (candidate, ties) in votes {
                budget.tick(1)?;
                let score = ties - gamma * k * mass[candidate];
                if score > gain + tolerance {
                    best = candidate;
                    gain = score;
                }
            }
            changed |= best != old;
            labels[i] = best;
            vacant.remove(&best);
            size[best] += 1;
            mass[best] += k;
        }
        if !changed {
            return Ok((labels, pass, true));
        }
    }
    Ok((labels, rounds, false))
}

fn compact(classes: &[usize]) -> (Vec<usize>, usize) {
    let mut rank = vec![usize::MAX; classes.len()];
    let mut count = 0;
    let mut result = Vec::with_capacity(classes.len());
    for &c in classes {
        if rank[c] == usize::MAX {
            rank[c] = count;
            count += 1;
        }
        result.push(rank[c]);
    }
    (result, count)
}

fn contract(graph: &Matrix, classes: &[usize], n: usize, budget: &Budget) -> Result<Matrix> {
    let mut next = vec![BTreeMap::new(); n];
    for (i, row) in graph.iter().enumerate() {
        for (&j, &weight) in row {
            budget.tick(1)?;
            add(&mut next, classes[i], classes[j], weight, budget)?;
        }
    }
    Ok(next)
}

fn modularity(
    graph: &Matrix,
    classes: &[usize],
    n: usize,
    gamma: f64,
    budget: &Budget,
) -> Result<f64> {
    let mut internal = 0.0;
    let mut mass = vec![0.0; n];
    for (i, row) in graph.iter().enumerate() {
        for (&j, &weight) in row {
            budget.tick(1)?;
            if classes[i] == classes[j] {
                internal += weight;
            }
            mass[classes[i]] += weight;
        }
    }
    Ok(internal - gamma * mass.iter().map(|m| m * m).sum::<f64>())
}
