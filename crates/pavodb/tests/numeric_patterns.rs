//! Pattern matching must agree across fixed, general and streaming readers.
use pavodb::{
    Budget, Database, DiskQuery, Params, RecordReader, Result, Session, StoreOptions, json,
};
mod support;

fn fixture(db: Database) -> Result<Session> {
    let mut s = db.session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, cost DOUBLE, bucket INT64)",
        "CREATE REL TABLE E(FROM V TO V, cost DOUBLE)",
        "CREATE (:V {id:1,cost:1,bucket:7}),(:V {id:2,cost:2.0,bucket:7}),
                (:V {id:3,cost:9007199254740992.0}),(:V {id:4,cost:-0.0}),(:V {id:5})",
    ] {
        s.execute(q, Params::new())?;
    }
    Ok(s)
}

#[test]
fn numeric_patterns_preserve_exact_values_and_index_candidates() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("numbers.pavo");
    let mut s = fixture(Database::create_new(&db)?)?;
    s.execute(
        "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:E {cost:1}]->(b)",
        Params::new(),
    )?;
    drop(s);
    RecordReader::replace_property_indexes(
        &db,
        StoreOptions::default(),
        &[("V", "bucket")],
        &Budget::default(),
    )?;
    let disk = DiskQuery::open(&db)?;
    let mut s = Database::open_read_only(&db)?.session();
    for (value, expected) in [
        (json!(1), json!([[1]])),
        (json!(1.0), json!([[1]])),
        (json!(0), json!([[4]])),
        (json!(9007199254740992_i64), json!([[3]])),
        (json!(9007199254740993_i64), json!([])),
        (json!(null), json!([])),
    ] {
        let args = Params::from_iter([("v".into(), value)]);
        for q in [
            "MATCH (n:V {cost:$v}) RETURN n.id",
            "MATCH (n:V) WHERE n.cost=$v RETURN n.id",
        ] {
            let output = s.execute(q, args.clone())?;
            assert_eq!(json!(output.rows), expected, "{q} {args:?}");
            assert_eq!(disk.execute(q, args.clone(), &Budget::default())?, output);
        }
    }
    for (q, access) in [
        ("MATCH (n:V {id:1,cost:1}) RETURN n.id", "PrimaryKeySeek"),
        ("MATCH (n:V {bucket:7,cost:1}) RETURN n.id", "PropertySeek"),
        (
            "MATCH (:V {id:2})<-[:E {cost:1}]-(n:V {cost:1}) RETURN n.id",
            "PrimaryKeySeek",
        ),
        (
            "MATCH (:V {id:1})-[:E {cost:1}]->(:V {cost:2})<-[:E]-(n:V {cost:1}) RETURN n.id",
            "PrimaryKeySeek",
        ),
    ] {
        let plan = disk.explain(q, Params::new(), &Budget::default())?;
        assert_eq!(plan.rows[0][0], access, "{q}");
        let output = s.execute(q, Params::new())?;
        assert_eq!(json!(output.rows), json!([[1]]), "{q}");
        assert_eq!(disk.execute(q, Params::new(), &Budget::default())?, output);
    }
    for q in [
        "MATCH (n:V {cost:1})-[:E {cost:1}]->(:V {id:2,cost:2}) RETURN n.id",
        "UNWIND [1] AS x MATCH p=(n:V {cost:x})-[:E {cost:x}]->(:V {cost:x+1}) RETURN n.id",
    ] {
        assert_eq!(
            json!(s.execute(q, Params::new())?.rows),
            json!([[1]]),
            "{q}"
        );
    }
    Ok(())
}

#[test]
fn integer_fields_keep_their_declared_type() -> Result<()> {
    let mut s = fixture(Database::memory())?;
    for (key, value) in [("id", 1.0), ("bucket", 7.0)] {
        let q = format!("MATCH (n:V {{{key}:$v}}) RETURN n.id");
        let args = Params::from_iter([("v".into(), json!(value))]);
        assert_eq!(s.execute(&q, args.clone()).unwrap_err().stage, "bind");
        let dynamic = format!("UNWIND [$v] AS x MATCH (n:V {{{key}:x}}) RETURN n.id");
        assert!(s.execute(&dynamic, args)?.rows.is_empty());
    }
    Ok(())
}

#[test]
fn integer_patterns_reuse_double_properties_on_node_and_edge_merge() -> Result<()> {
    let mut s = fixture(Database::memory())?;
    s.execute(
        "MERGE (n:V {id:1,cost:1}) ON MATCH SET n.bucket=9",
        Params::new(),
    )?;
    for _ in 0..2 {
        s.execute(
            "MATCH (a:V {id:1}),(b:V {id:2}) MERGE (a)-[:E {cost:$cost}]->(b)",
            Params::from_iter([("cost".into(), json!(1))]),
        )?;
    }
    let result = s.execute(
        "MATCH (a:V)-[e:E]->(b:V) RETURN a.bucket,e.cost,b.id",
        Params::new(),
    )?;
    assert_eq!(json!(result.rows), json!([[9, 1.0, 2]]));
    Ok(())
}

#[test]
fn merge_never_creates_a_rounded_pattern_and_rolls_back_prior_rows() -> Result<()> {
    let mut s = fixture(Database::memory())?;
    for bad in [9007199254740993_i64, -9007199254740993, i64::MAX] {
        let args = Params::from_iter([("bad".into(), json!(bad))]);
        for q in [
            "UNWIND [6,$bad] AS x MERGE (n:V {id:x,cost:x})",
            "UNWIND [6,$bad] AS x MATCH (a:V {id:1}) MERGE (a)-[:E {cost:x}]->(a)",
        ] {
            assert_eq!(s.execute(q, args.clone()).unwrap_err().stage, "constraint");
            for (check, count) in [
                ("MATCH (:V) RETURN count(*)", 5),
                ("MATCH ()-[:E]->() RETURN count(*)", 0),
            ] {
                assert_eq!(s.execute(check, Params::new())?.rows[0][0], count);
            }
        }
    }
    // Some integers above 2^53 still have exact DOUBLE representations.
    for value in [9007199254740994_i64, i64::MIN] {
        let args = Params::from_iter([("exact".into(), json!(value))]);
        for _ in 0..2 {
            s.execute("MERGE (n:V {id:$exact,cost:$exact})", args.clone())?;
        }
    }
    Ok(())
}

#[test]
fn merge_cannot_create_a_pattern_that_requires_null_equality() -> Result<()> {
    let mut s = fixture(Database::memory())?;
    for q in [
        "MERGE (n:V {id:6,cost:NULL})",
        "UNWIND [1,NULL] AS x MATCH (a:V {id:1}) MERGE (a)-[:E {cost:x}]->(a)",
        "MATCH (a:V {id:1}) MERGE (a)-[:E {cost:$v}]->(b:V {id:6})",
    ] {
        let args = Params::from_iter([("v".into(), json!(null))]);
        assert_eq!(s.execute(q, args).unwrap_err().stage, "constraint");
        assert_eq!(
            s.execute("MATCH (:V) RETURN count(*)", Params::new())?.rows[0][0],
            5
        );
        assert_eq!(
            s.execute("MATCH ()-[:E]->() RETURN count(*)", Params::new())?
                .rows[0][0],
            0
        );
    }
    let result = s.execute(
        "MERGE (n:V {id:6}) ON CREATE SET n.cost=NULL RETURN n.cost",
        Params::new(),
    )?;
    assert_eq!(result.rows, [[json!(null)]]);
    Ok(())
}

#[test]
fn ordinary_assignments_still_convert_integers_to_double() -> Result<()> {
    let mut s = fixture(Database::memory())?;
    for q in [
        "CREATE (n:V {id:6,cost:$v}) RETURN n.cost",
        "MATCH (n:V {id:1}) SET n.cost=$v RETURN n.cost",
        "MERGE (n:V {id:7}) ON CREATE SET n.cost=$v RETURN n.cost",
    ] {
        let params = Params::from_iter([("v".into(), json!(9007199254740993_i64))]);
        assert_eq!(s.execute(q, params)?.rows[0][0], json!(9007199254740992.0));
    }
    Ok(())
}
