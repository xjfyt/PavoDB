//! Linux-only fault drill. Run inside a fresh, private 24 MiB tmpfs as
//! documented in docs/10-developer-api/02-resumable-import.md.
use pavodb::{
    BulkEdge, BulkNode, Database, ImportMode::Commit, ImportReport, ImportStatus::*, Params, json,
};
use pavodb_knowledge::*;
use std::{fs, io::Write};

fn require_private_fixture() {
    let cwd = std::env::current_dir().unwrap();
    assert!(fs::read_dir(&cwd).unwrap().next().is_none());
    let mounts =
        fs::read_to_string("/proc/self/mountinfo").expect("requires Linux mount namespace");
    assert!(
        mounts.lines().any(|line| {
            line.split_ascii_whitespace().nth(4) == cwd.to_str()
                && line.contains(" - tmpfs pavo-import-enospc ")
                && line.split(',').any(|flag| flag == "size=24576k")
        }),
        "requires an empty 24 MiB pavo-import-enospc tmpfs"
    );
}

fn exhaust(attempt: impl FnOnce() -> Result<ImportReport>) {
    let mut filler = fs::File::create_new("padding").unwrap();
    for _ in 0..=6144 {
        if let Err(e) = filler.write_all(&[0; 4096]) {
            assert_eq!(e.raw_os_error(), Some(28));
            let result = attempt();
            drop(filler);
            fs::remove_file("padding").unwrap();
            let error = result.unwrap_err();
            assert_eq!(error.stage, "storage");
            assert!(error.message.contains("os error 28"), "{error}");
            println!("ENOSPC: {error}");
            return;
        }
    }
    panic!("capacity guard did not trigger");
}
fn graph_batch(db: &Database, n: u64) -> Result<ImportReport> {
    let text = "G".repeat(96 * 1024);
    let nodes: Vec<_> = (0..16)
        .map(|i| BulkNode {
            label: "V",
            properties: Params::from_iter([
                ("id".into(), json!(n * 16 + i)),
                ("body".into(), json!(text)),
            ]),
        })
        .collect();
    let rel = BulkEdge {
        label: "E",
        source: ("V", json!(n * 16)),
        target: ("V", json!(n * 16 + 1)),
        properties: Params::new(),
    };
    db.import_batch("test", n, &nodes, &[rel], Commit, &Budget::default())
}
fn verify_graph(db: &Database, n: u64) -> Result<()> {
    assert_eq!(db.import_position("test")?, n);
    let mut s = db.session();
    assert_eq!(
        s.execute("MATCH (v:V) RETURN count(*)", Params::new())?
            .rows,
        [vec![json!(n * 16)]]
    );
    let edges = s.execute(
        "MATCH (a:V)-[e:E]->(b:V) RETURN a.id AS k,b.id ORDER BY k",
        Params::new(),
    )?;
    assert_eq!(
        edges.rows,
        (1..=n)
            .map(|i| vec![json!(i * 16), json!(i * 16 + 1)])
            .collect::<Vec<_>>()
    );
    Ok(())
}
fn journal_batch(k: &mut Knowledge, n: u64) -> Result<ImportReport> {
    let mut event = Batch::new("version", n as i64);
    event.revisions.push(Revision {
        origin: Origin {
            dataset: "test".into(),
            system: "crm".into(),
            document: "A".into(),
        },
        revision: n,
        body: Some(Document {
            text: "K".repeat(1536 * 1024),
            ..Document::default()
        }),
    });
    let origin = Origin {
        dataset: "test".into(),
        system: "crm".into(),
        document: "notice".into(),
    };
    if n == 1 {
        event.revisions.push(Revision {
            origin: origin.clone(),
            revision: 1,
            body: Some(Document {
                text: "certificate".into(),
                ..Document::default()
            }),
        });
    }
    event.access.push(Access {
        origin,
        revision: n,
        audience: if n == 2 {
            Audience::Only(Default::default())
        } else {
            Audience::Public
        },
    });
    k.import_batch("test", n, event, Commit, &Budget::default())
}
fn main() -> Result<()> {
    require_private_fixture();
    {
        let mut s = Database::create_new("graph")?.session();
        s.execute(
            "CREATE NODE TABLE V(id INT64 PRIMARY KEY,body STRING)",
            Params::new(),
        )?;
        s.execute("CREATE REL TABLE E(FROM V TO V)", Params::new())?;
    }
    for n in 1..=3 {
        let db = Database::open_existing("graph")?;
        exhaust(|| graph_batch(&db, n));
        drop(db);
        let db = Database::open_existing("graph")?;
        verify_graph(&db, n - 1)?;
        assert_eq!(graph_batch(&db, n)?.status, Committed);
        drop(db);
        let db = Database::open_existing("graph")?;
        assert_eq!(graph_batch(&db, n)?.status, Duplicate);
        verify_graph(&db, n)?;
        println!("graph batch {n} recovered");
    }
    fs::remove_file("graph").unwrap();
    let b = &Budget::default();
    let mut head = Knowledge::create_new("knowledge", "test")?.head().clone();
    for n in 1..=3 {
        let mut k = Knowledge::open_existing("knowledge", b)?;
        let scope = SearchScope {
            view: View {
                principal: "reader".into(),
                known_at: 3,
                valid_at: 3,
            },
            rules: RuleSet::rdfs(),
            model: "fixture".into(),
        };
        let mut refresh = RefreshIndex::new(&k, scope.clone())?;
        let query = Search {
            query: Some("certificate".into()),
            top_k: 1,
            ..Default::default()
        };
        let index = k.build_index(&scope.view, &scope.rules, b)?;
        let count = index
            .search_exact(&k, &scope.view, &scope.rules, &query, b)?
            .len();
        assert_eq!(count, usize::from(n == 2));
        let mut replica = Knowledge::memory("test")?;
        replica.catch_up(&k, 10, b)?;
        if n == 2 {
            // Publish while both owners still agree on the public notice.
            for _ in 0..4 {
                refresh.advance(&replica, None, 1, b)?;
            }
            assert_eq!(refresh.search_exact(&replica, &scope, &query, b)?.len(), 1);
        }
        exhaust(|| journal_batch(&mut k, n));
        assert!(k.checked_head().is_err());
        assert!(k.require_head(&head).is_err());
        assert!(k.changes(&head, 1).is_err());
        assert!(k.import_position("test").is_err());
        assert!(k.evidence(&scope.view, b).is_err());
        assert!(
            index
                .search_exact(&k, &scope.view, &scope.rules, &query, b)
                .is_err()
        );
        assert!(refresh.status(Some(&k), None).is_err());
        assert!(refresh.status(Some(&replica), Some(&k)).is_err());
        if n == 2 {
            // A trusted source has committed the revocation. The failed local
            // copy must not prevent the cache from retaining that newer cursor.
            let mut authority = Knowledge::memory("test")?;
            authority.catch_up(&replica, 10, b)?;
            assert_eq!(journal_batch(&mut authority, n)?.status, Committed);
            assert_eq!(
                refresh
                    .status(Some(&authority), Some(&k))
                    .unwrap_err()
                    .stage,
                "storage"
            );
            assert_eq!(
                refresh
                    .search_exact(&replica, &scope, &query, b)
                    .unwrap_err()
                    .stage,
                "gap"
            );
            assert_eq!(
                refresh
                    .search_exact(&authority, &scope, &query, b)
                    .unwrap_err()
                    .stage,
                "stale"
            );
            for _ in 0..4 {
                refresh.advance(&authority, None, 1, b)?;
            }
            assert!(
                refresh
                    .search_exact(&authority, &scope, &query, b)?
                    .is_empty()
            );
            println!("revocation retained across sealed replica");
        }
        if n > 1 {
            assert!(journal_batch(&mut k, n - 1).is_err());
        }
        drop(k);
        let mut k = Knowledge::open_existing("knowledge", b)?;
        assert_eq!(k.import_position("test")?, n - 1);
        assert_eq!(k.head(), &head);
        assert_eq!(journal_batch(&mut k, n)?.status, Committed);
        head = k.head().clone();
        drop(k);
        let mut k = Knowledge::open_existing("knowledge", b)?;
        assert_eq!(journal_batch(&mut k, n)?.status, Duplicate);
        assert_eq!(k.import_position("test")?, n);
        assert_eq!(k.head(), &head);
        println!("journal batch {n} recovered");
    }
    fs::remove_file("knowledge").unwrap();
    Ok(())
}
