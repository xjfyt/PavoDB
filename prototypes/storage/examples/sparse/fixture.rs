//! Deterministic full-width identities for both the read-only probe and the
//! smaller private-batch regression tests. All ordinals are zero-based.
use super::Store;
use pavodb_contracts::{Field, Graph, Records, Result, Schema, Value, json};
use std::path::Path;

const MAX_NODE: u64 = (1 << 22) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Singleton,
    Permuted,
    Rare,
    Spaced,
    Offset,
    Wide,
    WideSingleton,
    WideSpaced,
}

impl Shape {
    pub const ALL: [Self; 8] = [
        Self::Singleton,
        Self::Permuted,
        Self::Rare,
        Self::Spaced,
        Self::Offset,
        Self::Wide,
        Self::WideSingleton,
        Self::WideSpaced,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Singleton => "singleton",
            Self::Permuted => "permuted",
            Self::Rare => "rare",
            Self::Spaced => "spaced",
            Self::Offset => "offset",
            Self::Wide => "wide",
            Self::WideSingleton => "wide-singleton",
            Self::WideSpaced => "wide-spaced",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub shape: Shape,
    pub base: u64,
}

impl Spec {
    pub fn count(self) -> u64 {
        self.base + 5
    }

    fn node_id(self, i: u64) -> u64 {
        match self.shape {
            Shape::Wide if i >= self.base / 4 => MAX_NODE + (i - self.base / 4),
            // Both controls overflow the first packed key, but their IDs
            // remain contiguous relative to the endpoint cache's first ID.
            Shape::WideSingleton | Shape::WideSpaced => MAX_NODE + 1 + i,
            _ => i + 1,
        }
    }

    pub(super) fn primary_key(self, i: u64) -> u64 {
        if self.shape == Shape::Permuted && i < self.base {
            // Odd multiplication permutes residues modulo every allowed
            // power of two. Key 1 stays first, but key 2 is never second.
            1 + ((i * 413_911) & (self.base - 1))
        } else {
            self.node_id(i)
        }
    }

    pub fn node(self, i: u64) -> (u64, Value) {
        let id = self.node_id(i);
        (
            id,
            json!({"_id":id, "_label":"V", "id":self.primary_key(i)}),
        )
    }

    pub fn edge(self, i: u64) -> (u64, u64, u64) {
        let split = self.base / 4;
        // Alternate gaps of two and one. Even the largest ordinary input
        // fits a single 20-bit offset interval and ends exactly at u64::MAX.
        let normal = |i| {
            let end = self.count() - 1 - i;
            u64::MAX - (end + end / 2)
        };
        let id = if self.shape == Shape::Offset && i < split - 1 {
            // The last two IDs at the switch differ by one. Arrange for the
            // earlier offset to fill all 20 bits and the next to overflow.
            normal(split) - (1 << 20) + 2 * i
        } else {
            normal(i)
        };
        let (a, b) = match self.shape {
            Shape::Singleton | Shape::Permuted | Shape::WideSingleton => {
                (i, (i + 1) % self.count())
            }
            Shape::WideSpaced => {
                // Eight uses per active endpoint per full batch. Even the
                // five-edge tail repeats both endpoints in each direction.
                let groups = if i < self.base {
                    self.base.min(1 << 18) / 8
                } else {
                    2
                };
                (i % groups, (i + 1) % groups)
            }
            Shape::Rare => {
                let k = i - u64::from(i % 128 == 1);
                (k, (k + 1) % self.count())
            }
            Shape::Spaced | Shape::Offset | Shape::Wide => {
                let groups = self.base / 8;
                let wide = self.shape == Shape::Wide;
                let start = if wide && i >= split { split + 1 } else { 0 };
                let src = if wide && i == split - 1 {
                    split
                } else {
                    start + i % groups
                };
                (src, start + (i + 1) % groups)
            }
        };
        (id, self.node_id(a), self.node_id(b))
    }

    pub fn row(self, i: u64) -> (u64, Value) {
        let (id, a, b) = self.edge(i);
        (id, json!({"_id":id, "_label":"E", "_src":a, "_dst":b}))
    }

    pub fn create(self, path: &Path) -> Result<()> {
        let mut tx = Store::create_new(path)?.begin()?;
        let g = tx.graph();
        g.create_table(
            Schema {
                name: "V".into(),
                fields: vec![Field {
                    name: "id".into(),
                    ty: "INT64".into(),
                }],
                primary_key: Some("id".into()),
                endpoints: vec![],
                constraints: Default::default(),
            },
            false,
        )?;
        g.create_table(
            Schema {
                name: "E".into(),
                fields: vec![],
                primary_key: None,
                endpoints: vec![("V".into(), "V".into())],
                constraints: Default::default(),
            },
            false,
        )?;
        *g = Graph::from_records(
            g.epoch,
            u64::MAX,
            std::mem::take(&mut g.tables),
            Records::try_from_ordered((0..self.count()).map(|i| Ok(self.node(i))))?,
            Records::try_from_ordered((0..self.count()).map(|i| Ok(self.row(i))))?,
        )?;
        tx.commit()
    }
}
