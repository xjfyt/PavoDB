use pavodb::{Budget, Database, Params, ProjectedTable, Result, Session, Value, json};
use std::collections::BTreeMap;

fn model() -> Result<Database> {
    let db = Database::memory();
    let mut s = db.session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING, team STRING, secret INT64)",
        "CREATE NODE TABLE Internal(id INT64 PRIMARY KEY)",
        "CREATE REL TABLE E(FROM V TO V, ok BOOLEAN, secret STRING)",
        "CREATE (:Internal {id:8}), (:V {id:1,name:'public',team:'A',secret:42}), (:V {id:2,name:'hidden',team:'B'}), (:V {id:3,name:'visible',team:'A'}), (:V {id:4,name:'last',team:'A'})",
        "MATCH (a:V {id:1}), (b:V {id:2}), (c:V {id:3}), (d:V {id:4}) CREATE (a)-[:E {ok:true,secret:'classified'}]->(c), (c)-[:E {ok:true}]->(d), (a)-[:E {ok:false}]->(d), (a)-[:E {ok:true}]->(b), (b)-[:E {ok:true}]->(d)",
    ] {
        s.execute(q, Params::new())?;
    }
    Ok(db)
}

fn rules() -> BTreeMap<String, ProjectedTable> {
    BTreeMap::from([
        (
            "V".into(),
            ProjectedTable {
                fields: ["id".into(), "name".into()].into(),
                equals: Params::from_iter([("team".into(), json!("A"))]),
            },
        ),
        (
            "E".into(),
            ProjectedTable {
                fields: Default::default(),
                equals: Params::from_iter([("ok".into(), json!(true))]),
            },
        ),
    ])
}

fn read(s: &mut Session, query: &str) -> Result<Value> {
    Ok(json!(s.execute(query, Params::new())?.rows))
}

#[test]
fn scoped_snapshot_precedes_binding_aggregation_and_traversal() -> Result<()> {
    let db = model()?;
    let mut s = db.session();
    s.begin_projected(&rules(), &Budget::default())?;
    assert_eq!(read(&mut s, "CALL pavo.stats()")?, json!([[3, 2, 2, 2]]));
    assert_eq!(
        read(&mut s, "MATCH (v) RETURN v.id ORDER BY v.id")?,
        json!([[1], [3], [4]])
    );
    assert_eq!(read(&mut s, "MATCH (v:V {id:2}) RETURN v")?, json!([]));
    assert_eq!(
        read(
            &mut s,
            "MATCH (s)-[r:E]->(t) RETURN s.id,t.id ORDER BY s.id"
        )?,
        json!([[1, 3], [3, 4]])
    );
    let entities = read(&mut s, "MATCH (s:V {id:1})-[r:E]->(t) RETURN s,r,t")?;
    assert_eq!(
        entities,
        json!([[{"_id":1,"_label":"V","id":1,"name":"public"},
         {"_id":4,"_src":1,"_dst":2,"_label":"E"},
         {"_id":2,"_label":"V","id":3,"name":"visible"}]])
    );
    for q in ["MATCH (v:V) RETURN v.secret", "MATCH (n:Internal) RETURN n"] {
        assert!(s.explain(&s.prepare(q)?, Params::new()).is_err());
    }
    db.session()
        .execute("MATCH (v:V {id:2}) SET v.team='A'", Params::new())?;
    assert_eq!(read(&mut s, "MATCH (v) RETURN count(*)")?, json!([[3]]));
    assert!(s.execute("CREATE (:V {id:5})", Params::new()).is_err());
    s.rollback()?;
    s.begin_projected(&rules(), &Budget::default())?;
    assert_eq!(read(&mut s, "CALL pavo.stats()")?, json!([[4, 4, 2, 2]]));
    s.commit()?;
    assert_eq!(read(&mut s, "CALL pavo.stats()")?, json!([[5, 5, 3, 3]]));
    Ok(())
}

#[test]
fn ledger_catalog_blocks_projection_even_outside_selected_tables() -> Result<()> {
    for label in ["PavoKnowledgeMeta", "pAvOkNoWlEdGeCoMmIt"] {
        let db = model()?;
        let mut s = db.session();
        s.require_ordinary_catalog()?;
        s.execute(
            &format!("CREATE NODE TABLE {label}(id INT64 PRIMARY KEY)"),
            Params::new(),
        )?;
        assert_eq!(s.require_ordinary_catalog().unwrap_err().stage, "forbidden");
        for grant in [rules(), BTreeMap::new()] {
            assert_eq!(
                s.begin_projected(&grant, &Budget::default())
                    .unwrap_err()
                    .stage,
                "forbidden"
            );
            assert!(!s.in_transaction());
        }
        // A trusted owner can still inspect the original database offline.
        assert_eq!(read(&mut s, "MATCH (v:V) RETURN count(*)")?, json!([[4]]));
    }
    Ok(())
}

#[test]
fn strict_grants_cancellation_and_empty_scope() -> Result<()> {
    let mut s = model()?.session();
    for case in 0..5 {
        let mut cfg = rules();
        let table = cfg.get_mut("V").unwrap();
        match case {
            0 => {
                table.fields.remove("id");
            }
            1 => {
                table.fields.insert("typo".into());
            }
            2 => {
                table.equals.insert("team".into(), json!(1));
            }
            3 => {
                table.equals.insert("unknown".into(), json!("A"));
            }
            _ => {
                cfg.remove("V");
            }
        }
        assert_eq!(
            s.begin_projected(&cfg, &Budget::default())
                .unwrap_err()
                .stage,
            "forbidden"
        );
        assert!(!s.in_transaction());
    }
    for b in [Budget::new(16, usize::MAX), Budget::new(usize::MAX, 100)] {
        assert_eq!(s.begin_projected(&rules(), &b).unwrap_err().stage, "budget");
    }
    let b = Budget::default();
    b.cancel();
    assert_eq!(
        s.begin_projected(&rules(), &b).unwrap_err().stage,
        "cancelled"
    );
    s.begin_projected(&BTreeMap::new(), &Budget::default())?;
    assert!(s.begin_projected(&rules(), &Budget::default()).is_err());
    assert_eq!(read(&mut s, "CALL pavo.stats()")?, json!([[0, 0, 0, 0]]));
    Ok(())
}

#[test]
fn call_inspection_uses_parsed_names_not_query_text() -> Result<()> {
    let s = Database::memory().session();
    let calls = s.prepare("call PAVO.stats() UNION CALL show_tables()")?;
    assert_eq!(
        calls.procedures().collect::<Vec<_>>(),
        ["PAVO.stats", "show_tables"]
    );
    let plain = s.prepare("RETURN 'CALL pavo.stats()' AS text")?;
    assert!(plain.procedures().next().is_none());
    Ok(())
}

#[cfg(feature = "analytics")]
#[test]
fn procedures_and_saved_indexes_cannot_reuse_unprojected_snapshot() -> Result<()> {
    let mut s = model()?.session();
    let budget = Budget::default();
    let index = s.build_search_index("V", &["name"], None, &budget)?;
    s.begin_projected(&rules(), &budget)?;
    assert!(s.search_index(&index, Params::new(), &budget).is_err());
    assert_eq!(s.call("algo.degree", Params::new())?.rows.len(), 3);
    let proofs = s.call(
        "ontology.infer",
        Params::from_iter([("transitive".into(), json!(["E"]))]),
    )?;
    assert_eq!(proofs.rows.len(), 1);
    let got = s.call(
        "rag.context",
        Params::from_iter([("query".into(), json!("hidden"))]),
    )?;
    assert!(got.rows.is_empty());
    Ok(())
}
