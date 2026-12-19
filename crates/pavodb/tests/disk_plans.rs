use pavodb::{
    Budget, Database, DiskQuery, Params, RecordReader, Result, StoreOptions, Value, json,
};
use std::{path::Path, process::Command};
mod support;

fn seed(db: &Path) -> Result<()> {
    let mut s = Database::create_new(db)?.session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64, visible BOOLEAN, name STRING, body STRING)",
        "CREATE NODE TABLE W(id INT64 PRIMARY KEY, score INT64)",
        "CREATE REL TABLE E(FROM V TO V)",
        "CREATE (:W {id:1,score:11}),(:V {id:0})",
        "UNWIND range(1,32) AS i CREATE (:V {id:i,score:i,visible:true,name:'公',body:$body})",
        "CREATE (:V {id:33,score:11,visible:false,name:'私'}),(:V {id:34,score:11,visible:true,name:'公'})",
        "MATCH (a:V {id:1}),(b:V {id:11}) CREATE (a)-[:E]->(b),(a)-[:E]->(b)",
    ] {
        s.execute(
            q,
            Params::from_iter([("body".into(), json!("x".repeat(8192)))]),
        )?;
    }
    Ok(())
}
fn index(db: &Path) -> Result<()> {
    RecordReader::replace_property_indexes(
        db,
        StoreOptions::default(),
        &[("V", "score"), ("V", "visible"), ("V", "name")],
        &Budget::default(),
    )
}

#[test]
fn plans_choose_the_same_access_as_execution_without_exposing_values() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("图.pavo");
    seed(&db)?;
    let query = "MATCH (n:V) WHERE n.score = $score RETURN n.id AS k";
    let params = || Params::from_iter([("score".into(), json!(32))]);
    let small = || Budget::new(16, 9000);
    let old = DiskQuery::open(&db)?;
    assert_eq!(
        old.explain(query, params(), &small())?.rows[0][0],
        "NodeScan"
    );
    assert_eq!(
        old.execute(query, params(), &small()).unwrap_err().stage,
        "budget"
    );
    drop(old);
    index(&db)?;
    let disk = DiskQuery::open(&db)?;
    let plan = disk.explain(query, params(), &small())?;
    assert_eq!(plan.columns, ["operator", "detail", "estimatedReads"]);
    assert_eq!(json!(plan.rows[0]), json!(["PropertySeek", "V.score", 2]));
    assert_eq!(
        json!(disk.execute(query, params(), &small())?.rows),
        json!([[32]])
    );
    let private = "MATCH (n:V) WHERE n.name=$name RETURN n.id ORDER BY n.id DESC LIMIT 2";
    let p = disk.explain(
        private,
        Params::from_iter([("name".into(), json!("机密值"))]),
        &Budget::new(10, 1024),
    )?;
    assert!(!json!(p.rows).to_string().contains("机密值"));
    assert_eq!(
        p.rows
            .iter()
            .map(|row| row[0].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["PropertySeek", "FilteredNodeProjection", "TopK", "Slice"]
    );
    for (q, stage) in [
        ("MATCH (v:V) DELETE v", "transaction"),
        ("MATCH (v:V) RETURN v.bad", "bind"),
        ("MATCH (v:V) RETURN v ORDER BY v.id", "unsupported"),
        ("MATCH (v:V) RETURN v SKIP -1", "execute"),
    ] {
        for err in [
            disk.explain(q, Params::new(), &small()),
            disk.execute(q, Params::new(), &small()),
        ] {
            assert_eq!(err.unwrap_err().stage, stage, "{q}");
        }
    }
    Ok(())
}

#[test]
fn selective_candidates_keep_full_semantics_and_parallel_edges() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("图.pavo");
    seed(&db)?;
    index(&db)?;
    let mut resident = Database::open_read_only(&db)?.session();
    let disk = DiskQuery::open(&db)?;
    for (q, op, detail) in [
        (
            "MATCH (n:V {visible:true,score:11}) RETURN n.id",
            "PropertySeek",
            "V.score",
        ),
        (
            "MATCH (n:V {id:11,score:11}) RETURN n.id",
            "PrimaryKeySeek",
            "V",
        ),
        (
            "MATCH (n:V) WHERE n.score = 11 AND n.visible RETURN n.id",
            "PropertySeek",
            "V.score",
        ),
        (
            "MATCH (n:V) WHERE 11 = n.score RETURN n.id SKIP 1 LIMIT 1",
            "PropertySeek",
            "V.score",
        ),
        (
            "MATCH (n:V) WHERE n.name='不存在' RETURN count(*)",
            "PropertySeek",
            "V.name",
        ),
        (
            "MATCH (n:V) WHERE n.visible=false RETURN count(n.score)",
            "PropertySeek",
            "V.visible",
        ),
        (
            "MATCH (n:V) WHERE n.score=11.0 RETURN n.id",
            "NodeScan",
            "V",
        ),
        (
            "MATCH (n:V) WHERE n.score IS NULL RETURN n.id",
            "NodeScan",
            "V",
        ),
        (
            "MATCH (n:V) WHERE n.score=11 OR n.score=1 RETURN n.id",
            "NodeScan",
            "V",
        ),
        ("MATCH (n:W) WHERE n.score=11 RETURN n.id", "NodeScan", "W"),
        ("MATCH (n) WHERE n.score=11 RETURN n.id", "NodeScan", "*"),
        (
            "MATCH (:V {id:1})-[:E]->(b:V) WHERE b.score=11 RETURN b.id",
            "PrimaryKeySeek",
            "V",
        ),
        (
            "MATCH (n:V) WHERE n.score=11 RETURN n.id LIMIT 0",
            "Empty",
            "",
        ),
    ] {
        let b = Budget::default();
        let plan = disk.explain(q, Params::new(), &b)?;
        assert_eq!(plan.rows[0][0], op, "{q}");
        assert_eq!(plan.rows[0][1], detail, "{q}");
        let expected = resident.execute(q, Params::new())?;
        let result = disk.execute(q, Params::new(), &b)?;
        assert_eq!(result, expected, "{q}");
        if q.contains("[:E]") {
            assert_eq!(plan.rows[1][0], "AdjacencySeek");
            assert_eq!(json!(result.rows), json!([[11], [11]]));
        }
    }
    Ok(())
}

#[test]
fn cli_requires_explicit_disk_mode_for_plan_and_step_budget() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("带空格 table.pavo");
    seed(&db)?;
    index(&db)?;
    let args = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pavo"))
            .arg(&db)
            .args(extra)
            .args(["-c", "MATCH (n:V) WHERE n.score=11 RETURN n.id"])
            .output()
            .unwrap()
    };
    let out = args(&["--disk-query", "--explain"]);
    assert!(out.status.success());
    let plan = String::from_utf8(out.stdout)
        .unwrap()
        .parse::<Value>()
        .unwrap();
    assert_eq!(plan["rows"][0], json!(["PropertySeek", "V.score", 2]));
    for flags in [
        &["--explain"][..],
        &["--query-steps", "1"],
        &["--disk-query", "--query-steps", "0"],
        &["--disk-query", "--query-steps", "1"],
        &[
            "--disk-query",
            "--query-steps",
            "10",
            "--query-steps",
            "100",
        ],
    ] {
        let out = args(flags);
        assert!(!out.status.success() && out.stdout.is_empty(), "{flags:?}");
    }
    Ok(())
}
