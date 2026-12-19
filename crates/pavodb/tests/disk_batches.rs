mod support;

use pavodb::{
    Budget, Database, DiskQuery, Error, Output, Params, RecordReader, Result, StoreOptions, Value,
    json,
};
use std::{path::Path, process::Command};

fn seed(path: &Path) -> Result<DiskQuery> {
    let mut s = Database::create_new(path)?.session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, groupId INT64, body STRING)",
        "CREATE REL TABLE E(FROM V TO V)",
        "UNWIND range(1,12) AS i CREATE (:V {id:i,groupId:i % 3,body:$body})",
        "MATCH (a:V {id:1}),(b:V {id:2}),(c:V {id:3}) CREATE (a)-[:E]->(b),(a)-[:E]->(c),(a)-[:E]->(b),(a)-[:E]->(a)",
    ] {
        s.execute(
            q,
            Params::from_iter([("body".into(), json!("x".repeat(8192)))]),
        )?;
    }
    drop(s);
    RecordReader::replace_property_indexes(
        path,
        StoreOptions::default(),
        &[("V", "groupId")],
        &Budget::default(),
    )?;
    DiskQuery::open(path)
}

#[test]
fn every_plan_preserves_columns_order_multiplicity_and_empty_results() -> Result<()> {
    let temp = support::Temp::new();
    let file = temp.0.join("批量导出.pavo");
    let disk = seed(&file)?;
    let mut resident = Database::open_read_only(&file)?.session();
    for q in [
        "MATCH (n:V) RETURN n.id AS num,n.groupId",
        "MATCH (n:V) WHERE n.groupId=1 RETURN n.id AS k",
        "MATCH (n:V) WHERE n.id>2 RETURN n.id AS k ORDER BY n.groupId,k DESC SKIP 1 LIMIT 7",
        "MATCH (n:V) WHERE n.id>2 RETURN n.id AS k SKIP 1 LIMIT 7",
        "MATCH (n:V {id:9}) RETURN n.body",
        "MATCH (n:V) WHERE n.id>99 RETURN n",
        "MATCH (n:V) RETURN n LIMIT 0",
        "MATCH (n:V) RETURN count(*)",
        "MATCH (:V {id:1})-[:E]->(b:V) RETURN b.id",
    ] {
        let expected = resident.execute(q, Params::new())?;
        assert_eq!(
            disk.execute(q, Params::new(), &Budget::default())?,
            expected,
            "{q}"
        );
        for size in [1, 2, 3, 5, usize::MAX] {
            let mut received = Vec::new();
            let mut seen = 0;
            disk.execute_batches(q, Params::new(), &Budget::default(), size, |batch| {
                assert_eq!(batch.columns, expected.columns);
                assert_eq!(
                    batch.rows.len(),
                    (expected.rows.len() - received.len()).min(size)
                );
                seen += 1;
                received.extend(batch.rows);
                Ok(())
            })?;
            assert_eq!(
                seen,
                expected.rows.len().div_ceil(size).max(1),
                "{q} {size}"
            );
            assert_eq!(received, expected.rows, "{q} {size}");
        }
    }
    Ok(())
}

const ALL: &str = "MATCH (n:V) RETURN n.id AS k";

#[test]
fn callbacks_stop_before_decoding_the_next_record_and_reader_is_reusable() -> Result<()> {
    let temp = support::Temp::new();
    let disk = seed(&temp.0.join("cancel.pavo"))?;
    let small = || Budget::new(32, 9000);
    for stage in ["cancelled", "consumer", "budget"] {
        let b = small();
        let mut seen = Vec::new();
        // The first wide record fits and the second cannot be decoded.
        let error = disk
            .execute_batches(ALL, Params::new(), &b, 1, |page| {
                seen.push(page);
                match stage {
                    "consumer" => return Err(Error::new(stage, "output closed")),
                    "cancelled" => b.cancel(),
                    _ => (),
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.stage, stage);
        assert_eq!(
            seen,
            [Output {
                columns: vec!["k".into()],
                rows: vec![vec![json!(1)]]
            }]
        );
    }
    let never = |_| -> Result<()> { panic!("unexpected batch") };
    assert_eq!(
        disk.execute_batches(ALL, Params::new(), &small(), 0, never)
            .unwrap_err()
            .stage,
        "bind"
    );
    let b = Budget::default();
    b.cancel();
    assert_eq!(
        disk.execute_batches(ALL, Params::new(), &b, 1, never)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    for q in [
        "MATCH (n:V) RETURN n.id ORDER BY n.id LIMIT 1",
        "MATCH (n:V) RETURN count(*)",
    ] {
        assert_eq!(
            disk.execute_batches(q, Params::new(), &small(), 1, never)
                .unwrap_err()
                .stage,
            "budget"
        );
    }
    let b = small();
    assert_eq!(
        disk.execute_batches(
            "MATCH (n:V) RETURN n.id LIMIT 1",
            Params::new(),
            &b,
            5,
            |_| {
                b.cancel();
                Ok(())
            }
        )
        .unwrap_err()
        .stage,
        "cancelled"
    );
    assert_eq!(
        disk.execute(ALL, Params::new(), &Budget::default())?
            .rows
            .len(),
        12
    );
    Ok(())
}

#[test]
fn command_reports_completion_only_after_every_page_succeeds() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("输出.pavo");
    drop(seed(&db)?);
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_pavo"))
            .arg(&db)
            .args(args)
            .args(["-c", ALL])
            .output()
            .unwrap();
        let rows: Vec<_> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|line| line.parse::<Value>().unwrap())
            .collect();
        (out.status.success(), rows)
    };
    let (ok, rows) = run(&["--disk-query", "--batch-rows", "5"]);
    assert!(ok);
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[0],
        json!({"columns":["k"],"rows":[[1],[2],[3],[4],[5]]})
    );
    assert_eq!(rows[2], json!({"columns":["k"],"rows":[[11],[12]]}));
    assert_eq!(
        rows[3],
        json!({"complete":true,"batchCount":3,"rowCount":12})
    );
    let (ok, rows) = run(&["--disk-query", "--batch-rows", "1", "--query-bytes", "9000"]);
    assert!(!ok);
    assert_eq!(rows, [json!({"columns":["k"],"rows":[[1]]})]);
    for args in [
        &["--batch-rows", "1"][..],
        &["--disk-query", "--batch-rows", "0"],
        &["--disk-query", "--batch-rows", "1", "--explain"],
        &["--disk-query", "--batch-rows", "1", "--format", "csv"],
        &["--disk-query", "--batch-rows", "1", "--format", "table"],
        &["--disk-query", "--batch-rows", "1", "--batch-rows", "2"],
    ] {
        assert_eq!(run(args), (false, vec![]), "{args:?}");
    }
    Ok(())
}
