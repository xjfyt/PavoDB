mod support;
use pavodb::{Database, Params, RecordReader, Result, Session, Value, json};

const DDL: &str = "CREATE NODE TABLE Item(
    id INT64 PRIMARY KEY, source STRING NOT NULL, code STRING, version INT64,
    UNIQUE(source,code), UNIQUE(source,version))";
const INSERT: &str = "CREATE (:Item {id:1,source:'a',code:'b|c',version:2}),
                              (:Item {id:2,source:'a|b',code:'c',version:2})";

fn q(s: &mut Session, sql: &str) -> Result<Value> {
    Ok(json!(s.execute(sql, Params::new())?.rows))
}

#[test]
fn final_state_validation_rejects_partial_writes_and_allows_swapping_keys() -> Result<()> {
    let db = Database::memory();
    let mut session = db.session();
    q(&mut session, DDL)?;
    q(&mut session, INSERT)?;
    for sql in [
        "CREATE (:Item {id:3})",
        "CREATE (:Item {id:3,source:'a',code:'b|c'})",
        "CREATE (:Item {id:3,source:'a',code:'z',version:2})",
        "MATCH (n:Item {id:1}) REMOVE n.source",
        "MATCH (n:Item {id:1}) SET n.source='a|b'",
    ] {
        assert_eq!(
            q(&mut session, sql).unwrap_err().stage,
            "constraint",
            "{sql}"
        );
    }
    // Nullable tuples do not collide. Non-null keys are compared as typed fields.
    q(
        &mut session,
        "CREATE (:Item {id:3,source:'a'}), (:Item {id:4,source:'a'})",
    )?;
    session.begin(false)?;
    q(&mut session, "MATCH (n:Item {id:1}) SET n.source='a|b'")?;
    q(&mut session, "MATCH (n:Item {id:2}) SET n.source='a'")?;
    session.commit()?;
    session.begin(false)?;
    q(&mut session, "CREATE (:Item {id:5,source:'a'})")?;
    q(&mut session, "MATCH (n:Item {id:1}) SET n.source='a'")?;
    assert_eq!(session.commit().unwrap_err().stage, "constraint");
    let mut next = db.session();
    next.begin(false)?;
    assert_eq!(
        q(
            &mut next,
            "MATCH (n:Item) RETURN n.id,n.source ORDER BY n.id"
        )?,
        json!([[1, "a|b"], [2, "a"], [3, "a"], [4, "a"]])
    );
    next.rollback()
}

#[test]
fn constrained_catalogue_roundtrips_through_reopen_copy_and_record_reader() -> Result<()> {
    let tmp = support::Temp::new();
    let path = tmp.0.join("约束.pavo");
    let copy = {
        let db = Database::create_new(&path)?;
        let mut s = db.session();
        q(&mut s, DDL)?;
        q(&mut s, INSERT)?;
        db.copy_to(tmp.0.join("snapshot"))?
    };
    for path in [path, copy] {
        assert_eq!(RecordReader::open(&path)?.info().nodes, 2);
        let db = Database::open_existing(&path)?;
        let mut s = db.session();
        assert_eq!(
            q(&mut s, "CALL show_constraints('Item') RETURN *")?,
            json!([
                ["PRIMARY KEY", ["id"]],
                ["NOT NULL", ["source"]],
                ["UNIQUE", ["source", "code"]],
                ["UNIQUE", ["source", "version"]]
            ])
        );
        assert_eq!(
            q(&mut s, "CALL show_tables() RETURN *")?[0][3],
            "pavodb:constraints-v1"
        );
        assert_eq!(
            q(&mut s, "CREATE (:Item {id:8,source:'a',version:2})")
                .unwrap_err()
                .stage,
            "constraint"
        );
    }
    Ok(())
}

#[test]
fn relation_constraints_apply_across_endpoints() -> Result<()> {
    let mut s = Database::memory().session();
    q(&mut s, DDL)?;
    q(&mut s, INSERT)?;
    q(
        &mut s,
        "CREATE REL TABLE Role(FROM Item TO Item, event STRING NOT NULL, role STRING NOT NULL, UNIQUE(event,role))",
    )?;
    let write =
        "MATCH (a:Item {id:1}), (b:Item {id:2}) CREATE (a)-[:Role {event:'e',role:'r'}]->(b)";
    q(&mut s, write)?;
    assert_eq!(q(&mut s, write).unwrap_err().stage, "constraint");
    assert_eq!(
        q(&mut s, "MATCH (a:Item)-[r:Role]->(b:Item) RETURN count(*)")?,
        json!([[1]])
    );
    Ok(())
}

#[test]
fn malformed_or_incompatible_keys_cannot_create_a_table() -> Result<()> {
    let mut s = Database::memory().session();
    for suffix in [
        "UNIQUE(x,x)",
        "UNIQUE(ghost)",
        "UNIQUE(weight)",
        "UNIQUE()",
        "UNIQUE(x,id), UNIQUE(id,x)",
        "UNIQUE(id,id,id,id,id,id,id,id,id)",
    ] {
        assert!(
            q(
                &mut s,
                &format!(
                    "CREATE NODE TABLE N(id INT64 PRIMARY KEY, x STRING, weight DOUBLE, {suffix})"
                )
            )
            .is_err(),
            "{suffix}"
        );
    }
    assert_eq!(q(&mut s, "CALL show_tables() RETURN *")?, json!([]));
    q(
        &mut s,
        "CREATE NODE TABLE N(id INT64 PRIMARY KEY, unique STRING)",
    )?;
    Ok(())
}
