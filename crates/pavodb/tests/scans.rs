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
