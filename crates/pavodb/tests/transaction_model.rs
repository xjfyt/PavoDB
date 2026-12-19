//! Compare file-backed transactions with an independent, business-key multigraph.
use pavodb::{Database, Params, Result, Session, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("pavodb-{name}-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("graph.pavo"));
        let _ = std::fs::remove_dir(&self.0);
    }
}

// Fixed-width arithmetic keeps operation order identical on all platforms.
struct Rng(u32);

impl Rng {
    fn pick(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % n
    }
}

fn exec(s: &mut Session, text: &str, params: Value) -> Result<Vec<Vec<Value>>> {
    let Value::Object(params) = params else {
        panic!("expected named parameters for {text}");
    };
    s.execute(text, params).map(|out| out.rows)
}

#[derive(Clone)]
struct Model {
    tables: BTreeSet<String>,
    nodes: BTreeMap<usize, Option<usize>>,
    // Each test-assigned tag identifies a distinct relationship, including parallel ones.
    edges: BTreeMap<usize, (usize, usize, usize)>,
}

impl Model {
    fn seed(db: &Database) -> Result<Self> {
        let mut s = db.session();
        s.begin(false)?;
        s.execute(
            "CREATE NODE TABLE V(id INT64 PRIMARY KEY, rev INT64)",
            Params::new(),
        )?;
        s.execute(
            "CREATE REL TABLE E(FROM V TO V, tag INT64, rev INT64)",
            Params::new(),
        )?;
        s.execute(
            "UNWIND [0,1,2,3] AS k CREATE (:V {id:k,rev:0})",
            Params::new(),
        )?;
        let mut model = Self {
            tables: BTreeSet::from(["V".to_string(), "E".to_string()]),
            nodes: (0..4).map(|k| (k, Some(0))).collect(),
            edges: BTreeMap::new(),
        };
        for (tag, (a, b)) in [(0, 0), (0, 1), (0, 1), (1, 0), (2, 2), (2, 3)]
            .into_iter()
            .enumerate()
        {
            model.link(&mut s, tag, a, b)?;
        }
        s.commit()?;
        Ok(model)
    }

    fn link(&mut self, s: &mut Session, tag: usize, a: usize, b: usize) -> Result<()> {
        exec(
            s,
            "MATCH (a:V {id:$a}), (b:V {id:$b}) CREATE (a)-[:E {tag:$tag,rev:0}]->(b)",
            json!({"a":a,"b":b,"tag":tag}),
        )?;
        assert!(self.edges.insert(tag, (a, b, 0)).is_none());
        Ok(())
    }

    fn detach(&mut self, s: &mut Session, id: usize) -> Result<()> {
        exec(s, "MATCH (v:V {id:$id}) DETACH DELETE v", json!({"id":id}))?;
        self.nodes.remove(&id);
        self.edges.retain(|_, (a, b, _)| *a != id && *b != id);
        Ok(())
    }

    fn check(&self, s: &mut Session) -> Result<()> {
        let tables = s
            .execute("CALL show_tables() RETURN *", Params::new())?
            .rows;
        let names: BTreeSet<_> = tables
            .iter()
            .map(|row| row[1].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(self.tables, names);
        let nodes: Vec<_> = self
            .nodes
            .iter()
            .map(|(k, v)| vec![json!(k), json!(v)])
            .collect();
        assert_eq!(
            s.execute("MATCH (v:V) RETURN v.id,v.rev ORDER BY v.id", Params::new())?
                .rows,
            nodes
        );
        // Include absent and deleted keys so stale primary entries cannot hide in a full scan.
        let ids: Vec<_> = (0..16).collect();
        assert_eq!(
            exec(
                s,
                "UNWIND $ids AS k MATCH (v:V {id:k}) RETURN v.id,v.rev ORDER BY v.id",
                json!({"ids":ids})
            )?,
            nodes
        );
        let edges: Vec<_> = self
            .edges
            .iter()
            .map(|(tag, (a, b, rev))| vec![json!(tag), json!(a), json!(b), json!(rev)])
            .collect();
        for pattern in ["(a:V)-[r:E]->(b:V)", "(b:V)<-[r:E]-(a:V)"] {
            let query = format!("MATCH {pattern} RETURN r.tag,a.id,b.id,r.rev ORDER BY r.tag");
            assert_eq!(s.execute(&query, Params::new())?.rows, edges, "{pattern}");
        }
        Ok(())
    }

    fn mutate(&mut self, s: &mut Session, rng: &mut Rng, batch: usize) -> Result<()> {
        let table = format!("Scratch{batch}x{}", rng.pick(4096));
        s.execute(
            &format!("CREATE NODE TABLE {table}(id INT64 PRIMARY KEY)"),
            Params::new(),
        )?;
        self.tables.insert(table);
        let mut ops = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        for i in (1..ops.len()).rev() {
            ops.swap(i, rng.pick(i + 1));
        }
        for op in ops {
            let key = *self.nodes.keys().nth(rng.pick(self.nodes.len())).unwrap();
            let rev = 100 * batch + op;
            match op {
                0 | 1 => {
                    let id = 2 + rng.pick(14);
                    exec(
                        s,
                        "MERGE (v:V {id:$id}) SET v.rev=$rev",
                        json!({"id":id,"rev":rev}),
                    )?;
                    self.nodes.insert(id, Some(rev));
                }
                2 => {
                    exec(s, "MATCH (v:V {id:$id}) REMOVE v.rev", json!({"id":key}))?;
                    self.nodes.insert(key, None);
                }
                3 => {
                    // Reuse a key only after detaching every incoming/outgoing edge and loop.
                    let id = 2 + rng.pick(14);
                    self.detach(s, id)?;
                    exec(
                        s,
                        "CREATE (:V {id:$id,rev:$rev})",
                        json!({"id":id,"rev":rev}),
                    )?;
                    self.nodes.insert(id, Some(rev));
                }
                4 => {
                    if let Some((&id, _)) = self.nodes.range(2..).next() {
                        self.detach(s, id)?;
                    }
                }
                5..=7 => {
                    let to = if op == 5 {
                        key
                    } else {
                        *self.nodes.keys().nth(rng.pick(self.nodes.len())).unwrap()
                    };
                    self.link(s, rev, key, to)?;
                }
                _ if !self.edges.is_empty() => {
                    let tag = *self.edges.keys().nth(rng.pick(self.edges.len())).unwrap();
                    if op == 8 {
                        exec(
                            s,
                            "MATCH ()-[r:E {tag:$tag}]->() DELETE r",
                            json!({"tag":tag}),
                        )?;
                        self.edges.remove(&tag);
                    } else {
                        exec(
                            s,
                            "MATCH ()-[r:E {tag:$tag}]->() SET r.rev=$rev",
                            json!({"tag":tag,"rev":rev}),
                        )?;
                        self.edges.get_mut(&tag).unwrap().2 = rev;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[test]
fn committed_multigraph_matches_model_after_failures_and_reopens() -> Result<()> {
    let dir = TempDir::new("model");
    let path = dir.0.join("graph.pavo");
    let mut model = Model::seed(&Database::open(&path)?)?;
    let mut rng = Rng(0xbadc0ded);
    for batch in 1..=12 {
        let db = Database::open(&path)?;
        let mut reader = db.session();
        reader.begin(true)?;
        model.check(&mut reader)?;
        let mut writer = db.session();
        writer.begin(false)?;
        let mut pending = model.clone();
        pending.mutate(&mut writer, &mut rng, batch)?;
        pending.check(&mut writer)?;
        model.check(&mut db.session())?;
        let committed = match batch % 6 {
            2 => {
                // The statement creates a fresh node before failing on the reserved key.
                let err = writer
                    .execute("CREATE (:V {id:99}), (:V {id:0})", Params::new())
                    .unwrap_err();
                assert_eq!(err.stage, "constraint");
                assert_eq!(writer.commit().unwrap_err().stage, "transaction");
                writer.rollback()?;
                false
            }
            4 => {
                writer.rollback()?;
                false
            }
            5 => {
                drop(writer);
                false
            }
            _ => {
                writer.commit()?;
                true
            }
        };
        // A leaked writer lease could go unnoticed after closing the file.
        let mut probe = db.session();
        probe.begin(false)?;
        probe.rollback()?;
        model.check(&mut reader)?;
        reader.commit()?;
        if committed {
            model = pending;
        }
        model.check(&mut reader)?;
    }
    let db = Database::open_read_only(&path)?;
    model.check(&mut db.session())
}

#[test]
fn concurrent_readers_cross_the_same_commit_boundary() -> Result<()> {
    let dir = TempDir::new("readers");
    let path = dir.0.join("graph.pavo");
    let db = Database::open(&path)?;
    let before = Model::seed(&db)?;
    let mut after = before.clone();
    let mut writer = db.session();
    writer.begin(false)?;
    after.mutate(&mut writer, &mut Rng(0x31415926), 1)?;
    after.check(&mut writer)?;
    // One pair of channels per reader. Failure closes the channel instead of
    // leaving other threads stuck at a barrier. No wall-clock synchronization.
    std::thread::scope(|scope| -> Result<()> {
        let mut readers = Vec::new();
        for _ in 0..3 {
            let (pin, ready) = mpsc::channel();
            let (release, published) = mpsc::channel();
            let (old, new) = (&before, &after);
            let mut s = db.session();
            let handle = scope.spawn(move || -> Result<()> {
                assert_eq!(s.begin(false).unwrap_err().stage, "transaction");
                s.begin(true)?;
                old.check(&mut s)?;
                pin.send(()).unwrap();
                published.recv().unwrap();
                old.check(&mut s)?;
                s.commit()?;
                new.check(&mut s)
            });
            readers.push((handle, ready, release));
        }
        for (_, ready, _) in &readers {
            ready.recv().unwrap();
        }
        writer.commit()?;
        for (_, _, release) in &readers {
            release.send(()).unwrap();
        }
        for (handle, _, _) in readers {
            handle.join().unwrap()?;
        }
        Ok(())
    })?;
    drop(writer);
    drop(db);
    after.check(&mut Database::open_read_only(&path)?.session())
}
