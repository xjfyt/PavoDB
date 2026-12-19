//! Run the same bound shapes against a full snapshot and its v2 cursors.
use pavodb::{Budget, Database, DiskQuery, Params, Result, StoreOptions, json};
use std::{fs, path::PathBuf};

mod support;
use support::Temp;

fn fixture() -> Result<(Temp, PathBuf)> {
    let temp = Temp::new();
    let path = temp.0.join("按需读取.pavo");
    let mut s = Database::create_new(&path)?.session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64, title STRING, live BOOLEAN)",
        "CREATE NODE TABLE W(id STRING PRIMARY KEY, score INT64)",
        "CREATE REL TABLE E(FROM V TO V)",
        "CREATE (:V {id:7, score:5, title:'七', live:true}), (:V {id:3}),
                (:W {id:'三', score:5}), (:V {id:4, score:5, title:'四', live:false}),
                (:V {id:1, live:true}), (:V {id:2, score:9007199254740993})",
        "MATCH (n:V {id:3}) DELETE n",
        "MATCH (n:V {id:1}) CREATE (n)-[:E]->(n)",
    ] {
        s.execute(q, Params::new())?;
    }
    assert!(DiskQuery::open(&path).is_err());
    Ok((temp, path))
}

#[test]
fn pages_predicates_and_counts_match_resident_execution() -> Result<()> {
    let (_temp, path) = fixture()?;
    let mut resident = Database::open_read_only(&path)?.session();
    let disk = DiskQuery::open(&path)?;
    let params = Params::from_iter([
        ("id".into(), json!(4)),
        ("off".into(), json!(1)),
        ("len".into(), json!(2)),
    ]);
    for query in [
        "MATCH (n) RETURN n",
        "MATCH (n) WHERE n.score >= 5 RETURN n.score AS s, n.id AS i SKIP $off LIMIT $len",
        "MATCH (:V) RETURN count(*)",
        "MATCH (n:V) RETURN count(n)",
        "MATCH (n:V) RETURN count(n.score)",
        "MATCH (n:V) WHERE n.score > 9007199254740992.0 RETURN n.id",
        "MATCH (n:V) WHERE n.live OR n.title IS NULL RETURN n.id",
        "MATCH (n:V) WHERE n.title STARTS WITH '七' RETURN count(n.title)",
        "MATCH (n:V) WHERE n.id = 4.0 RETURN n.title",
        "MATCH (n:V) WHERE n.id = NULL RETURN count(*)",
        "MATCH (n:V {id:$id}) WHERE n.live RETURN n.title",
        "MATCH (n:V {id:$id, score:1}) RETURN count(*)",
        "MATCH (n:V {score:5}) RETURN n.title LIMIT 1",
        "MATCH (n:V {id:$id}) RETURN n.id AS id, n.title AS title",
        "MATCH (n:V) WHERE $id = n.id AND NOT n.live RETURN n.title",
        "MATCH (n:W {id:'三'}) RETURN n.score",
        "MATCH (n:V {id:3}) RETURN n",
        "MATCH (n:V) RETURN n.id AS i ORDER BY n.score DESC, i SKIP $off LIMIT $len",
        "MATCH (n:V) RETURN n.id AS i ORDER BY n.score LIMIT 1",
        "MATCH (n:V) RETURN n AS a,n.score AS n ORDER BY n,a.id DESC LIMIT 2",
        "MATCH (n:V) RETURN * LIMIT 0",
        "MATCH (n:V) RETURN n.id SKIP 100",
    ] {
        let expected = resident.execute(query, params.clone())?;
        let output = disk.execute(query, params.clone(), &Budget::default())?;
        assert_eq!(output, expected, "{query}");
    }
    Ok(())
}

#[test]
fn invalid_or_unsupported_shapes_never_fall_back_or_mutate() -> Result<()> {
    let (_temp, path) = fixture()?;
    let before = fs::read(&path).unwrap();
    assert!(DiskQuery::open_with_options(&path, StoreOptions::new(1)?).is_err());
    let disk = DiskQuery::open(&path)?;
    assert!(Database::open_existing(&path).is_err());
    for (query, stage) in [
        ("MATCH (n:Missing) RETURN n LIMIT 0", "bind"),
        ("MATCH (n:V) RETURN n.bad LIMIT 0", "bind"),
        ("MATCH (n:V) WHERE n.id=$missing RETURN n LIMIT 0", "bind"),
        ("MATCH (n:V) RETURN n SKIP -1", "execute"),
        ("MATCH (n:V) DELETE n", "transaction"),
        (
            "CREATE NODE TABLE Other(id INT64 PRIMARY KEY)",
            "transaction",
        ),
        ("MATCH (n:V) RETURN n.id ORDER BY n.id", "unsupported"),
        ("MATCH (n:V) RETURN DISTINCT n.score", "unsupported"),
        (
            "MATCH (n:V) WHERE n.id = 7 OR 1/(n.id-1) > 0 RETURN n LIMIT 1",
            "unsupported",
        ),
        ("MATCH (n:V)-[:E]->(m:V) RETURN count(*)", "unsupported"),
        ("OPTIONAL MATCH (n:V) RETURN n", "unsupported"),
        ("MATCH (n:V) WITH n RETURN n", "unsupported"),
        ("RETURN 1 AS a UNION RETURN 2 AS a", "unsupported"),
        ("CALL show_tables()", "unsupported"),
    ] {
        let err = disk
            .execute(query, Params::new(), &Budget::default())
            .unwrap_err();
        assert_eq!(err.stage, stage, "{query}: {err}");
    }
    drop(disk);
    assert_eq!(before, fs::read(&path).unwrap());
    drop(Database::open_existing(&path)?);
    Ok(())
}

#[test]
fn early_stop_seeks_and_budgets_apply_to_input_and_output() -> Result<()> {
    let temp = Temp::new();
    let file = temp.0.join("wide.pavo");
    let mut s = Database::create_new(&file)?.session();
    s.execute(
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, body STRING)",
        Params::new(),
    )?;
    s.execute(
        "UNWIND range(1,32) AS id CREATE (:V {id:id, body:$body})",
        Params::from_iter([("body".into(), json!("x".repeat(8192)))]),
    )?;
    drop(s);
    let disk = DiskQuery::open(&file)?;
    let run = |q, b: Budget| disk.execute(q, Params::new(), &b);
    let small = || Budget::new(16, 9000);
    let first = "MATCH (n:V) RETURN n.id LIMIT 1";
    assert_eq!(run(first, small())?.rows[0][0], 1);
    for q in [
        "MATCH (n:V {id:32}) RETURN n.id",
        "MATCH (n:V) WHERE n.id=32 RETURN n.id",
    ] {
        assert_eq!(run(q, small())?.rows[0][0], 32);
    }
    for q in [
        "MATCH (n:V) RETURN n.body LIMIT 1",
        "MATCH (n:V) RETURN n.id SKIP 1 LIMIT 1",
        "MATCH (n:V) RETURN n.id ORDER BY n.id DESC LIMIT 1",
        "MATCH (n:V) RETURN count(*)",
    ] {
        assert_eq!(run(q, small()).unwrap_err().stage, "budget", "{q}");
    }
    assert!(
        run("MATCH (n:V) RETURN n LIMIT 0", Budget::new(2, 0))?
            .rows
            .is_empty()
    );
    assert_eq!(
        run(first, Budget::new(0, 9000)).unwrap_err().stage,
        "budget"
    );
    let cancelled = small();
    cancelled.cancel();
    assert_eq!(run(first, cancelled).unwrap_err().stage, "cancelled");
    assert_eq!(
        run("MATCH (n:V) RETURN count(*)", Budget::default())?.rows[0][0],
        32
    );
    Ok(())
}

fn linked() -> Result<(Temp, PathBuf)> {
    let temp = Temp::new();
    let path = temp.0.join("linked.pavo");
    let mut s = Database::create_new(&path)?.session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64)",
        "CREATE REL TABLE E(FROM V TO V, w INT64)",
        "CREATE REL TABLE F(FROM V TO V)",
        "CREATE (:V {id:1,score:4}), (:V {id:2}), (:V {id:3,score:4})",
        "MATCH (a:V {id:1}),(b:V {id:2}),(c:V {id:3})
         CREATE (a)-[:E {w:1}]->(c), (b)-[:E {w:2}]->(a), (a)-[:E {w:2}]->(a),
                (a)-[:F]->(b), (a)-[:E {w:2}]->(b), (a)-[:E {w:1}]->(b)",
    ] {
        s.execute(q, Params::new())?;
    }
    Ok((temp, path))
}

#[test]
fn anchored_neighbors_preserve_direction_order_and_parallel_edges() -> Result<()> {
    let (_temp, path) = linked()?;
    let mut resident = Database::open_read_only(&path)?.session();
    let disk = DiskQuery::open(&path)?;
    let params = Params::from_iter([("id".into(), json!(1)), ("w".into(), json!(2))]);
    for q in [
        "MATCH (a:V {id:$id})-[r:E]->(b:V) RETURN b.id",
        "MATCH (a:V {id:$id})<-[r:E]-(b:V) RETURN b.id",
        "MATCH (a:V {id:$id})-[:E {w:$w}]->(b:V) RETURN b.id",
        "MATCH (a:V {id:1})-[:E]->(b:V {id:2}) RETURN count(*)",
        "MATCH (a:V {id:1})-[:E]->(b:V) WHERE b.id=2 RETURN count(b)",
        "MATCH (a:V {id:1})-[:E]->(b:V) WHERE b.score IS NULL RETURN b.id SKIP 1 LIMIT 1",
        "MATCH (a:V {id:1})-[:E]->(b:V) RETURN b.id ORDER BY b.score LIMIT 2",
        "MATCH (a:V {id:1})-[:E]->(b:V) RETURN count(b.score)",
        "MATCH (:V {id:1})-->(b:V) RETURN b",
        "MATCH (:V {id:99})-[:E]->(b:V) RETURN count(*)",
    ] {
        let expected = resident.execute(q, params.clone())?;
        let out = disk.execute(q, params.clone(), &Budget::default())?;
        assert_eq!(out, expected, "{q}");
    }
    let q = "MATCH (:V {id:1})-[:E]->(b:V) RETURN b.id";
    assert_eq!(
        json!(disk.execute(q, Params::new(), &Budget::default())?.rows),
        json!([[3], [1], [2], [2]])
    );
    assert_eq!(
        disk.execute(q, Params::new(), &Budget::new(512, 1))
            .unwrap_err()
            .stage,
        "budget"
    );
    Ok(())
}

#[test]
fn two_hops_keep_path_multiplicity_and_stream_the_first_page() -> Result<()> {
    let (_temp, path) = linked()?;
    let mut resident = Database::open_read_only(&path)?.session();
    let disk = DiskQuery::open(&path)?;
    let params = Params::from_iter([("id".into(), json!(1)), ("w".into(), json!(2))]);
    let all = "MATCH (:V {id:1})-[:E]->(b:V)-[:E]->(c:V) RETURN c.id";
    for q in [
        all,
        "MATCH (:V {id:$id})-[:E]->(b:V {score:4})-[:E {w:$w}]->(c:V) RETURN c.id",
        "MATCH (:V {id:1})-[:E {w:2}]->(b:V)<-[:E]-(c:V) RETURN c.id",
        "MATCH (:V {id:1})<-[:E]-(:V)<-[:E]-(c:V) RETURN c",
        "MATCH (:V {id:1})<-[:E]-(:V)-[:F]->(c:V) RETURN count(*)",
        "MATCH (:V {id:1})-->()-->(c:V) WHERE c.id=1 RETURN count(c)",
        "MATCH (:V {id:1})-[:E]->(b)-[:E]->(c:V {id:1}) RETURN c.id SKIP 1 LIMIT 2",
        "MATCH (:V {id:1})-[:E]->(b)-[:E]->(c:V) RETURN c.id AS i ORDER BY i LIMIT 3",
        "MATCH (:V {id:99})-[:E]->(b)-[:E]->(c:V) RETURN count(c.score)",
    ] {
        let expected = resident.execute(q, params.clone())?;
        let out = disk.execute(q, params.clone(), &Budget::default())?;
        assert_eq!(out, expected, "{q}");
        let mut rows = Vec::new();
        disk.execute_batches(q, params.clone(), &Budget::default(), 2, |batch| {
            assert_eq!(batch.columns, expected.columns);
            assert!(batch.rows.len() <= 2);
            rows.extend(batch.rows);
            Ok(())
        })?;
        assert_eq!(rows, expected.rows, "{q}");
    }
    assert_eq!(
        json!(disk.execute(all, Params::new(), &Budget::default())?.rows),
        json!([[3], [1], [2], [2], [1], [1]])
    );
    let plan = disk.explain(all, Params::new(), &Budget::default())?;
    assert_eq!(
        plan.rows
            .iter()
            .filter(|row| row[0] == "AdjacencySeek")
            .count(),
        2
    );
    let small = || Budget::new(64, 1024);
    assert_eq!(
        disk.execute(&format!("{all} LIMIT 1"), Params::new(), &small())?
            .rows
            .len(),
        1
    );
    assert_eq!(
        disk.execute(all, Params::new(), &small())
            .unwrap_err()
            .stage,
        "budget"
    );
    let budget = Budget::default();
    let mut calls = 0;
    let error = disk
        .execute_batches(all, Params::new(), &budget, 1, |_| {
            calls += 1;
            budget.cancel();
            Ok(())
        })
        .unwrap_err();
    assert_eq!((error.stage.as_str(), calls), ("cancelled", 1));
    Ok(())
}

#[test]
fn ambiguous_or_unanchored_expansions_are_refused() -> Result<()> {
    let (_temp, path) = linked()?;
    let disk = DiskQuery::open(&path)?;
    for q in [
        "MATCH (a:V)-[:E]->(b:V {id:1}) RETURN b",
        "MATCH (a:V {score:4})-[:E]->(b:V) RETURN b",
        "MATCH (a:V {id:1,score:4})-[:E]->(b:V) RETURN b",
        "MATCH (a:V {id:1})-[:E]-(b:V) RETURN b",
        "MATCH (a:V {id:1})-[:E]->(a) RETURN a",
        "MATCH (a:V {id:1})-[:E]->(b:V)-[:E]->(c:V)-[:E]->(d:V) RETURN d",
        "MATCH (a:V {id:1})-[:E]->(b:V)-[:E]->(a) RETURN a",
        "MATCH (a:V {id:1})-[:E]->(b:V)-[:E]->(c:V) RETURN b.id",
        "MATCH (a:V {id:1})-[:E]->(b:V)-[:E]->(c:V) WHERE b.id=1 RETURN c",
        "MATCH (a:V {id:1})-[:E]->(b:V)-[:E]-(c:V) RETURN c",
        "MATCH (a:V {id:1})-[:E]->(b:V)-[:E {w:b.id}]->(c:V) RETURN c",
        "MATCH (a:V {id:1})-[:E]->(b:V)-[:E*1..2]->(c:V) RETURN c",
        "MATCH (a:V {id:1})-[:E*1..2]->(b:V) RETURN b",
        "MATCH (a:V {id:1})-[r:E]->(b:V) RETURN r.w",
        "MATCH (a:V {id:1})-[r:E]->(b:V) RETURN a.id",
        "MATCH (a:V {id:1})-[r:E]->(b:V) WHERE a.id=1 RETURN b",
        "MATCH (a:V {id:1})-[:E {w:a.id}]->(b:V) RETURN b",
        "MATCH (a:V {id:1})-[:E]->(b:V {score:a.score}) RETURN b",
    ] {
        let err = disk
            .execute(q, Params::new(), &Budget::default())
            .unwrap_err();
        assert_eq!(err.stage, "unsupported", "{q}: {err}");
    }
    Ok(())
}
