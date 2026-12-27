//! All 64 series lengths for two seeded sources: 128 cases, 4,160 batches.
//! A small model chooses the expected outcome before either database sees the input.
use pavodb::{
    Budget, BulkEdge, BulkNode, Database, ImportBatch,
    ImportMode::Commit,
    ImportReport,
    ImportStatus::{Committed, Duplicate, Ready, Rejected},
    Output, Params, Result, json,
};

const SEED: u64 = 0x5041_564f_2026_1227;
const FEEDS: [&str; 2] = ["crm:甲", "erp:乙"];

#[derive(Clone, Debug)]
struct Input(u64, Vec<BulkNode<'static>>, Vec<BulkEdge<'static>>);

impl Input {
    fn view(&self) -> ImportBatch<'_> {
        ImportBatch {
            sequence: self.0,
            nodes: &self.1,
            edges: &self.2,
        }
    }

    fn commit(&self, db: &Database, feed: &str) -> Result<ImportReport> {
        db.import_batch(feed, self.0, &self.1, &self.2, Commit, &Budget::default())
    }
}

fn node(id: i64, score: i64) -> BulkNode<'static> {
    BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id)), ("score".into(), json!(score))]),
    }
}

fn unique(id: i64, code: &str) -> BulkNode<'static> {
    BulkNode {
        label: "U",
        properties: Params::from_iter([("id".into(), json!(id)), ("code".into(), json!(code))]),
    }
}

fn edge(a: i64, b: i64, weight: i64) -> BulkEdge<'static> {
    BulkEdge {
        label: "E",
        source: ("V", json!(a)),
        target: ("V", json!(b)),
        properties: Params::from_iter([("w".into(), json!(weight))]),
    }
}

fn seeded(history: &[Vec<Input>; 2]) -> Result<Database> {
    let db = Database::memory();
    for ddl in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64)",
        "CREATE NODE TABLE U(id INT64 PRIMARY KEY, code STRING, UNIQUE(code))",
        "CREATE REL TABLE E(FROM V TO V, w INT64)",
    ] {
        db.session().execute(ddl, Params::new())?;
    }
    for (feed, receipts) in FEEDS.into_iter().zip(history) {
        for input in receipts {
            let report = input.commit(&db, feed)?;
            assert_eq!((report.status, report.position), (Committed, input.0));
        }
    }
    Ok(db)
}

// The unfiltered node query also captures every receipt key and digest.
fn snapshot(db: &Database) -> Result<([u64; 2], Output, Output)> {
    let mut s = db.session();
    Ok((
        [db.import_position(FEEDS[0])?, db.import_position(FEEDS[1])?],
        s.execute("MATCH (v) RETURN v", Params::new())?,
        s.execute("MATCH (a:V)-[r:E]->(b:V) RETURN a,r,b", Params::new())?,
    ))
}

#[derive(Clone, Copy, Debug)]
enum Expected {
    Insert(usize),
    UpdatePair,
    UnchangedPair,
    Replay,
    InvalidBatch,
    UniqueConflict,
    InvalidRows(&'static [(&'static str, usize)]),
}
use Expected::*;

impl Expected {
    fn check(self, actual: &ImportReport, seed: u64, i: usize) {
        let (status, counts) = match self {
            Insert(n) => (Committed, [n, 0, 0]),
            UpdatePair => (Committed, [0, 2, 0]),
            UnchangedPair => (Committed, [0, 0, 2]),
            Replay => (Duplicate, [0; 3]),
            _ => (Rejected, [0; 3]),
        };
        let changes = [actual.inserted, actual.updated, actual.unchanged];
        assert_eq!(
            (actual.status, changes),
            (status, counts),
            "seed={seed:#x} i={i} {self:?}"
        );
        let errors = &actual.rejections;
        match self {
            InvalidBatch | UniqueConflict => {
                let stage = if matches!(self, UniqueConflict) {
                    "constraint"
                } else {
                    "import"
                };
                assert_eq!(errors.len(), 1);
                let err = &errors[0];
                assert_eq!(
                    (err.group, err.row, err.error.stage.as_str()),
                    ("batch", None, stage)
                );
            }
            InvalidRows(rows) => {
                assert_eq!(errors.len(), rows.len());
                for (err, &(group, row)) in errors.iter().zip(rows) {
                    assert_eq!((err.group, err.row), (group, Some(row)));
                }
            }
            _ => assert!(errors.is_empty()),
        }
    }
}

fn generate(
    mut state: u64,
    len: usize,
    initial: &[Input],
    other: &Input,
) -> Vec<(Expected, Input)> {
    let mut receipts = initial.to_vec();
    let mut series = Vec::with_capacity(len);
    while series.len() < len {
        // xorshift64 selects a short scenario. The last scenario may end at any batch.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let n = receipts.len() as u64 + 1;
        let id = 100 + series.len() as i64;
        let w = (state >> 32) as i64;
        let pair = |seq, value| Input(seq, vec![node(id, value)], vec![edge(1, id, value)]);
        let changed = || Input(n, vec![node(1, id)], vec![edge(1, 2, id)]);
        let missing = || Input(n, vec![], vec![edge(id, 1, w)]);
        let replay_index = ((state >> 8) % receipts.len() as u64) as usize;
        let replay = receipts[replay_index].clone();
        let mut add = |expected, input: Input| {
            if series.len() < len {
                if matches!(expected, Insert(_) | UpdatePair | UnchangedPair) {
                    assert_eq!(input.0, receipts.len() as u64 + 1);
                    receipts.push(input.clone());
                }
                series.push((expected, input));
            }
        };
        match state % 9 {
            0 => {
                add(InvalidBatch, Input(n, vec![], vec![]));
                add(InvalidBatch, Input(n + 1, vec![node(id, w)], vec![]));
                add(Insert(2), pair(n, w));
            }
            1 => {
                add(Replay, replay);
                add(InvalidBatch, other.clone()); // same sequence, different source's input
                add(UpdatePair, changed());
            }
            2 => {
                add(InvalidBatch, Input(0, vec![node(id, w)], vec![]));
                add(InvalidBatch, Input(u64::MAX, vec![node(id, w)], vec![]));
                add(UpdatePair, changed());
            }
            3 => {
                let with_code = |code: &str| {
                    Input(n, vec![node(id, w), unique(id, code)], vec![edge(id, 1, w)])
                };
                add(UniqueConflict, with_code("reserved"));
                add(InvalidRows(&[("edge", 1)]), missing()); // failed validation cannot leak the node
                add(Insert(3), with_code(&format!("code-{id}")));
            }
            4 => {
                add(Insert(2), pair(n, w));
                add(UpdatePair, pair(n + 1, w + 1));
                add(Replay, pair(n, w)); // receipt survives updates
                add(UnchangedPair, pair(n + 2, w + 1));
            }
            5 => {
                let mut bad = pair(n, w);
                bad.2.push(edge(id, -1, w));
                add(InvalidRows(&[("edge", 2)]), bad);
                add(InvalidRows(&[("edge", 1)]), missing());
                add(Insert(1), Input(n, vec![node(id, w)], vec![]));
                add(
                    Insert(2),
                    Input(n + 1, vec![], vec![edge(id, 1, w), edge(1, id, w)]),
                );
            }
            6 => {
                let repeated_nodes = vec![node(id, w), node(id, w + 1)];
                let repeated_edges = vec![edge(1, 2, w), edge(1, 2, w + 1)];
                add(
                    InvalidRows(&[("node", 2)]),
                    Input(n, repeated_nodes, vec![]),
                );
                add(
                    InvalidRows(&[("edge", 2)]),
                    Input(n, vec![], repeated_edges),
                );
                add(Insert(2), pair(n, w));
            }
            7 => {
                let mut bad = node(id, w);
                bad.properties.insert("id".into(), json!("bad-key"));
                let errors = InvalidRows(&[("node", 1), ("edge", 1), ("edge", 2)]);
                add(
                    errors,
                    Input(n, vec![bad], vec![edge(-1, 1, w), edge(1, -2, w)]),
                );
                add(UpdatePair, changed());
                add(Replay, changed());
            }
            _ => {
                add(Replay, initial[0].clone());
                add(Insert(2), pair(n, w));
                add(Replay, pair(n, w));
                add(InvalidBatch, changed()); // mismatched replay of a projected receipt
            }
        }
    }
    series
}

#[test]
fn cumulative_preview_matches_model_and_independent_commits() -> Result<()> {
    let history = [
        vec![Input(
            1,
            vec![node(1, 0), node(2, 0), unique(1, "reserved")],
            vec![edge(1, 2, 0)],
        )],
        vec![
            Input(1, vec![node(2, 1)], vec![edge(1, 2, 1)]),
            Input(2, vec![node(3, 1)], vec![edge(2, 3, 1)]),
        ],
    ];
    let original = seeded(&history)?;
    let pristine = snapshot(&original)?;
    assert_eq!(pristine.0, [1, 2]);
    for len in 1..=64 {
        for (index, feed) in FEEDS.into_iter().enumerate() {
            let seed = SEED ^ ((2 * len + index) as u64);
            let other = 1 - index;
            let inputs = generate(seed, len, &history[index], &history[other][0]);
            let views: Vec<_> = inputs.iter().map(|(_, input)| input.view()).collect();
            let reference = seeded(&history)?;
            assert_eq!(snapshot(&reference)?, pristine);
            let plan = original.preview_import_batches(feed, &views, &Budget::default())?;
            assert_eq!(plan.len(), len);
            assert_eq!(
                snapshot(&original)?,
                pristine,
                "preview changed seed={seed:#x}"
            );
            let initial = pristine.0[index];
            let mut cursor = initial;
            for (i, ((expected, input), predicted)) in inputs.iter().zip(&plan).enumerate() {
                let mut actual = input.commit(&reference, feed)?;
                expected.check(&actual, seed, i);
                assert_eq!(predicted.sequence, input.0);
                if actual.status == Committed {
                    assert_eq!(input.0, cursor + 1);
                    cursor += 1;
                    actual.status = Ready;
                }
                assert_eq!(reference.import_position(feed)?, cursor);
                assert_eq!(reference.import_position(FEEDS[other])?, pristine.0[other]);
                assert_eq!(actual.position, cursor);
                assert_eq!(predicted.projected_position, cursor, "seed={seed:#x} i={i}");
                // A preview keeps the original position. Compare all counts and ordered errors.
                actual.position = initial;
                assert_eq!(predicted.report, actual, "seed={seed:#x} i={i} {input:?}");
            }
        }
    }
    Ok(())
}
