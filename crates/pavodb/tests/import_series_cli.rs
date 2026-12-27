//! End-to-end checks for the cumulative, in-memory, read-only preview.
use pavodb::{Budget, BulkNode, Database, ImportMode, ImportStatus, Params, Result, Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

mod support;
use support::Temp;

fn seed(path: &Path) -> Result<()> {
    let db = Database::create_new(path)?;
    let mut session = db.session();
    session.execute(
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, note STRING)",
        Params::new(),
    )?;
    session.execute("CREATE REL TABLE E(FROM V TO V)", Params::new())?;
    let row = BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(1))]),
    };
    assert_eq!(
        db.import_batch(
            "orders",
            1,
            &[row],
            &[],
            ImportMode::Commit,
            &Budget::default()
        )?
        .status,
        ImportStatus::Committed
    );
    Ok(())
}

fn run(path: &Path, input: &str, extra: &[&str]) -> Output {
    let file = path.with_extension("json");
    fs::write(&file, input).unwrap();
    Command::new(env!("CARGO_BIN_EXE_pavo"))
        .arg("--import-series-preview")
        .arg(path)
        .args(["--source", "orders", "--input"])
        .arg(file)
        .args(extra)
        .output()
        .unwrap()
}

fn result(out: Output, success: bool) -> Value {
    assert_eq!(out.status.success(), success, "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1);
    text.parse().unwrap()
}

fn node(sequence: usize, id: usize) -> Value {
    json!({"sequence":sequence,"nodes":[{"label":"V","properties":{"id":id}}],"edges":[]})
}

fn edge(sequence: usize, target: usize) -> Value {
    json!({"sequence":sequence,"nodes":[],"edges":[
        {"label":"E","source":["V",1],"target":["V",target],"properties":{}}
    ]})
}

#[test]
fn shares_a_read_only_snapshot_and_distinguishes_real_and_virtual_receipts() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("只读 series.pavo");
    seed(&path)?;
    let before = fs::read(&path).unwrap();
    let input = json!({"batches":[node(1,1),node(2,2),node(2,2),edge(3,2),
        {"sequence":4,"nodes":[{"label":"V","properties":{"id":2,"note":"修正"}}],"edges":[]}
    ]});
    let reader = Database::open_read_only(&path)?;
    let r = result(run(&path, &input.to_string(), &[]), true);
    assert_eq!(r["position"], 1);
    assert_eq!(r["projectedPosition"], 4);
    let entries = r["batches"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    for (i, (sequence, position, status)) in [
        (1, 1, "duplicate"),
        (2, 2, "ready"),
        (2, 2, "duplicate"),
        (3, 3, "ready"),
        (4, 4, "ready"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(entries[i]["position"], 1);
        assert_eq!(entries[i]["projectedPosition"], position);
        assert_eq!(entries[i]["sequence"], sequence);
        assert_eq!(entries[i]["status"], status);
        assert_eq!(entries[i]["rejections"], json!([]));
    }
    assert_eq!(entries[3]["inserted"], 1);
    assert_eq!(entries[4]["updated"], 1);
    assert_eq!(reader.import_position("orders")?, 1);
    drop(reader);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(
        Database::open_read_only(&path)?.import_position("orders")?,
        1
    );
    Ok(())
}

#[test]
fn rejected_batches_leave_no_partial_rows_and_allow_correction() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("series.pavo");
    seed(&path)?;
    let before = fs::read(&path).unwrap();
    // Neither the node staged in the first batch nor the failed sequence may leak.
    let mut bad = edge(2, 99);
    bad["nodes"] = node(2, 2)["nodes"].take();
    let input = json!({"batches":[bad,edge(3,2),edge(2,2),node(2,2),node(2,99),edge(3,2)]});
    let r = result(run(&path, &input.to_string(), &[]), false);
    let rows = r["batches"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    for i in [0, 1, 2, 4] {
        assert_eq!(rows[i]["status"], "rejected");
        assert_eq!(rows[i]["inserted"], 0);
        assert_eq!(rows[i]["projectedPosition"], if i == 4 { 2 } else { 1 });
    }
    assert_eq!(rows[0]["rejections"][0]["group"], "edge");
    assert_eq!(rows[0]["rejections"][0]["row"], 1);
    assert_eq!(rows[1]["rejections"][0]["group"], "batch");
    assert_eq!(rows[2]["rejections"][0]["message"], "missing endpoint");
    assert_eq!(rows[3]["inserted"], 1);
    assert_eq!(rows[4]["rejections"][0]["group"], "batch");
    assert_eq!(rows[5]["status"], "ready");
    assert_eq!(r["projectedPosition"], 3);
    assert_eq!(r["position"], 1);
    assert_eq!(fs::read(&path).unwrap(), before);
    Ok(())
}

#[test]
fn mixed_endpoint_labels_and_string_keys_survive_input_compaction() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("labels.pavo");
    {
        let db = Database::create_new(&path)?;
        let mut s = db.session();
        for ddl in [
            "CREATE NODE TABLE Person(id STRING PRIMARY KEY)",
            "CREATE NODE TABLE Book(id INT64 PRIMARY KEY)",
            "CREATE REL TABLE Reads(FROM Person TO Book, note STRING)",
        ] {
            s.execute(ddl, Params::new())?;
        }
    }
    let before = fs::read(&path).unwrap();
    let key = "读者 \"一\"\\";
    let edge = json!({"label":"Reads","source":["Person",key],"target":["Book",7],
        "properties":{"note":"初读"}});
    let mut updated = edge.clone();
    updated["properties"]["note"] = json!("重读");
    let mut input = json!({"batches":[
        {"sequence":1,"nodes":[
            {"label":"Person","properties":{"id":key}},
            {"label":"Book","properties":{"id":7}}
        ],"edges":[]},
        {"sequence":2,"nodes":[],"edges":[edge]},
        {"sequence":3,"nodes":[],"edges":[updated]}
    ]});
    let report = result(run(&path, &input.to_string(), &[]), true);
    assert_eq!(report["batches"][1]["inserted"], 1);
    assert_eq!(report["batches"][2]["updated"], 1);
    assert_eq!(report["projectedPosition"], 3);
    // A malformed final endpoint must not publish even the first report.
    input["batches"][2]["edges"][0]["source"] = json!(["", key]);
    let bad = run(&path, &input.to_string(), &[]);
    assert!(!bad.status.success() && bad.stdout.is_empty());
    assert_eq!(fs::read(&path).unwrap(), before);
    Ok(())
}

#[test]
fn malformed_or_resource_exhausted_series_cannot_emit_a_partial_report() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("series.pavo");
    let good = json!({"batches":[node(2,2),edge(3,2)]}).to_string();
    let fails = |body: &str, extra: &[&str]| {
        let out = run(&path, body, extra);
        assert!(
            !out.status.success() && out.stdout.is_empty() && !out.stderr.is_empty(),
            "{out:?}"
        );
    };
    fails(&good, &[]);
    assert!(!path.exists());
    seed(&path)?;
    let before = fs::read(&path).unwrap();
    // A valid JSON u64 outside INT64 is a typed row rejection. A number
    // outside the exact i64/u64 union is malformed input instead.
    let overflow = r#"{"batches":[{"sequence":2,"nodes":[{"label":"V","properties":{"id":9223372036854775808}}],"edges":[]}]}"#;
    let r = result(run(&path, overflow, &[]), false);
    assert_eq!(r["batches"][0]["rejections"][0]["stage"], "constraint");
    assert_eq!(r["projectedPosition"], 1);
    for invalid in [
        r#"{"batches":[]}"#,
        r#"{"batches":[],"batches":[]}"#,
        r#"{"batches":[{"sequence":1,"nodes":[],"edges":[]}],"write":true}"#,
        r#"{"batches":[{"sequence":1,"nodes":[],"edges":[]},{"sequence":2,"nodes":[],"edges":{},"bad":1}]}"#,
        r#"{"batches":[{"sequence":1,"nodes":[],"edges":[]},{"sequence":2,"nodes":[],"edges":{}}]}"#,
        r#"{"batches":[{"sequence":true,"nodes":[],"edges":[]}]}"#,
        r#"{"batches":[{"sequence":-1,"nodes":[],"edges":[]}]}"#,
        r#"{"batches":[{"sequence":2,"nodes":[{"label":"V","properties":{"id":1,"\u0069d":2}}],"edges":[]}]}"#,
        r#"{"batches":[{"sequence":2,"nodes":[{"label":"V","properties":{"id":18446744073709551616}}],"edges":[]}]}"#,
    ] {
        fails(invalid, &[]);
    }
    for args in [
        &["--write"][..],
        &["--sequence", "2"],
        &["--source", "again"],
        &["--max-open-records", "1"],
        &["--max-graph-bytes", "1"],
        &["--max-open-records", "100", "--max-open-records", "200"],
        &["--query-steps", "1"],
        &["--query-bytes", "1"],
        &["--query-bytes", "0"],
    ] {
        fails(&good, args);
    }
    fails(&json!({"batches":vec![node(1,1);65]}).to_string(), &[]);
    let row = json!({"label":"V","properties":{"id":1}});
    let many = json!({"sequence":2,"nodes":vec![row;4096],"edges":[]});
    let mut too_many = many.clone();
    too_many["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"label":"V","properties":{"id":2}}));
    fails(&json!({"batches":[too_many]}).to_string(), &[]);
    let mut parts = vec![many; 16];
    parts.push(node(3, 3));
    let over = json!({"batches":parts}).to_string();
    assert!(over.len() < 4 * 1024 * 1024);
    fails(&over, &[]);
    let padded = format!("{good}{}", " ".repeat(4 * 1024 * 1024 - good.len()));
    result(run(&path, &padded, &["--max-open-records", "100"]), true);
    fails(&(padded + " "), &[]);
    assert_eq!(fs::read(&path).unwrap(), before);
    Ok(())
}

#[test]
fn preview_help_distinguishes_single_and_series_limits() {
    let out = Command::new(env!("CARGO_BIN_EXE_pavo"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    for (prefix, single) in [
        ("pavo --disk-import-preview ", true),
        ("pavo --import-series-preview ", false),
    ] {
        let usage = help.lines().find(|s| s.starts_with(prefix)).expect(prefix);
        for flag in [
            "--source",
            "--input",
            "--max-graph-bytes",
            "--query-steps",
            "--query-bytes",
        ] {
            assert!(usage.contains(flag), "missing {flag} in {usage}");
        }
        assert_eq!(usage.contains("--sequence"), single, "{usage}");
        assert_eq!(usage.contains("--max-open-records"), !single, "{usage}");
    }
}
