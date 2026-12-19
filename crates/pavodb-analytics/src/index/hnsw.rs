//! Hierarchical navigable small world graph. Each layer stores bounded outgoing
//! lists. A level-zero chain keeps every item reachable even after pruning.
use super::*;
use std::cmp::Ordering;
const M: usize = 8;
const LAYERS: usize = 9;
const CONSTRUCTION: usize = 48;

#[derive(Clone, Copy, PartialEq)]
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
    fn layer(
        &self,
        vectors: &[Vector],
        q: &[f64],
        start: usize,
        l: usize,
        ef: usize,
        budget: &Budget,
    ) -> Result<BTreeSet<Hit>> {
        let first = Hit(cosine(q, &vectors[start].values, budget)?, start);
        let mut seen = BTreeSet::from([start]);
        let mut queue = BTreeSet::from([first]);
        let mut best = queue.clone();
        while let Some(current) = queue.pop_first() {
            budget.tick(1)?;
            if best.len() == ef && best.last().is_some_and(|x| current > *x) {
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
                budget.charge(96)?;
                let h = Hit(cosine(q, &vectors[j].values, budget)?, j);
                if best.len() < ef || best.last().is_some_and(|x| h < *x) {
                    queue.insert(h);
                    best.insert(h);
                    if best.len() > ef {
                        best.pop_last();
                    }
                }
            }
        }
        Ok(best)
    }
    pub(super) fn build(vectors: &[Vector], budget: &Budget) -> Result<Self> {
        let mut out = Self::default();
        let mut rng = 0x85ebca6b_u32;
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
            for l in (0..height).rev() {
                let ef = if l < levels { CONSTRUCTION } else { 1 };
                let hits = out.layer(vectors, &v.values, cursor, l, ef, budget)?;
                cursor = hits.first().ok_or_else(corrupt)?.1;
                if l < levels {
                    edges[l] = hits.iter().take(M).map(|x| x.1).collect();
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
        let mut cursor = self.entry;
        for l in (1..self.links[cursor].len()).rev() {
            cursor = self
                .layer(vectors, q, cursor, l, 1, budget)?
                .first()
                .ok_or_else(corrupt)?
                .1;
        }
        Ok(self
            .layer(vectors, q, cursor, 0, ef, budget)?
            .into_iter()
            .map(|h| (vectors[h.1].doc, h.0))
            .collect())
    }
}
