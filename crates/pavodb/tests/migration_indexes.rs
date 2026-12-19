mod support;

use pavodb::{
    Budget, ColumnSource, Database, DiskQuery, Params, PropertyIndexAction, RecordReader, Result,
    StoreOptions, TableChange, Value, json,
};

fn field(s: &str) -> ColumnSource {
    ColumnSource::Field(s.to_string())
}

fn change(old: &str, ddl: &str, fields: &[(&str, ColumnSource)]) -> TableChange {
    TableChange {
        source: old.into(),
        ddl: ddl.into(),
        columns: fields
            .iter()
            .map(|(f, c)| (f.to_string(), c.clone()))
            .collect(),
    }
}

fn exec(db: &Database, q: &str) -> Result<Value> {
    Ok(json!(db.session().execute(q, Params::new())?.rows))
}

fn before() -> Result<Database> {
    let db = Database::memory();
    exec(
        &db,
        "CREATE NODE TABLE A(id INT64 PRIMARY KEY, code STRING, x STRING)",
    )?;
    Ok(db)
}

fn indexed_source(dir: &support::Temp) -> Result<Database> {
    let db = before()?;
    exec(&db, "CREATE (:A {id:1,code:'101',x:'a'})")?;
    let path = db.copy_to(dir.0.join("seed"))?;
    RecordReader::replace_property_indexes(
        &path,
        StoreOptions::default(),
        &[("A", "code")],
        &Budget::default(),
    )?;
    Database::open_read_only(path)
}

#[test]
fn resolve_after_checking_utf8_field_lengths() -> Result<()> {
    let dir = support::Temp::new();
    let db = indexed_source(&dir)?;
    let budget = Budget::default();
    let limit = format!("{}a", "标".repeat(341));
    let over = format!("{limit}b");
    assert_eq!(limit.len(), 1024);
    assert_eq!(over.len(), 1025);
    for (n, (name, alias, expected)) in [
        (&limit, None, Some(limit.as_str())),
        (&over, None, None),
        (&limit, Some("short"), None),
        (&over, Some("short"), Some("short")),
        (&limit, Some("code"), Some("code")),
    ]
    .into_iter()
    .enumerate()
    {
        let other = alias.map_or(String::new(), |a| format!(",{a} STRING"));
        let ddl =
            format!("CREATE NODE TABLE NewA(id INT64 PRIMARY KEY,x STRING,`{name}` STRING{other})");
        let mut fields = vec![(name.as_str(), field("code"))];
        if let Some(a) = alias {
            fields.push((a, field("code")));
        }
        let plan = db.plan_migration(&[change("A", &ddl, &fields)], &[], &budget)?;
        let target = dir.0.join(format!("copy-{n}"));
        let Some(indexed) = expected else {
            assert_eq!(plan.index_impact()[0].action, PropertyIndexAction::Unmapped);
            assert_eq!(
                plan.publish_copy(&db, &target, false, &budget)
                    .unwrap_err()
                    .stage,
                "migration"
            );
            assert!(!target.exists());
            continue;
        };
        assert_eq!(
            plan.index_impact()[0].action,
            PropertyIndexAction::Rebuild {
                table: "NewA".into(),
                field: indexed.into()
            }
        );
        let file = plan.publish_copy(&db, &target, false, &budget)?;
        let reader = RecordReader::open(&file)?;
        assert_eq!(
            reader.property_indexes().collect::<Vec<_>>(),
            [("NewA", indexed, 1, 1)]
        );
        reader.verify_indexes(&budget)?;
    }
    Ok(())
}

#[test]
fn optional_table_name_limit_does_not_apply_to_a_primary_key() -> Result<()> {
    let dir = support::Temp::new();
    let db = indexed_source(&dir)?;
    let budget = Budget::default();
    for (n, pk, expected) in [
        (1024, false, "index"),
        (1025, false, "unmapped"),
        (1025, true, "key"),
    ] {
        let label = "a".repeat(n);
        let key = if pk { "code" } else { "id" };
        let ddl =
            format!("CREATE NODE TABLE {label}(id INT64,x STRING,code STRING,PRIMARY KEY({key}))");
        let plan = db.plan_migration(&[change("A", &ddl, &[])], &[], &budget)?;
        let target = dir.0.join(format!("trial-{expected}"));
        match &plan.index_impact()[0].action {
            PropertyIndexAction::Rebuild { table, field } => {
                assert_eq!(expected, "index");
                assert_eq!(table, &label);
                assert_eq!(field, "code");
            }
            PropertyIndexAction::Unmapped => {
                assert_eq!(expected, "unmapped");
                assert!(plan.publish_copy(&db, &target, false, &budget).is_err());
                assert!(!target.exists());
                continue;
            }
            PropertyIndexAction::PrimaryKey { table, field } => {
                assert_eq!(expected, "key");
                assert_eq!(table, &label);
                assert_eq!(field, "code");
            }
        }
        let file = plan.publish_copy(&db, &target, false, &budget)?;
        let reader = RecordReader::open(&file)?;
        reader.verify_indexes(&budget)?;
        let id = if pk { json!("101") } else { json!(1) };
        assert_eq!(
            reader.get_by_primary_key(&label, &id, &budget)?.unwrap()["code"],
            "101"
        );
        assert_eq!(reader.property_indexes().count(), usize::from(!pk));
    }
    Ok(())
}

#[test]
fn swap_rename_preserves_identity_and_indexes() -> Result<()> {
    let dir = support::Temp::new();
    let db = before()?;
    for query in [
        "CREATE NODE TABLE B(id STRING PRIMARY KEY,code STRING)",
        "CREATE REL TABLE R(FROM A TO B,FROM B TO A,k STRING NOT NULL,UNIQUE(k))",
        "CREATE (:A {id:1,code:'101',x:'a'}),(:A {id:2,code:'102',x:'b'}),(:B {id:'1',code:'9'})",
        "MATCH (a:A {id:1}),(b:B {id:'1'}) CREATE (a)-[:R {k:'a'}]->(b),(a)-[:R {k:'b'}]->(b),(b)-[:R {k:'c'}]->(a)",
    ] {
        exec(&db, query)?;
    }
    let oldq = "MATCH (a:A)-[r:R]->(b:B) RETURN id(a),a.id,id(r),r.k,id(b),b.id ORDER BY r.k";
    let oldrows = exec(&db, oldq)?;
    let path = db.copy_to(dir.0.join("old"))?;
    let budget = Budget::default();
    RecordReader::replace_property_indexes(
        &path,
        StoreOptions::default(),
        &[("A", "code"), ("B", "code"), ("A", "x")],
        &budget,
    )?;
    let source = Database::open_read_only(&path)?;
    let oldbytes = std::fs::read(&path).unwrap();
    let changes = [
        change(
            "A",
            "CREATE NODE TABLE B(id INT64 PRIMARY KEY,code INT64 NOT NULL,x STRING,UNIQUE(code))",
            &[],
        ),
        change(
            "B",
            "CREATE NODE TABLE A(id STRING PRIMARY KEY,reading STRING)",
            &[("reading", field("code"))],
        ),
    ];
    // Renaming only A would collide with B. Both moves together are valid.
    assert!(matches!(
        source.plan_migration(&changes[..1], &[], &budget),
        Err(e) if e.stage == "migration"
    ));
    let newq = "MATCH (a:B)-[r:R]->(b:A) RETURN id(a),a.id,id(r),r.k,id(b),b.id ORDER BY r.k";
    let plan = source.plan_migration(&changes, &[(newq, Params::new())], &budget)?;
    assert!(plan.invalid_queries().is_empty());
    let newfile = plan.publish_copy(&source, dir.0.join("new"), false, &budget)?;
    {
        let r = RecordReader::open(&newfile)?;
        r.verify_indexes(&budget)?;
        assert_eq!(
            r.property_indexes().collect::<Vec<_>>(),
            [
                ("B", "code", 2, 2),
                ("A", "reading", 1, 1),
                ("B", "x", 2, 2)
            ]
        );
        let rows = r
            .seek_property("B", "code", &json!(101), 0, &budget)?
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["_id"], oldrows[0][0]);
        let s = Database::open_read_only(&newfile)?;
        assert_eq!(exec(&s, newq)?, oldrows);
        assert_eq!(
            exec(&s, "MATCH (a:A)-[r:R]->(b:B) RETURN a.id,r.k,b.id")?,
            json!([["1", "c", 1]])
        );
        let q = "MATCH (n:B) WHERE n.code = 101 RETURN n.id,n.x";
        assert_eq!(
            json!(
                DiskQuery::open(&newfile)?
                    .execute(q, Params::new(), &budget)?
                    .rows
            ),
            exec(&s, q)?
        );
        assert_eq!(
            exec(&s, "CALL show_connection('R') RETURN *")?,
            json!([["B", "A"], ["A", "B"]])
        );
    }
    {
        let d = Database::open_existing(&newfile)?;
        let mut s = d.session();
        s.begin(false)?;
        s.execute("MATCH (n:B {id:2}) SET n.code=101", Params::new())?;
        assert_eq!(s.commit().unwrap_err().stage, "constraint");
        assert_eq!(exec(&d, newq)?, oldrows);
        s.begin(false)?;
        s.execute("MATCH (n:B {id:2}) SET n.code=103", Params::new())?;
        s.rollback()?;
        assert_eq!(
            exec(&d, "MATCH (n:B {id:2}) RETURN n.code")?,
            json!([[102]])
        );
        s.begin(false)?;
        s.execute("MATCH (n:B {id:1}) SET n.code=102", Params::new())?;
        s.execute("MATCH (n:B {id:2}) SET n.code=101", Params::new())?;
        s.commit()?;
    }
    let r = RecordReader::open(&newfile)?;
    r.verify_indexes(&budget)?;
    let hits = r
        .seek_property("B", "code", &json!(101), 0, &budget)?
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], json!(2));
    assert_eq!(oldbytes, std::fs::read(&path).unwrap());
    assert_eq!(exec(&source, oldq)?, oldrows);
    RecordReader::open(&path)?.verify_indexes(&budget)?;
    Ok(())
}
