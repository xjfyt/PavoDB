#![cfg(feature = "analytics")]
use pavodb::{Budget, Database, Params, Result, Value, json};
use std::path::PathBuf;
fn opt(value: Value) -> Params {
    value.as_object().unwrap().clone()
}
fn file(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "pavo-index-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}
fn seed(db: &Database) -> Result<()> {
    let mut s = db.session();
    s.execute(
        "CREATE NODE TABLE Doc(id INT64 PRIMARY KEY,name STRING,embedding STRING)",
        Params::new(),
    )?;
    let data:Vec<_>=(0..180).map(|i|{
    let x=i as f64/19.;
    json!({"id":i,"name":if i%4==0{"树冠覆盖 canopy"}else{"城市调查 forest"},"embedding":json!([x.sin(),x.cos(),x/15.]).to_string()})
 }).collect();
    s.execute(
        "UNWIND $rows AS r CREATE (:Doc {id:r.id,name:r.name,embedding:r.embedding})",
        opt(json!({"rows":data})),
    )?;
    Ok(())
}

#[test]
fn index_agrees_with_scan_and_rejects_changed_sources() -> Result<()> {
    let path = file("graph");
    let idx = file("data");
    {
        let db = Database::open(&path)?;
        seed(&db)?;
        let mut s = db.session();
        s.begin(true)?;
        let index =
            s.build_search_index("Doc", &["name"], Some("embedding"), &Budget::default())?;
        index.save(&idx)?;
        assert!(index.save(&idx).is_err());
        for opts in [
            json!({"query":"树冠 CANOPY"}),
            json!({"vector":[0.1,0.5,1.]}),
            json!({"query":"forest","vector":[0.1,0.5,1.]}),
        ] {
            let scan = s.call("rag.search", opt(opts.clone()))?;
            let mut options = opt(opts);
            if options.contains_key("vector") {
                options.insert("ef".into(), json!(180));
            }
            let fast = s.search_index(&index, options, &Budget::default())?;
            assert_eq!(fast.rows.len(), 5);
            for (row, oracle) in fast.rows.iter().zip(scan.rows) {
                assert_eq!(row[0], oracle[0]);
                assert!((row[1].as_f64().unwrap() - oracle[2].as_f64().unwrap()).abs() < 1e-10);
            }
        }
        let mut writer = db.session();
        writer.execute("MATCH (n:Doc {id:1}) SET n.name='update'", Params::new())?;
        let opts = opt(json!({"query":"forest"}));
        assert!(
            writer
                .search_index(&index, opts.clone(), &Budget::default())
                .is_err()
        );
        assert!(writer.open_search_index(&idx, &Budget::default()).is_err());
        assert_eq!(
            s.search_index(&index, opts, &Budget::default())?.rows.len(),
            5
        );
        s.rollback()?;
        writer.execute(
            "MATCH (n:Doc {id:1}) SET n.name='城市调查 forest'",
            Params::new(),
        )?;
    }
    {
        let db = Database::open_read_only(&path)?;
        let s = db.session();
        let index = s.open_search_index(&idx, &Budget::default())?;
        let hits = s.search_index(
            &index,
            opt(json!({"vector":[0.,1.,0.],"ef":12})),
            &Budget::default(),
        )?;
        assert_eq!(hits.rows[0][0], 1);
        assert_eq!(hits.rows[0][3], 1.0);
        let mut damaged = std::fs::read(&idx).unwrap();
        damaged[22] ^= 1;
        std::fs::write(&idx, &damaged).unwrap();
        assert_eq!(
            s.open_search_index(&idx, &Budget::default())
                .err()
                .unwrap()
                .stage,
            "storage"
        );
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(idx).unwrap();
    Ok(())
}
#[test]
fn index_budget_and_scope_are_enforced() -> Result<()> {
    let db = Database::memory();
    seed(&db)?;
    let mut s = db.session();
    assert!(
        s.build_search_index("Doc", &["name"], None, &Budget::new(5, 100))
            .is_err()
    );
    let index = s.build_search_index("Doc", &[], Some("embedding"), &Budget::default())?;
    for q in [
        json!({}),
        json!({"vector":[0,0,0]}),
        json!({"vector":[1]}),
        json!({"query":"no text index"}),
        json!({"query":"x","oops":true}),
    ] {
        assert!(s.search_index(&index, opt(q), &Budget::default()).is_err());
    }
    let budget = Budget::default();
    budget.cancel();
    assert_eq!(
        s.search_index(&index, opt(json!({"vector":[1,0,0]})), &budget)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    s.begin(false)?;
    assert!(
        s.search_index(&index, opt(json!({"vector":[1,0,0]})), &Budget::default())
            .is_err()
    );
    s.rollback()?;
    Ok(())
}

#[test]
fn measured_build_preserves_index_bytes_rankings_and_failures() -> Result<()> {
    let db = Database::memory();
    seed(&db)?;
    let session = db.session();
    let ordinary =
        session.build_search_index("Doc", &["name"], Some("embedding"), &Budget::default())?;
    let (measured, _timing) = session.build_search_index_with_timing(
        "Doc",
        &["name"],
        Some("embedding"),
        &Budget::default(),
    )?;
    let file_a = file("untimed");
    let file_b = file("timed");
    ordinary.save(&file_a)?;
    measured.save(&file_b)?;
    let a = std::fs::read(&file_a).unwrap();
    let b = std::fs::read(&file_b).unwrap();
    std::fs::remove_file(file_a).unwrap();
    std::fs::remove_file(file_b).unwrap();
    assert_eq!(a, b);

    for ef in [10, 64, 180, 256] {
        for options in [
            json!({"query":"forest","topK":10}),
            json!({"vector":[1.,0.,0.],"topK":10,"ef":ef}),
            json!({"query":"forest","vector":[1.,0.,0.],"topK":10,"ef":ef}),
        ] {
            let before =
                session.search_index(&ordinary, opt(options.clone()), &Budget::default())?;
            let after = session.search_index(&measured, opt(options), &Budget::default())?;
            assert_eq!(before, after);
            assert_eq!(after.rows.len(), 10);
        }
    }
    for cancelled in [false, true] {
        let budget = Budget::new(0, 0);
        if cancelled {
            budget.cancel();
        }
        let error = session
            .build_search_index_with_timing("Doc", &["name"], Some("embedding"), &budget)
            .err()
            .unwrap();
        assert_eq!(error.stage, if cancelled { "cancelled" } else { "budget" });
    }
    Ok(())
}

#[test]
fn top_k_ties_and_fusion_match_exhaustive_search() -> Result<()> {
    let db = Database::memory();
    seed(&db)?;
    let mut session = db.session();
    let index =
        session.build_search_index("Doc", &["name"], Some("embedding"), &Budget::default())?;
    // The 135 forest documents tie on BM25. Hybrid ranks must retain the
    // full text channel until fusion, even for k=1.
    for k in [1, 7, 134, 135, 136, 180, 181] {
        for options in [
            json!({"query":"forest","topK":k}),
            json!({"vector":[1.,0.,0.],"topK":k}),
            json!({"query":"forest","vector":[1.,0.,0.],"topK":k}),
        ] {
            let mut request = opt(options);
            let scan = session.call("rag.search", request.clone())?;
            if request.contains_key("vector") {
                request.insert("ef".into(), json!(181));
            }
            let ranked = session.search_index(&index, request, &Budget::default())?;
            assert_eq!(ranked.rows.len(), scan.rows.len());
            for (hit, exact) in ranked.rows.iter().zip(scan.rows) {
                assert_eq!(hit[0], exact[0]);
                assert_eq!(hit[1..], exact[2..5]);
            }
        }
    }
    Ok(())
}

#[test]
fn signed_zero_order_before_truncation_and_in_rank_fusion() -> Result<()> {
    let mut s = Database::memory().session();
    s.execute(
        "CREATE NODE TABLE Doc(id INT64 PRIMARY KEY,name STRING,embedding STRING)",
        Params::new(),
    )?;
    // Physical IDs 1..4. The text-only document offsets all vector positions.
    s.execute(
        "CREATE (:Doc {id:40,name:'echo'}), (:Doc {id:30,embedding:'[-0.0,-1]'}),
                (:Doc {id:20,embedding:'[0,1]'}), (:Doc {id:10,embedding:'[0,1]'})",
        Params::new(),
    )?;
    let b = Budget::default();
    let index = s.build_search_index("Doc", &["name"], Some("embedding"), &b)?;
    // Full-width traversal ties signed zeros. Vector output ranks +0 first,
    // then physical ID. Truncating before the final sort would keep ID 2.
    let top = s.search_index(&index, opt(json!({"vector":[1,0],"ef":3,"topK":1})), &b)?;
    assert_eq!(top.rows.len(), 1);
    assert_eq!(top.rows[0][0], 3);
    assert_eq!(
        top.rows[0][1].as_f64().unwrap().to_bits(),
        0.0_f64.to_bits()
    );

    // RRF uses channel ranks. Text ID 1 and vector ID 2 both rank first.
    let fused = s.search_index(
        &index,
        opt(json!({"query":"echo","vector":[1,0],"ef":3,"topK":2})),
        &b,
    )?;
    assert_eq!(fused.rows.len(), 2);
    assert_eq!(fused.rows[0][0], 1);
    assert_eq!(fused.rows[1][0], 2);
    assert_eq!(fused.rows[0][1], fused.rows[1][1]);
    assert!(fused.rows[0][3].is_null() && fused.rows[1][2].is_null());
    assert_eq!(
        fused.rows[1][3].as_f64().unwrap().to_bits(),
        (-0.0_f64).to_bits()
    );
    Ok(())
}
