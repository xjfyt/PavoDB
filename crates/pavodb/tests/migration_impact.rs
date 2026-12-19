use pavodb::{Budget, ColumnSource, Database, Params, Result, TableChange, json};

#[test]
fn primary_key_change_depends_on_name_type_and_origin() -> Result<()> {
    let db = Database::memory();
    let mut session = db.session();
    for q in [
        "CREATE NODE TABLE A(id INT64 PRIMARY KEY,alt INT64)",
        "CREATE (:A {id:1,alt:1})",
    ] {
        session.execute(q, Params::new())?;
    }

    // Values can be identical on every current row and still have different origins.
    let field = |name: &str| ColumnSource::Field(name.into());
    for (name, ty, source, changed) in [
        ("id", "INT64", None, false),
        ("id", "INT64", Some(field("id")), false),
        ("id", "STRING", None, true),
        ("id", "STRING", Some(field("id")), true),
        ("id", "INT64", Some(field("alt")), true),
        ("id", "INT64", Some(ColumnSource::Constant(json!(1))), true),
        ("key", "INT64", Some(field("id")), true),
    ] {
        let change = TableChange {
            source: "A".into(),
            ddl: format!("CREATE NODE TABLE B({name} {ty} PRIMARY KEY,alt INT64)"),
            columns: source
                .into_iter()
                .map(|value| (name.into(), value))
                .collect(),
        };
        let plan = db.plan_migration(std::slice::from_ref(&change), &[], &Budget::default())?;
        assert_eq!(plan.impact().len(), 1);
        let impact = &plan.impact()[0];
        assert_eq!(impact.rows, 1);
        assert_eq!(impact.primary_key_changed, changed, "{change:?}");
    }
    Ok(())
}
