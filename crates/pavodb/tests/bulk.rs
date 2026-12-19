use pavodb::{
    Budget, BulkEdge, BulkIds, BulkNode, Database, Error, Params, Result, Session, Value, json,
};

fn schema(s: &mut Session) -> Result<()> {
    for ddl in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING)",
        "CREATE NODE TABLE W(code STRING PRIMARY KEY)",
        "CREATE REL TABLE E(FROM V TO V, FROM V TO W, cost DOUBLE)",
    ] {
        s.execute(ddl, Params::new())?;
    }
    Ok(())
}

fn node(id: i64) -> BulkNode<'static> {
    BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id))]),
    }
}

fn edge(from: i64, to: i64) -> BulkEdge<'static> {
    BulkEdge {
        label: "E",
        source: ("V", json!(from)),
        target: ("V", json!(to)),
        properties: Params::from_iter([("cost".into(), json!(3))]),
    }
}

fn rows(s: &mut Session, query: &str) -> Result<Value> {
    Ok(json!(s.execute(query, Params::new())?.rows))
}

const NODES: &str = "MATCH (v:V) RETURN v.id ORDER BY v.id";
const EDGES: &str = "MATCH (a:V)-[e:E]->(b:V) RETURN a.id, b.id";

#[test]
fn mixed_tables_use_typed_keys_and_return_ids_in_input_order() -> Result<()> {
    let mut s = Database::memory().session();
    schema(&mut s)?;
    let other = BulkNode {
        label: "W",
        properties: Params::from_iter([("code".into(), json!("10"))]),
    };
    let link = BulkEdge {
        target: ("W", json!("10")),
        ..edge(20, 10)
    };
    let ids = s.bulk_insert(
        [node(20), other, node(10)],
        [link, edge(10, 20)],
        &Budget::default(),
    )?;
    assert_eq!((ids.nodes.len(), ids.edges.len()), (3, 2));
    assert_eq!(
        rows(
            &mut s,
            "MATCH (a:V)-[e:E]->(b:W) RETURN id(a), id(e), id(b), a.id, b.code, e.cost, a.name"
        )?,
        json!([[
            ids.nodes[0],
            ids.edges[0],
            ids.nodes[1],
            20,
            "10",
            3.0,
            null
        ]])
    );
    assert_eq!(
        rows(
            &mut s,
            "MATCH (a:V)-[e:E]->(b:V) RETURN id(a), id(e), id(b), a.id, b.id"
        )?,
        json!([[ids.nodes[2], ids.edges[1], ids.nodes[0], 10, 20]])
    );
    let wrong_type = BulkEdge {
        target: ("V", json!("10")),
        ..edge(20, 10)
    };
    assert_eq!(
        s.bulk_insert([], [wrong_type], &Budget::default())
            .unwrap_err()
            .stage,
        "constraint"
    );
    Ok(())
}

#[test]
fn single_writer_reads_cypher_and_bulk_writes_until_commit() -> Result<()> {
    let db = Database::memory();
    let (mut s, mut reader) = (db.session(), db.session());
    let budget = Budget::default();
    schema(&mut s)?;
    reader.begin(true)?;
    s.begin(false)?;
    s.execute("CREATE (:V {id:11})", Params::new())?;
    s.bulk_insert([node(22)], [], &budget)?;
    s.bulk_insert([], [edge(22, 11)], &budget)?;
    assert_eq!(rows(&mut s, EDGES)?, json!([[22, 11]]));
    assert_eq!(rows(&mut db.session(), NODES)?, json!([]));
    assert_eq!(
        db.session()
            .bulk_insert([node(3)], [], &budget)
            .unwrap_err()
            .stage,
        "transaction"
    );
    s.commit()?;
    assert_eq!(rows(&mut reader, EDGES)?, json!([]));
    reader.commit()?;
    assert_eq!(rows(&mut reader, EDGES)?, json!([[22, 11]]));
    Ok(())
}

#[test]
fn validation_errors_abort_the_whole_batch_and_poison_explicit_transactions() -> Result<()> {
    let mut s = Database::memory().session();
    schema(&mut s)?;
    let budget = Budget::default();
    let err = s.bulk_insert([node(1), node(1)], [], &budget).unwrap_err();
    assert_eq!(err.stage, "constraint");
    assert!(err.message.contains("node row 2"));
    let err = s
        .bulk_insert([node(1), node(2)], [edge(1, 2), edge(2, 3)], &budget)
        .unwrap_err();
    assert_eq!(err.stage, "constraint");
    assert!(err.message.contains("edge row 2"));
    assert_eq!(rows(&mut s, NODES)?, json!([]));
    s.begin(false)?;
    s.bulk_insert([node(1)], [], &budget)?;
    let mut invalid = node(2);
    invalid.properties.insert("_id".into(), json!(8));
    assert_eq!(
        s.bulk_insert([invalid], [], &budget).unwrap_err().stage,
        "bind"
    );
    assert!(s.bulk_insert([], [], &budget).is_err());
    assert!(s.commit().is_err());
    s.rollback()?;
    assert_eq!(rows(&mut s, NODES)?, json!([]));
    s.begin(true)?;
    assert_eq!(
        s.bulk_insert([node(1)], [], &budget).unwrap_err().stage,
        "transaction"
    );
    assert!(s.commit().is_err());
    s.rollback()?;
    assert_eq!(s.bulk_insert([], [], &budget)?, BulkIds::default());
    Ok(())
}

#[test]
fn decoder_error_stops_the_stream_and_releases_the_writer() -> Result<()> {
    let mut s = Database::memory().session();
    schema(&mut s)?;
    let mut stream = [
        Ok(node(1)),
        Err(Error::new("decode", "invalid integer")),
        Ok(node(3)),
    ]
    .into_iter();
    let err = s
        .try_bulk_insert(&mut stream, [], &Budget::default())
        .unwrap_err();
    assert_eq!(err.stage, "decode");
    assert!(err.message.contains("node row 2"));
    assert_eq!(stream.len(), 1);
    let ids = s.try_bulk_insert(
        (1..=2048).map(|id| Ok(node(id))),
        [Ok(edge(1, 2048))],
        &Budget::default(),
    )?;
    assert_eq!(ids.nodes.len(), 2048);
    assert_eq!(rows(&mut s, EDGES)?, json!([[1, 2048]]));
    Ok(())
}

#[test]
fn work_and_materialization_limits_and_late_cancel_discard_writes() -> Result<()> {
    let mut s = Database::memory().session();
    schema(&mut s)?;
    let mut large = node(2);
    large
        .properties
        .insert("name".into(), json!("a".repeat(4096)));
    let err = s
        .bulk_insert([node(1), large], [], &Budget::new(100, 2048))
        .unwrap_err();
    assert_eq!(err.stage, "budget");
    assert!(err.message.contains("node row 2"));
    let err = s
        .bulk_insert((1..100).map(node), [], &Budget::new(10, usize::MAX))
        .unwrap_err();
    assert_eq!(err.stage, "budget");
    let budget = Budget::default();
    let cancel = budget.clone();
    let tail = std::iter::from_fn(|| {
        cancel.cancel();
        None
    });
    let err = s
        .bulk_insert([node(1)], [edge(1, 1)].into_iter().chain(tail), &budget)
        .unwrap_err();
    assert_eq!(err.stage, "cancelled");
    assert_eq!(rows(&mut s, NODES)?, json!([]));
    Ok(())
}

#[test]
fn caught_decoder_panic_cannot_publish_partial_writes() -> Result<()> {
    let db = Database::memory();
    let mut s = db.session();
    schema(&mut s)?;
    s.begin(false)?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let nodes = [node(1)]
            .into_iter()
            .chain(std::iter::from_fn(|| panic!("decoder failed")));
        s.bulk_insert(nodes, [], &Budget::default())
    }));
    assert!(result.is_err());
    db.session().begin(false)?;
    assert!(s.commit().is_err());
    s.rollback()?;
    assert_eq!(rows(&mut s, NODES)?, json!([]));
    Ok(())
}

#[test]
fn reopening_preserves_parallel_edges_and_excludes_failed_batches() -> Result<()> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pavo-bulk-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("graph.pavo");
    let budget = Budget::default();
    let ids = {
        let mut s = Database::open(&path)?.session();
        schema(&mut s)?;
        let ids = s.bulk_insert([node(7)], [edge(7, 7), edge(7, 7)], &budget)?;
        assert!(
            s.bulk_insert([node(8)], [edge(8, 7), edge(7, 9)], &budget)
                .is_err()
        );
        ids
    };
    {
        let mut s = Database::open_read_only(&path)?.session();
        assert_eq!(rows(&mut s, NODES)?, json!([[7]]));
        assert_eq!(
            rows(
                &mut s,
                "MATCH (a:V)-[e:E]->(b:V) RETURN id(e) AS eid ORDER BY eid"
            )?,
            json!([[ids.edges[0]], [ids.edges[1]]])
        );
        assert_eq!(
            s.bulk_insert([node(8)], [], &budget).unwrap_err().stage,
            "transaction"
        );
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
    Ok(())
}
