use pavodb::{Budget, Database, Params, Result, json};
fn empty() -> Params {
    Params::new()
}
const DDL: &str = "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64)";
#[test]
fn explain_is_bound_but_never_runs() -> Result<()> {
    let mut s = Database::memory().session();
    let create = s.prepare(DDL)?;
    let count = s.prepare("MATCH (v:V) RETURN count(*)")?;
    assert_eq!(s.explain(&create, empty())?.rows[0][1], "CreateTable");
    assert!(s.explain(&count, empty()).is_err());
    s.begin(false)?;
    s.run(&create, empty())?;
    assert_eq!(s.explain(&count, empty())?.rows[0][1], "NodeCount");
    let seek = s.prepare("MATCH (v:V) WHERE v.id=$id RETURN v")?;
    assert!(s.explain(&seek, empty()).is_err());
    let plan = s.explain(&seek, Params::from_iter([("id".into(), json!(234567))]))?;
    assert_eq!(plan.rows[0][1], "PrimaryKeySeek");
    assert!(!format!("{plan:?}").contains("234567"));
    let insert = s.prepare("CREATE (:V {id:1})")?;
    assert_eq!(s.explain(&insert, empty())?.rows[0][1], "Create");
    assert_eq!(s.run(&count, empty())?.rows[0][0], 0);
    s.rollback()?;
    assert!(s.explain(&count, empty()).is_err());
    s.begin(true)?;
    assert_eq!(s.explain(&create, empty())?.rows[0][1], "CreateTable");
    let union = s.prepare("RETURN 1 AS n UNION ALL RETURN 2 AS n")?;
    assert_eq!(s.explain(&union, empty())?.rows[2][1], "UnionAll");
    assert!(
        s.explain(&s.prepare("CALL pavo.stats() RETURN *")?, empty())
            .is_ok()
    );
    s.commit()
}
#[test]
fn bounded_scan_keeps_page_order_and_null_semantics() -> Result<()> {
    let mut s = Database::memory().session();
    s.execute(DDL, empty())?;
    s.execute("CREATE NODE TABLE W(id INT64 PRIMARY KEY)", empty())?;
    s.execute("CREATE (:W {id:1})", empty())?;
    s.execute(
        "UNWIND $ids AS n CREATE (:V {id:n,score:n%4})",
        Params::from_iter([("ids".into(), json!((0..1024).collect::<Vec<_>>()))]),
    )?;
    s.execute("CREATE (:V {id:1024})", empty())?;
    for (q, n) in [
        ("MATCH (v:V) RETURN count(v)", 1025),
        ("MATCH (v) RETURN count(*)", 1026),
    ] {
        assert_eq!(
            s.run_with_budget(&s.prepare(q)?, empty(), &Budget::new(2, 128))?
                .rows[0][0],
            n
        );
    }
    assert_eq!(
        s.execute("MATCH (v:V) RETURN count(v.score)", empty())?
            .rows[0][0],
        1024
    );
    let page = s.prepare("MATCH (v:V) RETURN v.id AS id SKIP 2 LIMIT $n")?;
    let args = Params::from_iter([("n".into(), json!(2))]);
    assert_eq!(
        s.run_with_budget(&page, args.clone(), &Budget::new(10, 512))?
            .rows,
        vec![vec![json!(2)], vec![json!(3)]]
    );
    let budget = Budget::default();
    budget.cancel();
    assert_eq!(
        s.run_with_budget(&page, args, &budget).unwrap_err().stage,
        "cancelled"
    );
    for q in [
        "RETURN v.id,v.score ORDER BY v.score DESC, v.id LIMIT 17",
        "RETURN v.id AS x,v.score AS y ORDER BY y,x DESC SKIP 9 LIMIT 5",
        "RETURN v.id AS v ORDER BY v LIMIT 5",
        "RETURN v.id SKIP 1000 LIMIT 3",
    ] {
        let fast = s.execute(&format!("MATCH (v:V) {q}"), empty())?;
        let slow = s.execute(&format!("MATCH (v:V) WHERE true {q}"), empty())?;
        assert_eq!(fast, slow);
    }
    Ok(())
}
#[test]
fn counts_preserve_multiplicity_orientation_and_loop_constraints() -> Result<()> {
    let mut s = Database::memory().session();
    for q in [
        DDL,
        "CREATE REL TABLE E(FROM V TO V)",
        "CREATE (:V {id:1}),(:V {id:2})",
        "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:E]->(b),(a)-[:E]->(b),(b)-[:E]->(b)",
    ] {
        s.execute(q, empty())?;
    }
    for (pat, n) in [
        ("(a:V)-[r:E]->(b:V)", 3),
        ("(a)<-[r:E]-(b)", 3),
        ("(a)-[r:E]-(b)", 6),
        ("(a)-[r:E]->(a)", 1),
        ("(a)-[r]-(b)", 6),
    ] {
        let out = s.execute(&format!("MATCH {pat} RETURN count(r)"), empty())?;
        assert_eq!(out.rows[0][0], n);
        assert_eq!(
            out,
            s.execute(&format!("MATCH {pat} WHERE true RETURN count(r)"), empty())?
        );
    }
    Ok(())
}

#[test]
fn histogram_is_snapshot_local_and_partial_counts_never_escape() -> Result<()> {
    let db = Database::memory();
    let mut writer = db.session();
    for q in [
        DDL,
        "CREATE REL TABLE E(FROM V TO V)",
        "CREATE (:V {id:1})",
        "MATCH (a:V) CREATE (a)-[:E]->(a),(a)-[:E]->(a)",
    ] {
        writer.execute(q, empty())?;
    }
    let mut reader = db.session();
    reader.begin(true)?;
    let q = reader.prepare("MATCH ()-[:E]->() RETURN count(*)")?;
    assert_eq!(
        reader
            .run_with_budget(&q, empty(), &Budget::new(2, 1024))
            .unwrap_err()
            .stage,
        "budget"
    );
    reader.rollback()?;
    reader.begin(true)?;
    assert_eq!(reader.run(&q, empty())?.rows[0][0], 2);
    assert_eq!(
        reader
            .run_with_budget(&q, empty(), &Budget::new(1, 128))?
            .rows[0][0],
        2
    );
    writer.begin(false)?;
    writer.execute("MATCH (a:V) DETACH DELETE a", empty())?;
    assert_eq!(writer.run(&q, empty())?.rows[0][0], 0);
    writer.rollback()?;
    writer.execute("MATCH (a:V) CREATE (a)-[:E]->(a)", empty())?;
    assert_eq!(writer.run(&q, empty())?.rows[0][0], 3);
    assert_eq!(reader.run(&q, empty())?.rows[0][0], 2);
    reader.commit()
}

#[test]
fn wide_columns_are_materialized_after_the_page_is_known() -> Result<()> {
    let mut s = Database::memory().session();
    s.execute(
        "CREATE NODE TABLE Item(id INT64 PRIMARY KEY, payload STRING)",
        empty(),
    )?;
    s.execute(
        "UNWIND range(1,128) AS i CREATE (:Item {id:i,payload:$text})",
        Params::from_iter([("text".into(), json!("x".repeat(16384)))]),
    )?;
    for (suffix, expected) in [
        ("RETURN n.payload,n.id SKIP 99 LIMIT 1", 100),
        (
            "RETURN n.payload,n.id ORDER BY n.id DESC SKIP 3 LIMIT 1",
            125,
        ),
        (
            "RETURN n.payload,n.id AS n ORDER BY n DESC SKIP 4+2 LIMIT 1",
            122,
        ),
    ] {
        let p = s.prepare(&format!("MATCH (n:Item) {suffix}"))?;
        let result = s.run_with_budget(&p, empty(), &Budget::new(200, 18000))?;
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0][0].as_str().unwrap().len(), 16384);
        assert_eq!(result.rows[0][1], expected);
    }
    let q = s.prepare("MATCH (n:Item) RETURN n.payload ORDER BY n.id DESC LIMIT 1")?;
    assert_eq!(s.explain(&q, empty())?.rows[0][1], "NodeProjection");
    assert_eq!(
        s.run_with_budget(&q, empty(), &Budget::new(200, 18000))?
            .rows
            .len(),
        1
    );
    for budget in [Budget::new(4, 18000), Budget::new(200, 16000)] {
        assert_eq!(
            s.run_with_budget(&q, empty(), &budget).unwrap_err().stage,
            "budget"
        );
    }
    Ok(())
}

#[test]
fn fused_sort_resolves_node_aliases_shadowing_ties_and_null_keys() -> Result<()> {
    let mut s = Database::memory().session();
    for q in [
        DDL,
        "UNWIND range(1,100) AS i CREATE (:V {id:i,score:i%3})",
        "CREATE (:V {id:101}),(:V {id:102})",
    ] {
        s.execute(q, empty())?;
    }
    for suffix in [
        "RETURN v.id AS id ORDER BY v.score DESC SKIP 1 LIMIT 6",
        "RETURN v.id AS id,v.score AS v ORDER BY v DESC,id SKIP 1 LIMIT 6",
        "RETURN v AS a,v.id AS v ORDER BY a.score,v DESC SKIP 7 LIMIT 5",
        "RETURN v.score AS score ORDER BY score SKIP 12 LIMIT 18",
        "RETURN v.score ORDER BY v.id SKIP 9223372036854775807 LIMIT 2",
        "RETURN v.id ORDER BY v.score SKIP 100 LIMIT 9223372036854775807",
    ] {
        let p = s.prepare(&format!("MATCH (v:V) {suffix}"))?;
        assert_eq!(s.explain(&p, empty())?.rows[0][1], "NodeProjection");
        let fast = s.run(&p, empty())?;
        let slow = s.execute(&format!("MATCH (v:V) WHERE true {suffix}"), empty())?;
        assert_eq!(fast, slow, "{suffix}");
    }
    assert_eq!(
        json!(
            s.execute(
                "MATCH (v:V) RETURN v.id AS id,v.score AS v ORDER BY v DESC SKIP 1 LIMIT 4",
                empty()
            )?
            .rows
        ),
        json!([[102, null], [2, 2], [5, 2], [8, 2]])
    );
    for q in [
        "MATCH (v:V) RETURN v.id ORDER BY 1/(v.id-99) LIMIT 0",
        "MATCH (v:V) RETURN v.id ORDER BY v.score SKIP -1 LIMIT 0",
    ] {
        assert_eq!(s.execute(q, empty()).unwrap_err().stage, "execute", "{q}");
    }
    Ok(())
}
