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
