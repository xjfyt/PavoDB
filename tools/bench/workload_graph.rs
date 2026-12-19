//! Shared deterministic fixture for resident imports and bounded legacy-file generation.
use pavodb_contracts::{Value, json};

pub const BATCH: u64 = 10_000;
const SEED: u64 = 42;

#[derive(Clone, Copy)]
pub struct Spec {
    pub nodes: u64,
    pub edges: u64,
    pub hub: u64,
    long_tail: bool,
}

impl Spec {
    pub fn parse(scale: &str, distribution: &str) -> Result<Self, &'static str> {
        let nodes = match scale {
            "small" => 10_000,
            "medium" => 100_000,
            "large" if usize::BITS >= 64 => 1_000_000,
            _ => return Err("expected small, medium or large (64-bit only)"),
        };
        let long_tail = match distribution {
            "uniform" => false,
            "long-tail" => true,
            _ => return Err("expected uniform or long-tail"),
        };
        Ok(Self {
            nodes,
            edges: 10 * nodes,
            hub: nodes / 10,
            long_tail,
        })
    }

    /// One-based edge number. Physical IDs of edges start after the nodes.
    pub fn endpoints(self, number: u64) -> (u64, u64) {
        let random_node = |lane| {
            let width = self.nodes - 102;
            let x = draw(2 * number + lane) % width;
            102 + if self.long_tail { x * x / width } else { x }
        };
        match number {
            // Two parallel edges, 99 more spokes, then a self-loop.
            1 => (1, 2),
            2..=101 => (1, number),
            102 => (1, 1),
            n if n <= self.hub => (1, random_node(0)),
            // Each dedicated middle node has exactly one outgoing edge.
            n if n <= self.hub + 100 => (n - self.hub + 1, random_node(1)),
            _ => (random_node(0), random_node(1)),
        }
    }

    pub fn describe(self) -> Value {
        json!({
            "generator":"splitmix64-spokes-v1", "seed":SEED,
            "nodes":self.nodes, "edges":self.edges, "batchSize":BATCH,
            "distribution":if self.long_tail {"long-tail"} else {"uniform"},
            "isolatedNode":self.nodes, "hubOutDegree":self.hub,
            "parallelEdges":[1,2], "selfLoop":102,
            "firstRandomEdge":self.endpoints(103), "lastEdge":self.endpoints(self.edges),
        })
    }
}

pub fn score(id: u64) -> u64 {
    1_000_000 + id
}

// Counter-based SplitMix64. Both executables can reproduce any edge in O(1).
fn draw(index: u64) -> u64 {
    let mut z = SEED.wrapping_add(index.wrapping_mul(0x9e3779b97f4a7c15));
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_fixtures_have_hub_paths_parallel_edges_loop_and_isolate() {
        assert_eq!(draw(1), 13679457532755275413);
        let mut low_rank = [0, 0];
        for (i, dist) in ["uniform", "long-tail"].into_iter().enumerate() {
            let spec = Spec::parse("small", dist).unwrap();
            let mut degree = vec![0; spec.nodes as usize + 1];
            for n in 1..=spec.edges {
                let (a, b) = spec.endpoints(n);
                assert!((1..spec.nodes).contains(&a) && (1..spec.nodes).contains(&b));
                degree[a as usize] += 1;
                if a >= 102 && a < spec.nodes / 10 {
                    low_rank[i] += 1;
                }
            }
            assert_eq!(degree[1], spec.hub);
            assert!(degree[2..=101].iter().all(|&n| n == 1));
            assert_eq!(spec.endpoints(1), spec.endpoints(2));
            assert_eq!(spec.endpoints(102), (1, 1));
        }
        assert!(low_rank[1] > 2 * low_rank[0]);
        assert!(Spec::parse("other", "uniform").is_err());
        assert!(Spec::parse("small", "other").is_err());
    }
}
