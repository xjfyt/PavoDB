use pavodb::{
    Budget, Database, Params,
    RecordKind::{Edge, Node},
    RecordReader, Result, StoreOptions, Value, json,
};
use std::{fs, path::PathBuf, process::Command};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> Result<(Temp, PathBuf)> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let id = std::process::id();
    let root = Temp(std::env::temp_dir().join(format!("pavo-reader-{id}-{nonce}")));
    fs::create_dir(&root.0).unwrap();
    let path = root.0.join("sample.pavo");
    let opts = StoreOptions::new(4096)?;
    let db = Database::create_new_with_options(&path, opts)?;
    assert_eq!(opts, db.options());
    let mut s = db.session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, title STRING)",
        "CREATE REL TABLE E(FROM V TO V)",
        "CREATE (:V {id:4}),(:V {id:3}),(:V {id:2,title:'尾行'})",
        "MATCH (n:V {id:3}) DELETE n",
        "MATCH (a:V {id:4}),(b:V {id:2}) CREATE (a)-[:E]->(b),(a)-[:E]->(a)",
    ] {
        s.execute(q, Params::new())?;
    }
    assert!(RecordReader::open(&path).is_err());
    let copy = db.copy_to(root.0.join("snapshot"))?;
    assert_eq!(RecordReader::open(copy)?.info().nodes, 2);
    Ok((root, path))
}

#[test]
fn bounded_reads_preserve_gaps_endpoints_and_errors() -> Result<()> {
    let (_root, path) = fixture()?;
    let original = fs::read(&path).unwrap();
    {
        let r = RecordReader::open(&path)?;
        let i = r.info();
        assert_eq!((i.nodes, i.edges, i.epoch, i.high_water_mark), (2, 2, 2, 5));
        assert_eq!(r.schemas().count(), 2);
        assert!(Database::open_existing(&path).is_err());
        let budget = Budget::default();
        assert!(r.get(Node, 2, &budget)?.is_none());
        assert!(r.get(Edge, 1, &budget)?.is_none());
        let tail = r
            .scan(Node, 1, &Budget::new(1, 256))?
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0]["title"], "尾行");
        assert_eq!(tail[0], r.get(Node, 3, &budget)?.unwrap());
        assert_eq!(r.scan(Node, u64::MAX, &budget)?.count(), 0);
        assert_eq!(r.get(Edge, 4, &budget)?.unwrap()["_dst"], 3);
        assert_eq!(r.get(Edge, 5, &budget)?.unwrap()["_dst"], 1);
        let short = Budget::new(1, 4096);
        let mut rows = r.scan(Node, 0, &short)?;
        assert_eq!(rows.next().unwrap()?["id"], 4);
        assert_eq!(rows.next().unwrap().unwrap_err().stage, "budget");
        assert!(rows.next().is_none());
        assert_eq!(
            r.get(Node, 1, &Budget::new(1, 1)).unwrap_err().stage,
            "budget"
        );
        let mut rows = r.scan(Edge, 0, &budget)?;
        budget.cancel();
        assert_eq!(rows.next().unwrap().unwrap_err().stage, "cancelled");
    }
    assert!(RecordReader::open_with_options(&path, StoreOptions::new(1)?).is_err());
    assert_eq!(original, fs::read(&path).unwrap());
    assert!(Database::open_existing(&path).is_ok());
    Ok(())
}

#[test]
fn cli_records_stream_and_validate_inputs() -> Result<()> {
    let (_root, path) = fixture()?;
    let run = |kind: &str, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pavo"))
            .args(["--records", kind])
            .arg(&path)
            .args(args)
            .output()
            .unwrap()
    };
    let rows = |kind, args: &[&str]| {
        let output = run(kind, args);
        assert!(
            output.status.success(),
            "{:?}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|s| s.parse::<Value>().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(rows("info", &[])[0]["edges"], 2);
    let resumed = rows("nodes", &["--after", "1", "--limit", "1"]);
    assert_eq!(
        json!(resumed),
        json!([{"_id":3,"_label":"V","id":2,"title":"尾行"}])
    );
    assert_eq!(rows("edges", &["--max-graph-bytes", "4096"]).len(), 2);
    assert!(rows("nodes", &["--limit", "0"]).is_empty());
    assert!(!run("info", &["--after", "1"]).status.success());
    assert!(
        !run("nodes", &["--limit", "1", "--limit", "2"])
            .status
            .success()
    );
    assert!(!run("edges", &["--max-graph-bytes", "1"]).status.success());
    Ok(())
}
