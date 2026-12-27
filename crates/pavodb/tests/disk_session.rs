mod support;

use pavodb::{Database, Params, Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use support::Temp;

const CLI: &str = env!("CARGO_BIN_EXE_pavo");
const QUERY: &str = "MATCH (n:V {id:$id}) RETURN n.score AS score";

fn fixture(dir: &Temp) -> std::path::PathBuf {
    let db = dir.0.join("图🦚.pavo");
    let mut s = Database::create_new(&db).unwrap().session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY,score INT64)",
        "CREATE (:V {id:1,score:10}),(:V {id:2,score:20}),(:V {id:3,score:9223372036854775807})",
    ] {
        s.execute(q, Params::new()).unwrap();
    }
    db
}

fn run(db: &Path, write: bool, lines: &str) -> Vec<Value> {
    let mut cmd = Command::new(CLI);
    cmd.arg("--disk-session").arg(db);
    if write {
        cmd.arg("--write");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|s| s.parse().unwrap())
        .collect()
}

fn frames(values: &[Value]) -> String {
    values.iter().map(|v| format!("{v}\n")).collect()
}

fn point(id: i64, pinned: bool) -> Value {
    json!({"op":"query","query":QUERY,"params":{"id":id},"pinned":pinned})
}

fn write() -> Value {
    json!({"op":"set","label":"V","field":"score","updates":[{"key":1,"value":11},{"key":2,"value":22}]})
}

#[test]
fn audited_pin_survives_batch_and_reopen() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let info = json!({"op":"info"});
    let next = json!({"op":"next"});
    let result = run(
        &db,
        true,
        &frames(&[
            info.clone(),
            json!({"op":"pin"}),
            write(),
            write(),
            info,
            point(1, true),
            next.clone(),
            point(2, false),
            next.clone(),
            json!({"op":"unpin"}),
            point(2, true),
        ]),
    );
    assert_eq!(result.len(), 11);
    assert_eq!(result[0]["audits"], 1);
    assert_eq!(result[0]["writable"], true);
    assert_eq!(result[0]["nodes"], 3);
    assert_eq!(result[0]["revision"], 0);
    assert_eq!(result[0]["pinnedRevision"], Value::Null);
    assert_eq!(result[2]["changed"], 2);
    assert_eq!(result[3]["changed"], 0);
    assert_eq!(result[4]["revision"], 1);
    assert_eq!(result[4]["audits"], 1);
    assert_eq!(result[4]["pinnedRevision"], 0);
    assert_eq!(
        result[5],
        json!({"type":"batch","columns":["score"],"rows":[[10]]})
    );
    assert_eq!(result[6], json!({"type":"done","revision":0}));
    assert_eq!(result[7]["rows"], json!([[22]]));
    assert_eq!(result[8]["revision"], 1);
    assert_eq!(result[10]["code"], "protocol");

    let result = run(
        &db,
        false,
        &frames(&[
            write(),
            point(1, false),
            next.clone(),
            point(3, false),
            next,
        ]),
    );
    assert_eq!(result[0]["code"], "transaction");
    assert_eq!(result[1]["rows"], json!([[11]]));
    assert_eq!(result[2]["revision"], 0);
    assert_eq!(result[3]["rows"], json!([[i64::MAX]]));
}

#[test]
fn discard_cancelled_batches_and_reset_each_budget() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let mut small = point(1, false);
    small["steps"] = json!(0);
    let mut invalid = write();
    invalid["updates"][1]["key"] = json!(99);
    let mut plan = point(1, false);
    plan["op"] = json!("explain");
    let result = run(
        &db,
        true,
        &frames(&[
            invalid,
            json!({"op":"query","query":QUERY}),
            small,
            json!({"op":"query","query":"MATCH (n:V) RETURN n.id","batchRows":1}),
            json!({"op":"next"}),
            json!({"op":"cancel"}),
            plan,
            json!({"op":"next"}),
            point(1, false),
            json!({"op":"next"}),
        ]),
    );
    assert_eq!(result.len(), 10);
    assert_eq!(result[0]["type"], "error");
    assert_eq!(result[1]["code"], "bind");
    assert_eq!(result[2]["code"], "budget");
    assert_eq!(result[3]["rows"], json!([[1]]));
    assert_eq!(result[4]["rows"], json!([[2]]));
    assert_eq!(result[5]["code"], "cancelled");
    assert_eq!(
        result[6]["columns"],
        json!(["operator", "detail", "estimatedReads"])
    );
    assert_eq!(result[8]["rows"], json!([[10]]));
    assert_eq!(result[9]["revision"], 0);
}

#[test]
fn duplicated_command_update_parameter_and_ack_are_rejected_before_use() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let result = run(
        &db,
        true,
        r#"{"op":"info","\u006fp":"set","label":"V","field":"score","updates":[{"key":1,"value":22}]}
{"op":"set","label":"V","field":"score","updates":[{"key":1,"value":22},{"key":2,"\u0076alue":1,"value":42}]}
{"op":"query","query":"MATCH (n:V) RETURN n.id","params":{"x":[{"a":1,"a":2}]}}
{"op":"profile","query":"MATCH (n:V) RETURN n.id"}
{"op":"cancel","op":"next"}
{"op":"info"}
{"op":"query","query":"MATCH (n:V) RETURN n.score"}
{"op":"next"}
"#,
    );
    assert_eq!(result.len(), 8);
    for i in [0, 1, 2, 4] {
        assert_eq!(result[i]["code"], "protocol");
    }
    assert_eq!(result[3]["type"], "batch");
    assert_eq!(result[4]["profile"]["complete"], false);
    assert_eq!(result[5]["revision"], 0);
    assert_eq!(result[6]["rows"], json!([[10], [20], [i64::MAX]]));
    assert_eq!(result[7]["type"], "done");
}

#[test]
fn malformed_input_never_reinterpreted_as_a_write() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let mut script = " ".repeat(1 << 20);
    script.push_str(&frames(&[
        write(),
        point(1, false),
        write(),
        json!({"op":"info"}),
    ]));
    script.push_str(&write().to_string());
    let result = run(&db, true, &script);
    assert_eq!(result.len(), 5);
    assert_eq!(result[0]["code"], "protocol");
    assert_eq!(result[1]["type"], "batch");
    assert_eq!(result[2]["code"], "protocol");
    assert_eq!(result[3]["revision"], 0);
    assert_eq!(result[4]["code"], "protocol");
    let result = run(
        &db,
        false,
        &frames(&[point(1, false), json!({"op":"next"})]),
    );
    assert_eq!(result[0]["rows"], json!([[10]]));
}

#[test]
fn version_and_open_validation() {
    let dir = Temp::new();
    let db = dir.0.join("missing");
    let version = Command::new(CLI).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        concat!("pavo ", env!("CARGO_PKG_VERSION"))
    );
    for flags in [
        vec!["--write"],
        vec!["--write", "--write"],
        vec!["--create"],
    ] {
        let out = Command::new(CLI)
            .arg("--disk-session")
            .arg(&db)
            .args(flags)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!db.exists());
    }
}
