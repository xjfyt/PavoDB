//! Direct property filters must preserve the semantics of materialized rows.
use pavodb::{Budget, Database, Params, Result, Session, json};

fn sample() -> Result<Session> {
    let mut s = Database::memory().session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64, name STRING, live BOOLEAN)",
        "CREATE NODE TABLE W(id INT64 PRIMARY KEY, name INT64, live INT64)",
        "CREATE (:V {id:1,score:2,name:'Ada',live:true}),
                (:V {id:2,score:1,name:'Adam',live:false}),
                (:V {id:3,score:2,live:true}),
                (:V {id:4,name:'Dan'}),
                (:V {id:5,score:9007199254740993,live:false}),
                (:W {id:6,name:9,live:1})",
    ] {
        s.execute(q, Params::new())?;
    }
    Ok(s)
}

#[test]
fn scalar_filters_preserve_null_logic_numeric_precision_and_projection_scope() -> Result<()> {
    let mut s = sample()?;
    let params = Params::from_iter([("cut".into(), json!(1.5)), ("prefix".into(), json!("Ad"))]);
    for (pattern, predicate) in [
        ("(v:V)", "v.live"),
        (
            "(v:V)",
            "v.name STARTS WITH $prefix OR v.name ENDS WITH 'an'",
        ),
        ("(v:V)", "NOT (v.name CONTAINS 'd' AND v.live)"),
        ("(v:V)", "v.name IS NOT NULL XOR v.live"),
        (
            "(v:V)",
            "v.name IS NULL OR (NOT v.live AND v.score >= $cut)",
        ),
        ("(v:V)", "v.score > 9007199254740992.0"),
        ("(v:V)", "v.score < v.id AND $cut <= v.score"),
        ("(v:V)", "v.score = NULL OR v.score <> 2.0"),
        ("(v:V)", "v.score = 1.0"),
        ("(v)", "v.score IS NULL AND v.name <> 'Ada'"),
        ("(v)", "v.name >= 0 OR v.score < 2"),
    ] {
        for (tail, op) in [
            ("count(*)", "FilteredNodeCount"),
            ("count(v)", "FilteredNodeCount"),
            ("count(v.score)", "FilteredNonNullCount"),
            ("v.id SKIP 1 LIMIT 2", "FilteredNodeProjection"),
            (
                "v.id ORDER BY v.score DESC SKIP 1 LIMIT 2",
                "FilteredNodeProjection",
            ),
            (
                "v AS a,v.score AS v ORDER BY v,a.id DESC LIMIT 2",
                "FilteredNodeProjection",
            ),
        ] {
            let q = format!("MATCH {pattern} WHERE {predicate} RETURN {tail}");
            let plan = s.prepare(&q)?;
            assert_eq!(s.explain(&plan, params.clone())?.rows[0][1], op, "{q}");
            let normal = format!("MATCH {pattern} WITH v WHERE {predicate} RETURN {tail}");
            assert_eq!(
                s.run(&plan, params.clone())?,
                s.execute(&normal, params.clone())?,
                "{q}"
            );
        }
    }
    let out = s.execute(
        "MATCH (v:V) WHERE v.score > 9007199254740992.0 RETURN v.id",
        Params::new(),
    )?;
    assert_eq!(json!(out.rows), json!([[5]]));
    let out = s.execute(
        "MATCH (v:V) WHERE v.name IS NOT NULL XOR v.live RETURN v.id ORDER BY v.id",
        Params::new(),
    )?;
    assert_eq!(json!(out.rows), json!([[2], [3]]));
    Ok(())
}

#[test]
fn filtered_scans_do_not_hide_errors_or_override_seeks() -> Result<()> {
    let mut s = sample()?;
    for (filter, op) in [
        ("v.id = 3 AND v.live", "PrimaryKeySeek"),
        ("id(v) = 3", "IdentitySeek"),
    ] {
        let plan = s.prepare(&format!("MATCH (v:V) WHERE {filter} RETURN v.id"))?;
        assert_eq!(s.explain(&plan, Params::new())?.rows[0][1], op);
        assert_eq!(json!(s.run(&plan, Params::new())?.rows), json!([[3]]));
    }
    let many = s.prepare("MATCH (v:V) WHERE v.id IN [3,1,3] RETURN v.id")?;
    assert_eq!(json!(s.run(&many, Params::new())?.rows), json!([[1], [3]]));
    // A dynamic property on W is not a string or a boolean. Even a zero
    // page must not hide row-dependent errors from a later label.
    for q in [
        "MATCH (v) WHERE v.name STARTS WITH 'A' RETURN v.id LIMIT 1",
        "MATCH (v) WHERE v.live RETURN v.id LIMIT 0",
        "MATCH (v:V) WHERE v.id = 1 OR 4/(v.id-3) > 0 RETURN v.id LIMIT 1",
        "MATCH (v:V) WHERE v.score > 0 RETURN v.id ORDER BY 1/(v.id-2) LIMIT 0",
        "MATCH (v:V) WHERE v.score > 3 RETURN v.id SKIP -1 LIMIT 0",
    ] {
        assert_eq!(
            s.execute(q, Params::new()).unwrap_err().stage,
            "execute",
            "{q}"
        );
    }
    for q in [
        "MATCH (v:V) WHERE v.nonexistent = 0 RETURN v.id LIMIT 0",
        "MATCH (v:V) WHERE v.score = $missing RETURN count(*)",
        "MATCH (v:V) WHERE v.score STARTS WITH '1' RETURN v.id LIMIT 0",
    ] {
        let p = s.prepare(q)?;
        assert_eq!(s.explain(&p, Params::new()).unwrap_err().stage, "bind");
        assert_eq!(s.run(&p, Params::new()).unwrap_err().stage, "bind");
    }
    Ok(())
}

#[test]
fn filtered_counts_and_pages_do_not_copy_discarded_payloads() -> Result<()> {
    let mut s = Database::memory().session();
    s.execute(
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64, body STRING)",
        Params::new(),
    )?;
    s.execute(
        "UNWIND range(1,128) AS i CREATE (:V {id:i,score:i%4,body:$text})",
        Params::from_iter([("text".into(), json!("x".repeat(16384)))]),
    )?;
    let count = s.prepare("MATCH (v:V) WHERE v.score >= $min RETURN count(v.body)")?;
    let params = Params::from_iter([("min".into(), json!(2))]);
    assert_eq!(
        s.run_with_budget(&count, params.clone(), &Budget::new(300, 128))?
            .rows[0][0],
        64
    );
    let page = s.prepare(
        "MATCH (v:V) WHERE v.score >= $min RETURN v.body,v.id ORDER BY v.id DESC SKIP 2 LIMIT 1",
    )?;
    let out = s.run_with_budget(&page, params.clone(), &Budget::new(300, 18000))?;
    assert_eq!(out.rows.len(), 1);
    assert_eq!(out.rows[0][0].as_str().unwrap().len(), 16384);
    assert_eq!(out.rows[0][1], 123);
    let early = s.prepare("MATCH (v:V) WHERE v.score >= $min RETURN v.id SKIP 1 LIMIT 1")?;
    assert_eq!(
        s.run_with_budget(&early, params.clone(), &Budget::new(10, 128))?
            .rows[0][0],
        3
    );
    assert_eq!(
        s.run_with_budget(&count, params.clone(), &Budget::new(10, 128))
            .unwrap_err()
            .stage,
        "budget"
    );
    let abort = Budget::default();
    abort.cancel();
    assert_eq!(
        s.run_with_budget(&page, params.clone(), &abort)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    s.begin(false)?;
    s.execute("MATCH (v:V {id:1}) SET v.score=2", Params::new())?;
    assert_eq!(s.run(&count, params.clone())?.rows[0][0], 65);
    s.rollback()?;
    assert_eq!(s.run(&count, params)?.rows[0][0], 64);
    Ok(())
}
