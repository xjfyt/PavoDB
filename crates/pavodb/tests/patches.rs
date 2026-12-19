use pavodb::{Budget, Database, Params, Result, Value, json};

fn params(name: &str, v: Value) -> Params {
    Params::from_iter([(name.into(), v)])
}
fn database() -> Result<Database> {
    let db = Database::memory();
    let mut s = db.session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, title STRING, a INT64, b INT64)",
        "CREATE REL TABLE E(FROM V TO V, title STRING, weight DOUBLE)",
    ] {
        s.execute(q, Params::new())?;
    }
    Ok(db)
}
#[test]
fn both_merge_branches_and_literal_maps_keep_omitted_fields() -> Result<()> {
    let db = database()?;
    let mut s = db.session();
    let p=s.prepare("MERGE (n:V {id:1}) ON CREATE SET n = {a:1,b:2,title:'new'} ON MATCH SET n += $patch RETURN n.title,n.a,n.b")?;
    let args = params("patch", json!({"title":"seen"}));
    assert_eq!(json!(s.run(&p, args.clone())?.rows), json!([["new", 1, 2]]));
    assert_eq!(json!(s.run(&p, args)?.rows), json!([["seen", 1, 2]]));
    let q =
        "MATCH (n:V) WITH n,n AS x SET n += {a:x.b,b:n.a}, x.title='swap' RETURN x.a,n.b,n.title";
    assert_eq!(
        json!(s.execute(q, Params::new())?.rows),
        json!([[2, 1, "swap"]])
    );
    assert_eq!(
        json!(s.run(&p, params("patch", json!({"a":null,"b":3})))?.rows),
        json!([["swap", null, 3]])
    );
    assert_eq!(
        json!(
            s.execute("MATCH (n:V) SET n = {} RETURN n.b", Params::new())?
                .rows
        ),
        json!([[3]])
    );
    Ok(())
}
#[test]
fn patches_cover_relationship_aliases_and_row_maps() -> Result<()> {
    let db = database()?;
    let mut s = db.session();
    let rows = json!([{"k":1,"p":{"a":4}},{"k":2,"p":{"a":3,"title":"ok"}}]);
    let q = "UNWIND $data AS x MERGE (v:V {id:x.k}) SET v += x.p RETURN v.a,v.title ORDER BY v.a";
    assert_eq!(
        json!(s.execute(q, params("data", rows))?.rows),
        json!([[3, "ok"], [4, null]])
    );
    let p=s.prepare("MATCH (x:V {id:1}),(y:V {id:2}) MERGE (x)-[r:E]->(y) ON CREATE SET r={title:'init',weight:1} ON MATCH SET r += $p RETURN r.title,r.weight")?;
    let patch = params("p", json!({"weight":2.5}));
    assert_eq!(
        json!(s.run(&p, patch.clone())?.rows),
        json!([["init", 1.0]])
    );
    assert_eq!(json!(s.run(&p, patch)?.rows), json!([["init", 2.5]]));
    assert_eq!(
        json!(
            s.execute(
                "OPTIONAL MATCH (v:V {id:42}) SET v += {title:'ignored'} RETURN v",
                Params::new()
            )?
            .rows
        ),
        json!([[null]])
    );
    Ok(())
}
#[test]
fn invalid_patches_fail_before_writes_or_rollback_every_row() -> Result<()> {
    let db = database()?;
    let mut s = db.session();
    for q in [
        "MERGE (n:V {id:1}) ON MATCH SET n={id:2}",
        "MERGE (n:V {id:1}) ON MATCH SET n={bad:1}",
        "MATCH (n:V) SET n += {a:1,a:2}",
        "MATCH (n:V) SET n += {a:'bad'}",
        "MATCH (n:V) SET n = $patch",
        "MATCH (n:V) SET n += 1",
        "MATCH (n:V) REMOVE n += {}",
    ] {
        assert!(s.execute(q, Params::new()).is_err(), "{q}");
    }
    let p = s.prepare("MATCH (n:V) SET n += $patch")?;
    for v in [
        json!({"id":1}),
        json!({"bad":2}),
        json!({"_id":2}),
        json!({"title":42}),
        json!(null),
        json!([]),
    ] {
        assert!(s.run(&p, params("patch", v)).is_err());
    }
    let q = "UNWIND $rows AS x MERGE (n:V {id:x.k}) SET n += x.patch";
    for bad in [
        json!({"a":1,"z":0}),
        json!({"id":9}),
        json!(false),
        json!(null),
    ] {
        let rows = json!([{"k":1,"patch":{"a":4}},{"k":2,"patch":bad}]);
        assert!(s.execute(q, params("rows", rows)).is_err());
        assert_eq!(
            json!(s.execute("MATCH (v:V) RETURN v", Params::new())?.rows),
            json!([])
        );
    }
    let plan = s.prepare("MERGE (n:V {id:1}) SET n += $p")?;
    s.begin(false)?;
    let err = s
        .run_with_budget(
            &plan,
            params("p", json!({"title":"a".repeat(32000)})),
            &Budget::new(1000, 8192),
        )
        .unwrap_err();
    assert_eq!(err.stage, "budget");
    assert!(s.commit().is_err());
    db.session().begin(false)?;
    s.rollback()?;
    s.set_missing_parameters_as_null(true)?;
    assert!(s.run(&plan, Params::new()).is_err());
    Ok(())
}

#[test]
fn signed_zero_matches_the_next_read_for_aliases_and_collected_entities() -> Result<()> {
    let mut s = Database::memory().session();
    s.execute(
        "CREATE NODE TABLE T(id INT64 PRIMARY KEY, d DOUBLE)",
        Params::new(),
    )?;
    s.execute("CREATE (:T {id:1,d:0.0})", Params::new())?;
    let query = s.prepare(
        "MATCH (n:T) WITH n,n AS alias,[n] AS xs SET n += {d:$v}
        UNWIND xs AS item RETURN n.d,alias.d,item.d",
    )?;
    for value in [-0.0_f64, 0.0] {
        let updated = s.run(&query, params("v", json!(value)))?;
        let read = s.execute("MATCH (n:T) RETURN n.d", Params::new())?;
        assert_eq!(updated.rows[0].len(), 3);
        for field in updated.rows[0].iter().chain(&read.rows[0]) {
            assert_eq!(field.as_f64().unwrap().to_bits(), value.to_bits());
        }
    }
    Ok(())
}
