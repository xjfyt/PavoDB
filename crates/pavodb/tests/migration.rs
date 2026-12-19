mod support;
use pavodb::{Budget, ColumnSource, Database, Params, Result, TableChange, json};
use std::collections::BTreeMap;

fn fixture() -> Result<Database> {
    let db = Database::memory();
    let mut s = db.session();
    for stmt in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, code STRING, note STRING)",
        "CREATE REL TABLE R(FROM V TO V, tag STRING)",
        "CREATE (:V {id:1, code:'123', note:'n'}), (:V {id:2, code:'124', note:'n'})",
        "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:R {tag:'x'}]->(b),(a)-[:R {tag:'x'}]->(b),(a)-[:R {tag:'loop'}]->(a)",
    ] {
        s.execute(stmt, Params::new())?;
    }
    Ok(db)
}

fn change() -> TableChange {
    TableChange {
        source:"V".into(),
        ddl:"CREATE NODE TABLE Item(key INT64 PRIMARY KEY, id STRING, note STRING, active BOOLEAN NOT NULL, UNIQUE(id,active))".into(),
        columns:BTreeMap::from([
            ("key".into(),ColumnSource::Field("code".into())),
            ("active".into(),ColumnSource::Constant(json!(true))),
        ]),
    }
}

#[test]
fn copy_repairs_relationships_and_preserves_old_graph_and_parallel_edges() -> Result<()> {
    let tmp = support::Temp::new();
    let source = fixture()?;
    let sql = "MATCH (a:Item)-[e:R]->(b:Item) RETURN a.key,b.id,e.tag,b.active ORDER BY e.tag";
    let budget = Budget::default();
    let plan = source.plan_migration(&[change()], &[(sql, Params::new())], &budget)?;
    assert_eq!(plan.impact().len(), 2);
    assert!(
        plan.impact()
            .iter()
            .any(|i| i.endpoints_changed && i.rows == 3)
    );
    assert!(plan.impact().iter().any(|i| i.primary_key_changed
        && i.rows == 2
        && i.constraints_changed
        && i.dropped.is_empty()));
    assert!(plan.invalid_queries().is_empty());
    let dest = tmp.0.join("试迁移");
    let path = plan.publish_copy(&source, &dest, false, &budget)?;
    assert!(plan.publish_copy(&source, &dest, false, &budget).is_err());
    let db = Database::open_existing(path)?;
    assert_eq!(
        json!(db.session().execute(sql, Params::new())?.rows),
        json!([
            [123, "1", "loop", true],
            [123, "2", "x", true],
            [123, "2", "x", true]
        ])
    );
    assert_eq!(
        json!(
            source
                .session()
                .execute("MATCH (v:V {id:1}) RETURN v.code", Params::new())?
                .rows
        ),
        json!([["123"]])
    );
    Ok(())
}

#[test]
fn conflicting_or_lossy_changes_and_unreviewed_drops_do_not_publish() -> Result<()> {
    let tmp = support::Temp::new();
    let source = fixture()?;
    let b = Budget::default();
    let mut change = change();
    change.ddl = "CREATE NODE TABLE Item(key INT64 PRIMARY KEY, id STRING, active BOOLEAN)".into();
    let old_query = "MATCH (v:V) RETURN v.id";
    let dir = tmp.0.join("migration");
    let stale = source.plan_migration(&[change.clone()], &[(old_query, Params::new())], &b)?;
    assert_eq!(stale.invalid_queries(), [0]);
    assert!(stale.publish_copy(&source, &dir, true, &b).is_err());
    let drop_plan = source.plan_migration(&[change.clone()], &[], &b)?;
    assert!(drop_plan.impact().iter().any(|i| i.dropped == ["note"]));
    assert!(drop_plan.publish_copy(&source, &dir, false, &b).is_err());
    assert!(!dir.exists());
    assert!(drop_plan.publish_copy(&source, &dir, true, &b)?.exists());
    for code in ["0124", "123"] {
        source.session().execute(
            "MATCH (v:V {id:2}) SET v.code=$code",
            Params::from_iter([("code".into(), json!(code))]),
        )?;
        assert!(source.plan_migration(&[change.clone()], &[], &b).is_err());
    }
    assert_eq!(
        json!(source.session().execute(old_query, Params::new())?.rows),
        json!([[1], [2]])
    );
    Ok(())
}

#[test]
fn stale_cancelled_or_wrong_source_plans_are_rejected() -> Result<()> {
    let tmp = support::Temp::new();
    let dir = tmp.0.join("other");
    let source = fixture()?;
    let b = Budget::default();
    let plan = source.plan_migration(&[change()], &[], &b)?;
    let cancelled = Budget::default();
    cancelled.cancel();
    assert!(plan.publish_copy(&source, &dir, true, &cancelled).is_err());
    assert!(plan.publish_copy(&fixture()?, &dir, true, &b).is_err());
    assert!(
        source
            .plan_migration(&[change()], &[], &Budget::new(2, 16))
            .is_err()
    );
    let mut s = source.session();
    s.begin(false)?;
    assert!(plan.publish_copy(&source, &dir, true, &b).is_err());
    s.execute("CREATE (:V {id:3,code:'99'})", Params::new())?;
    s.commit()?;
    assert!(plan.publish_copy(&source, &dir, true, &b).is_err());
    assert!(!dir.exists());
    Ok(())
}
