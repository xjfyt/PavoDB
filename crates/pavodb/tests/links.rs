use pavodb::{Budget, Database, Params, Result, Session, json};

fn fixture() -> Result<Session> {
    let mut s = Database::memory().session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY)",
        "CREATE REL TABLE E(FROM V TO V, w INT64)",
        "CREATE (:V {id:1}),(:V {id:2})",
    ] {
        s.execute(q, Params::new())?;
    }
    Ok(s)
}

#[test]
fn link_preserves_order_misses_loops_and_reverse_endpoints() -> Result<()> {
    let mut s = fixture()?;
    let args = Params::from_iter([(
        "batch".into(),
        json!([
 {"a":1,"b":2,"w":7},{"a":1,"b":2,"w":8},{"a":2,"b":2,"w":9},
 {"a":null,"b":2,"w":10},{"a":1,"b":5,"w":11}]),
    )]);
    for (create, expected) in [
        (
            "(a)-[:E {w:d.w}]->(b)",
            json!([[1, 2, 7], [1, 2, 8], [2, 2, 9]]),
        ),
        (
            "(a)<-[:E {w:d.w}]-(b)",
            json!([[2, 1, 7], [2, 1, 8], [2, 2, 9]]),
        ),
        (
            "(b)<-[:E {w:d.w}]-(a)",
            json!([[1, 2, 7], [1, 2, 8], [2, 2, 9]]),
        ),
    ] {
        s.begin(false)?;
        let p = s.prepare(&format!(
            "UNWIND $batch AS d MATCH (a:V {{id:d.a}}),(b:V {{id:d.b}}) CREATE {create}"
        ))?;
        assert_eq!(s.explain(&p, args.clone())?.rows[1][1], "PrimaryKeyLink");
        s.run(&p, args.clone())?;
        let rows = s
            .execute(
                "MATCH (a:V)-[r:E]->(b:V) RETURN a.id,b.id,r.w ORDER BY r.w",
                Params::new(),
            )?
            .rows;
        assert_eq!(json!(rows), expected);
        s.rollback()?;
    }
    let p = s.prepare(
        "UNWIND $batch AS d MATCH (a:V {id:d.a}),(b:V {id:d.b}) CREATE (a)-[:E {w:d.w}]->(b)",
    )?;
    assert!(s.run_with_budget(&p, args, &Budget::new(1, 128)).is_err());
    let bad = Params::from_iter([(
        "batch".into(),
        json!([{"a":1,"b":2,"w":7},{"a":2,"b":2,"w":"bad"}]),
    )]);
    assert!(s.run(&p, bad).is_err());
    assert_eq!(
        s.execute("MATCH ()-[r:E]->() RETURN count(r)", Params::new())?
            .rows[0][0],
        0
    );
    s.execute(
        "MATCH (a:V {id:1}),(b:V {id:a.id}) CREATE (a)-[:E {w:b.id}]->(b)",
        Params::new(),
    )?;
    assert_eq!(
        s.execute("MATCH ()-[r:E]->() RETURN r.w", Params::new())?
            .rows[0][0],
        1
    );
    Ok(())
}

#[test]
fn link_borrows_unwind_rows_and_preserves_missing_key_filters() -> Result<()> {
    let mut s = Database::memory().session();
    for q in [
        "CREATE NODE TABLE V(id STRING PRIMARY KEY)",
        "CREATE REL TABLE E(FROM V TO V, w INT64)",
        "CREATE (:V {id:'a'}),(:V {id:'b'})",
    ] {
        s.execute(q, Params::new())?;
    }
    let p=s.prepare("UNWIND $rows AS row MATCH (a:V {id:row.source}),(b:V {id:$target}) CREATE (a)-[:E {w:row.weight}]->(b)")?;
    let args = Params::from_iter([
        (
            "rows".into(),
            json!([
                {"source":"a","weight":42,"unused":"x".repeat(100000)},
                {"source":"absent","weight":"ignored"},
                {"source":"a","weight":43},
                {"source":"b","weight":44},
            ]),
        ),
        ("target".into(), json!("b")),
    ]);
    s.run_with_budget(&p, args, &Budget::new(64, 4096))?;
    s.execute("UNWIND ['b','missing'] AS id MATCH (a:V {id:id}),(b:V {id:'a'}) CREATE (a)-[:E {w:45}]->(b)",Params::new())?;
    assert_eq!(
        json!(
            s.execute(
                "MATCH (a:V)-[r:E]->(b:V) RETURN a.id,b.id,r.w ORDER BY r.w",
                Params::new()
            )?
            .rows
        ),
        json!([
            ["a", "b", 42],
            ["a", "b", 43],
            ["b", "b", 44],
            ["b", "a", 45]
        ])
    );
    Ok(())
}

#[test]
fn property_errors_roll_back_the_whole_batch_with_or_without_return() -> Result<()> {
    let mut s = fixture()?;
    let count = "MATCH ()-[:E]->() RETURN count(*)";
    for pattern in [
        "MATCH (a:V {id:d.a}),(b:V {id:2}) CREATE (a)-[:E]->(b)",
        "MATCH (a:V {id:1}),(b:V {id:d.b}) CREATE (a)-[:E]->(b)",
        "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:E {w:d.w}]->(b)",
    ] {
        let query = format!("UNWIND $rows AS d {pattern}");
        let fast = s.prepare(&query)?;
        let general = s.prepare(&format!("{query} RETURN a.id"))?;
        for invalid in [json!(42), json!(false), json!("x"), json!([])] {
            let rows = json!([{"a":1, "b":2, "w":7}, invalid]);
            let args = Params::from_iter([("rows".into(), rows)]);
            assert_eq!(s.explain(&fast, args.clone())?.rows[1][1], "PrimaryKeyLink");
            for plan in [&general, &fast] {
                assert_eq!(s.run(plan, args.clone()).unwrap_err().stage, "execute");
                assert_eq!(s.execute(count, Params::new())?.rows[0][0], 0);
            }
        }
    }
    // NULL and missing fields still evaluate to NULL. A missing endpoint
    // skips the row, while a missing nullable edge property is written.
    s.execute(
        "UNWIND $rows AS d MATCH (a:V {id:d.a}),(b:V {id:2}) CREATE (a)-[:E {w:d.w}]->(b)",
        Params::from_iter([("rows".into(), json!([null, {}, {"a":1}]))]),
    )?;
    let result = s.execute("MATCH ()-[r:E]->() RETURN r.w", Params::new())?;
    assert_eq!(json!(result.rows), json!([[null]]));
    Ok(())
}

#[cfg(feature = "temporal")]
#[test]
fn links_use_temporal_components_for_keys_and_edge_properties() -> Result<()> {
    let mut s = fixture()?;
    let p = s.prepare(
        "UNWIND [date('2024-01-02')] AS d MATCH (a:V {id:d.month}),(b:V {id:d.day})
         CREATE (a)-[:E {w:d.year}]->(b)",
    )?;
    assert_eq!(s.explain(&p, Params::new())?.rows[1][1], "PrimaryKeyLink");
    s.run(&p, Params::new())?;
    let invalid = "UNWIND [date('2024-01-02')] AS d MATCH (a:V {id:1}),(b:V {id:2})
         CREATE (a)-[:E {w:d.hour}]->(b)";
    assert_eq!(
        s.execute(invalid, Params::new()).unwrap_err().stage,
        "execute"
    );
    let result = s.execute("MATCH (a)-[r:E]->(b) RETURN a.id,b.id,r.w", Params::new())?;
    assert_eq!(json!(result.rows), json!([[1, 2, 2024]]));
    Ok(())
}
