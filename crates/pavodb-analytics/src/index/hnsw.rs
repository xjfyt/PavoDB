//! Hierarchical navigable small world graph. Each layer stores bounded outgoing
//! lists. A level-zero chain keeps every item reachable even after pruning.
use super::*;
use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, HashSet},
};
const M: usize = 8;
const LAYERS: usize = 9;
const CONSTRUCTION: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Hit(f64, usize);
impl Eq for Hit {}
impl PartialOrd for Hit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Hit {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .0
            .partial_cmp(&self.0)
            .expect("finite unit vectors")
            .then(self.1.cmp(&other.1))
    }
}
fn cosine(a: &[f64], b: &[f64], budget: &Budget) -> Result<f64> {
    budget.tick(1 + a.len() / 16)?;
    Ok(a.iter()
        .zip(b)
        .map(|(x, y)| x * y)
        .sum::<f64>()
        .clamp(-1., 1.))
}

// Construction visits many layers of growing prefixes of the same vector
// array. Keep one generation mark per linked item, covered by the existing
// per-node build charge. A single query must not allocate for the whole graph.
enum Visits {
    Build { marks: Vec<u32>, generation: u32 },
    // Membership only. Pending hits and neighbors determine traversal order.
    Query(HashSet<usize>),
}

impl Visits {
    fn reset(&mut self, linked: usize) {
        match self {
            Self::Build { marks, generation } => {
                marks.resize(linked, 0);
                if *generation == u32::MAX {
                    marks.fill(0);
                    *generation = 0;
                }
                *generation += 1;
            }
            Self::Query(seen) => seen.clear(),
        }
    }

    fn insert(&mut self, id: usize) -> bool {
        match self {
            Self::Build { marks, generation } => {
                std::mem::replace(&mut marks[id], *generation) != *generation
            }
            Self::Query(seen) => seen.insert(id),
        }
    }
}

// Keep heap capacity across layers, and during construction across all
// insertions. Nothing here is persisted in the finished index.
#[derive(Default)]
struct Frontier {
    pending: BinaryHeap<Reverse<Hit>>,
    hits: Vec<Hit>,
}

struct Walk<'a> {
    vectors: &'a [Vector],
    query: &'a [f64],
    budget: &'a Budget,
    // Only construction prunes the final output below the search width.
    retain: usize,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Layers {
    links: Vec<Vec<Vec<usize>>>,
    entry: usize,
}
impl Layers {
    pub(super) fn validate(&self, n: usize) -> Result<()> {
        let levels = self.links.get(self.entry).map_or(0, Vec::len);
        if self.links.len() != n || levels > LAYERS || (n > 0 && levels == 0) {
            return Err(corrupt());
        }
        for (id, layer) in self.links.iter().enumerate() {
            if layer.is_empty() || layer.len() > levels {
                return Err(corrupt());
            }
            for (l, list) in layer.iter().enumerate() {
                if list.len() > M
                    || list
                        .iter()
                        .any(|&i| i == id || self.links.get(i).is_none_or(|v| v.len() <= l))
                {
                    return Err(corrupt());
                }
            }
        }
        Ok(())
    }
    fn layer<'a>(
        &self,
        walk: &Walk<'_>,
        start: usize,
        l: usize,
        ef: usize,
        seen: &mut Visits,
        scratch: &'a mut Frontier,
    ) -> Result<&'a [Hit]> {
        let hit = |id: usize| -> Result<Hit> {
            let score = cosine(walk.query, &walk.vectors[id].values, walk.budget)?;
            Ok(Hit(score, id))
        };
        let first = hit(start)?;
        seen.reset(self.links.len());
        seen.insert(start);
        // A node enters each heap at most once. Pop the strongest candidate
        // first while retaining the weakest accepted hit at the best-heap top.
        let queue = &mut scratch.pending;
        queue.clear();
        queue.push(Reverse(first));
        scratch.hits.clear();
        let mut best = BinaryHeap::from(std::mem::take(&mut scratch.hits));
        best.push(first);
        while let Some(Reverse(current)) = queue.pop() {
            walk.budget.tick(1)?;
            if best.len() == ef && best.peek().is_some_and(|x| current > *x) {
                break;
            }
            let i = current.1;
            let chain = [i.wrapping_sub(1), i + 1]
                .into_iter()
                .filter(|&x| l == 0 && x < self.links.len());
            for j in self.links[i][l].iter().copied().chain(chain) {
                if !seen.insert(j) {
                    continue;
                }
                walk.budget.charge(96)?;
                let h = hit(j)?;
                if best.len() < ef {
                    queue.push(Reverse(h));
                    best.push(h);
                } else if let Some(mut weakest) = best.peek_mut()
                    && h < *weakest
                {
                    queue.push(Reverse(h));
                    *weakest = h;
                }
            }
        }
        // Finish the whole ef-wide walk before selecting construction edges.
        scratch.hits = best.into_vec();
        top_k(&mut scratch.hits, walk.retain, Hit::cmp);
        Ok(&scratch.hits)
    }
    pub(super) fn build(vectors: &[Vector], budget: &Budget) -> Result<Self> {
        let mut out = Self::default();
        let mut rng = 0x85ebca6b_u32;
        let mut seen = Visits::Build {
            marks: Vec::new(),
            generation: 0,
        };
        let mut scratch = Frontier::default();
        for (i, v) in vectors.iter().enumerate() {
            // Fixed seed and physical order make builds reproducible.
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let levels = (1 + rng.trailing_zeros() as usize / 3).min(LAYERS);
            budget.charge(levels * 128)?;
            let mut edges = vec![vec![]; levels];
            let mut cursor = out.entry;
            let height = out.links.get(cursor).map_or(0, Vec::len);
            let walk = Walk {
                vectors,
                query: &v.values,
                budget,
                retain: M,
            };
            for l in (0..height).rev() {
                let ef = if l < levels { CONSTRUCTION } else { 1 };
                let hits = out.layer(&walk, cursor, l, ef, &mut seen, &mut scratch)?;
                cursor = hits.first().ok_or_else(corrupt)?.1;
                if l < levels {
                    edges[l] = hits.iter().map(|x| x.1).collect();
                }
            }
            // Link only after all searches: the new node isn't traversable yet.
            for (l, neighbors) in edges.iter().enumerate() {
                for &j in neighbors {
                    let list = &mut out.links[j][l];
                    list.push(i);
                    if list.len() > M {
                        let mut worst = Hit(f64::INFINITY, 0);
                        for &other in list.iter() {
                            worst = worst.max(Hit(
                                cosine(&vectors[j].values, &vectors[other].values, budget)?,
                                other,
                            ));
                        }
                        list.retain(|&x| x != worst.1);
                    }
                }
            }
            out.links.push(edges);
            if levels > height {
                out.entry = i
            }
        }
        Ok(out)
    }
    pub(super) fn search(
        &self,
        vectors: &[Vector],
        q: &[f64],
        ef: usize,
        budget: &Budget,
    ) -> Result<Vec<(usize, f64)>> {
        if vectors.is_empty() {
            return Ok(vec![]);
        }
        let mut seen = Visits::Query(HashSet::new());
        let mut scratch = Frontier::default();
        let walk = Walk {
            vectors,
            query: q,
            budget,
            retain: ef,
        };
        let mut cursor = self.entry;
        for l in (1..self.links[cursor].len()).rev() {
            cursor = self
                .layer(&walk, cursor, l, 1, &mut seen, &mut scratch)?
                .first()
                .ok_or_else(corrupt)?
                .1;
        }
        Ok(self
            .layer(&walk, cursor, 0, ef, &mut seen, &mut scratch)?
            .iter()
            .map(|h| (vectors[h.1].doc, h.0))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Independent ordered-set walk over the bottom layer, including the
    // implicit chain. Each score here costs one step (two dimensions).
    fn reference(layers: &Layers, walk: &Walk<'_>, ef: usize) -> (Vec<Hit>, usize, usize) {
        let score = |j: usize| {
            let v = &walk.vectors[j].values;
            Hit(v[0] * walk.query[0] + v[1] * walk.query[1], j)
        };
        let mut seen = BTreeSet::from([0]);
        let mut pending = BTreeSet::from([score(0)]);
        let mut best = pending.clone();
        let mut pops = 0;
        while let Some(current) = pending.pop_first() {
            pops += 1;
            if best.len() == ef && current > *best.last().unwrap() {
                break;
            }
            let id = current.1;
            for j in layers.links[id][0]
                .iter()
                .copied()
                .chain([id.wrapping_sub(1), id + 1])
            {
                if j < walk.vectors.len() && seen.insert(j) {
                    let hit = score(j);
                    if best.len() < ef || hit < *best.last().unwrap() {
                        pending.insert(hit);
                        best.insert(hit);
                        if best.len() > ef {
                            best.pop_last();
                        }
                    }
                }
            }
        }
        let steps = pops + seen.len();
        (best.into_iter().collect(), steps, 96 * (seen.len() - 1))
    }

    #[test]
    fn heap_order_and_budget_match_ordered_frontier_including_ties() -> Result<()> {
        let vectors: Vec<_> = (0..80)
            .map(|doc| Vector {
                doc,
                values: match doc % 4 {
                    0 => vec![0., 1.],
                    1 => vec![-1., 0.],
                    2 => vec![1., 0.],
                    _ => vec![0., -1.],
                },
            })
            .collect();
        let layers = Layers::build(&vectors, &Budget::default())?;
        let mut build = Visits::Build {
            marks: vec![1; vectors.len()],
            generation: u32::MAX - 1,
        };
        let mut query = Visits::Query(HashSet::new());
        let mut scratch = Frontier::default();
        for ef in [1, 3, 7, 19, 48, 80, 96] {
            let walk = Walk {
                vectors: &vectors,
                query: &[1., 0.],
                budget: &Budget::default(),
                retain: ef,
            };
            let (expected, steps, bytes) = reference(&layers, &walk, ef);
            for retain in [1, M, ef] {
                let (b, usage) = Budget::new(steps, bytes).metered();
                let bounded = Walk {
                    budget: &b,
                    retain,
                    ..walk
                };
                assert_eq!(
                    layers.layer(&bounded, 0, 0, ef, &mut build, &mut scratch)?,
                    &expected[..retain.min(expected.len())]
                );
                assert_eq!(usage.used(), (steps, bytes));
            }
            for seen in [&mut build, &mut query] {
                for (ticks, size) in [(steps, bytes), (steps - 1, bytes), (steps, bytes - 1)] {
                    let b = Budget::new(ticks, size);
                    let limited = Walk { budget: &b, ..walk };
                    let hits = layers.layer(&limited, 0, 0, ef, seen, &mut scratch);
                    if (ticks, size) == (steps, bytes) {
                        assert_eq!(hits?, expected);
                    } else {
                        assert_eq!(hits.unwrap_err().stage, "budget");
                    }
                }
            }
        }
        Ok(())
    }
}
