mod support;

use pavodb::{
    Budget, ColumnSource, Database, Params, RecordReader, Result, StoreOptions, TableChange, json,
};

fn empty_table() -> Result<Database> {
    let db = Database::memory();
    db.session().execute(
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, code STRING)",
        Params::new(),
    )?;
    Ok(db)
}

fn add_column(text: &str) -> TableChange {
    TableChange {
        source: "V".into(),
        ddl: "CREATE NODE TABLE Item(id INT64 PRIMARY KEY, code STRING, note STRING NOT NULL)"
            .into(),
        columns: [("note".into(), ColumnSource::Constant(json!(text)))].into(),
    }
}

#[test]
fn empty_tables_charge_constants_and_unchanged_catalogue() -> Result<()> {
    let db = empty_table()?;
    let large = "a".repeat(32 * 1024);
    let small = || Budget::new(1000, 4096);
    db.plan_migration(&[add_column("ok")], &[], &small())?;
    assert!(matches!(
        db.plan_migration(&[add_column(&large)], &[], &small()),
        Err(e) if e.stage == "budget"
    ));
    db.session().execute(
        &format!("CREATE NODE TABLE Other(id INT64 PRIMARY KEY, {large} STRING)"),
        Params::new(),
    )?;
    assert!(matches!(
        db.plan_migration(&[], &[], &small()),
        Err(e) if e.stage == "budget"
    ));
    db.plan_migration(&[add_column(&large)], &[], &Budget::default())?;
    Ok(())
}

#[test]
fn repeated_origins_do_not_hide_dropped_fields_or_unknown_destinations() -> Result<()> {
    let db = empty_table()?;
    let mut change = TableChange {
        source: "V".into(),
        ddl: "CREATE NODE TABLE Item(id INT64 PRIMARY KEY, a STRING, b STRING)".into(),
        columns: ["a", "b"]
            .map(|name| (name.into(), ColumnSource::Field("id".into())))
            .into(),
    };
    let plan = db.plan_migration(std::slice::from_ref(&change), &[], &Budget::default())?;
    assert_eq!(plan.impact()[0].dropped, ["code"]);
    assert_eq!(plan.impact()[0].converted.len(), 2);
    change
        .columns
        .insert("absent".into(), ColumnSource::Field("code".into()));
    assert!(matches!(
        db.plan_migration(&[change], &[], &Budget::default()),
        Err(e) if e.stage == "migration"
    ));
    Ok(())
}

#[test]
fn query_probes_charge_all_parameters_and_union_branches() -> Result<()> {
    let db = Database::memory();
    let text = "a".repeat(32 * 1024);
    for value in [
        json!(text),
        json!({"k": [null, [text]]}),
        json!([vec![0; 4096]]),
    ] {
        let probes = [("RETURN $p", Params::from_iter([("p".into(), value)]))];
        assert!(matches!(
            db.plan_migration(&[], &probes, &Budget::new(10000, 4096)),
            Err(e) if e.stage == "budget"
        ));
        let plan = db.plan_migration(&[], &probes, &Budget::default())?;
        assert!(plan.invalid_queries().is_empty());
    }

    // One plan, one probe and only one of the two UNION branches fit.
    let probes = [("RETURN 1 AS n UNION ALL RETURN 2 AS n", Params::new())];
    assert!(matches!(
        db.plan_migration(&[], &probes, &Budget::new(3, 4096)),
        Err(e) if e.stage == "budget"
    ));
    let invalid = [probes[0].clone(), ("RETURN $missing", Params::new())];
    let plan = db.plan_migration(&[], &invalid, &Budget::default())?;
    assert_eq!(plan.invalid_queries(), [1]);
    Ok(())
}

#[test]
fn insufficient_publication_budget_leaves_no_directory_even_without_rows() -> Result<()> {
    let dir = support::Temp::new();
    let target = dir.0.join("trial");
    let db = empty_table()?;
    let plan = db.plan_migration(&[add_column("ok")], &[], &Budget::default())?;
    for budget in [
        Budget::new(0, 4096),
        Budget::new(100, 0),
        Budget::new(100, 256),
    ] {
        assert_eq!(
            plan.publish_copy(&db, &target, false, &budget)
                .unwrap_err()
                .stage,
            "budget"
        );
        assert!(!target.exists());
    }
    let output = plan.publish_copy(&db, &target, false, &Budget::default())?;
    let reader = RecordReader::open(output)?;
    assert_eq!(reader.info().nodes, 0);
    assert_eq!(reader.schemas().next().unwrap().name, "Item");
    reader.verify_indexes(&Budget::default())
}

#[test]
fn early_and_late_budget_failures_do_not_publish_partial_indexes() -> Result<()> {
    let dir = support::Temp::new();
    let db = empty_table()?;
    db.session()
        .execute("CREATE (:V {id:1,code:'old'})", Params::new())?;
    let original = db.copy_to(dir.0.join("original"))?;
    RecordReader::replace_property_indexes(
        &original,
        StoreOptions::default(),
        &[("V", "code")],
        &Budget::default(),
    )?;
    let source = Database::open_read_only(&original)?;
    let bytes = std::fs::read(&original).unwrap();
    let large = "b".repeat(32 * 1024);
    let plan = source.plan_migration(&[add_column(&large)], &[], &Budget::default())?;
    // The second budget covers reopening the candidate but cannot cover
    // decoding the same 32 KiB row again for the optional index build.
    for (name, cap, staged) in [("before", 4096, false), ("during", 48 * 1024, true)] {
        let target = dir.0.join(name);
        let error = plan
            .publish_copy(&source, &target, false, &Budget::new(1000, cap))
            .unwrap_err();
        assert_eq!(error.stage, "budget");
        assert_eq!(target.exists(), staged);
        assert!(!target.join("graph.pavo").exists());
        assert_eq!(std::fs::read(&original).unwrap(), bytes);
    }
    let output = plan.publish_copy(&source, dir.0.join("retry"), false, &Budget::default())?;
    let reader = RecordReader::open(output)?;
    reader.verify_indexes(&Budget::default())?;
    assert_eq!(
        reader.property_indexes().collect::<Vec<_>>(),
        [("Item", "code", 1, 1)]
    );
    assert_eq!(
        reader
            .get_by_primary_key("Item", &json!(1), &Budget::default())?
            .unwrap()["note"],
        large
    );
    Ok(())
}
