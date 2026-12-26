//! Protocol regression cases. No partial batch is a terminal success.
mod support;

use pavodb::{Database, Params, Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use support::Temp;

const QUERY: &str = "MATCH (n:V) RETURN n.score AS score";
const POINT: &str = "MATCH (n:V {id:$id}) RETURN n.score AS score";

fn fixture(temp: &Temp) -> PathBuf {
    let db = temp.0.join("统计🦚.pavo");
    let mut s = Database::create_new(&db).unwrap().session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY,score INT64)",
        "CREATE (:V {id:1,score:10}),(:V {id:2,score:20}),(:V {id:3,score:9223372036854775807})",
    ] {
        s.execute(q, Params::new()).unwrap();
    }
    db
}

fn run(db: &Path, args: &[&str], requests: &[Value]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pavo"));
    for arg in args {
        if *arg == "<db>" {
            cmd.arg(db);
        } else {
            cmd.arg(arg);
        }
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = child.stdin.take().unwrap();
        for v in requests {
            writeln!(input, "{v}").unwrap();
        }
    }
    child.wait_with_output().unwrap()
}

fn frames(out: Output) -> Vec<Value> {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| line.parse().unwrap())
        .collect()
}

#[test]
fn materialized_and_paged_cli_only_add_measurements_when_requested() {
    let temp = Temp::new();
    let db = fixture(&temp);
    let original = std::fs::read(&db).unwrap();
    let base = ["--disk-query", "<db>", "-c", QUERY];
    let query = |flags: &[&str]| run(&db, &[&base[..], flags].concat(), &[]);
    let ordinary = frames(query(&[]));
    assert_eq!(
        ordinary,
        [json!({"columns":["score"],"rows":[[10],[20],[i64::MAX]]})]
    );
    let measured = frames(query(&["--profile"]));
    assert_eq!(measured[0]["rows"], ordinary[0]["rows"]);
    assert_eq!(measured[0]["profile"]["complete"], true);
    assert!(measured[0]["profile"]["timing"].is_null());
    assert!(measured[0]["openNs"].is_u64());
    let standard = frames(query(&["--batch-rows", "2"]));
    let timed = frames(query(&["--profile", "--timing", "--batch-rows", "2"]));
    assert_eq!(&timed[..2], &standard[..2]);
    assert_eq!(timed.len(), 3);
    let done = &timed[2];
    assert_eq!(done["complete"], true);
    assert_eq!(done["rowCount"], 3);
    assert_eq!(done["batchCount"], 2);
    assert_eq!(done["profile"]["batches"], 2);
    assert_eq!(done["profile"]["operators"][0]["actualReads"], 3);
    assert!(done["profile"]["timing"]["lastRowNs"].is_u64());
    let error = query(&["--profile", "--query-steps", "1"]);
    assert!(!error.status.success() && error.stdout.is_empty());
    let text = String::from_utf8(error.stderr).unwrap();
    let frame: Value = text.trim().strip_prefix("pavo: ").unwrap().parse().unwrap();
    assert_eq!(frame["code"], "budget");
    assert!(frame["openNs"].is_u64());
    assert_eq!(frame["profile"]["complete"], false);
    for invalid in [
        &["--timing"][..],
        &["--profile", "--explain"],
        &["--profile", "--format", "csv"],
        &["--profile", "--profile"],
        &["--profile", "--timing", "--timing"],
    ] {
        assert!(!query(invalid).status.success());
    }
    assert!(
        !run(&db, &["--indexes", "rebuild", "<db>", "--profile"], &[])
            .status
            .success()
    );
    assert!(
        !run(&db, &["<db>", "-c", QUERY, "--profile"], &[])
            .status
            .success()
    );
    assert_eq!(std::fs::read(&db).unwrap(), original);
}

#[test]
fn open_audit_is_reported_once_and_unrelated_operations_keep_their_shape() {
    let temp = Temp::new();
    let db = fixture(&temp);
    let check = ["--indexes", "verify", "<db>"];
    assert_eq!(
        frames(run(&db, &check, &[])),
        [json!({"operation":"verify","ok":true})]
    );
    let out = frames(run(&db, &["--indexes", "verify", "<db>", "--profile"], &[]));
    let audit = &out[0]["openAudit"];
    assert_eq!(audit["primaryKeys"], 3);
    assert_eq!(audit["outgoingKeys"], 0);
    assert!(audit["openNs"].as_u64().unwrap() >= audit["auditNs"].as_u64().unwrap());
    let info = json!({"op":"info"});
    let session = ["--disk-session", "<db>"];
    let old = frames(run(&db, &session, std::slice::from_ref(&info)));
    assert!(old[0].get("openAudit").is_none());
    let point = json!({"op":"profile","query":POINT,"params":{"id":1}});
    let next = json!({"op":"next"});
    let out = frames(run(
        &db,
        &["--disk-session", "<db>", "--profile-open", "--write"],
        &[
            info.clone(),
            json!({"op":"pin"}),
            json!({"op":"set","label":"V","field":"score","updates":[{"key":1,"value":11}]}),
            json!({"op":"profile","query":POINT,"params":{"id":1},"pinned":true}),
            next.clone(),
            point,
            next,
            info,
        ],
    ));
    assert_eq!(out.len(), 8);
    assert_eq!(out[0]["openAudit"]["nodes"], 3);
    assert_eq!(out[7]["openAudit"], out[0]["openAudit"]);
    assert_eq!(out[7]["audits"], 1);
    for (start, revision, score) in [(3, 0, 10), (5, 1, 11)] {
        assert_eq!(
            out[start],
            json!({"type":"batch","columns":["score"],"rows":[[score]]})
        );
        let done = &out[start + 1];
        assert_eq!(done["revision"], revision);
        assert_eq!(done["profile"]["operators"][0]["nodeRecords"], 1);
        assert_eq!(done["profile"]["complete"], true);
    }
}

#[test]
fn session_cancellation_miss_and_failures_reset_for_next_request() {
    let temp = Temp::new();
    let db = fixture(&temp);
    let next = json!({"op":"next"});
    let out = frames(run(
        &db,
        &["--disk-session", "<db>", "--profile-open"],
        &[
            json!({"op":"profile","timing":1,"query":QUERY}),
            json!({"op":"query","timing":true,"query":QUERY}),
            json!({"op":"profile","query":POINT}),
            json!({"op":"profile","query":QUERY,"steps":0}),
            json!({"op":"profile","query":"CREATE (:V {id:4})"}),
            json!({"op":"profile","query":QUERY,"batchRows":1,"timing":true}),
            next.clone(),
            json!({"op":"cancel"}),
            json!({"op":"profile","query":POINT,"params":{"id":7},"timing":true}),
            next.clone(),
            json!({"op":"query","query":POINT,"params":{"id":3}}),
            next,
        ],
    ));
    assert_eq!(out.len(), 12);
    for (frame, code) in out
        .iter()
        .zip(["protocol", "protocol", "bind", "budget", "transaction"])
    {
        assert_eq!(frame["code"], code);
        if code != "protocol" {
            assert_eq!(frame["profile"]["complete"], false);
            assert_eq!(frame["profile"]["batches"], 0);
        }
    }
    assert_eq!(out[5]["rows"], json!([[10]]));
    assert_eq!(out[6]["rows"], json!([[20]]));
    assert_eq!(out[7]["code"], "cancelled");
    let cancelled = &out[7]["profile"];
    assert_eq!(cancelled["complete"], false);
    assert_eq!(cancelled["rows"], 2);
    assert_eq!(cancelled["batches"], 2);
    assert_eq!(cancelled["operators"][0]["actualReads"], 2);
    assert!(cancelled["timing"]["consumerNs"].is_u64());
    assert_eq!(out[8]["rows"], json!([]));
    let miss = &out[9]["profile"];
    assert_eq!(miss["complete"], true);
    assert_eq!(miss["rows"], 0);
    assert_eq!(miss["batches"], 1);
    assert!(miss["timing"]["firstRowNs"].is_null());
    assert_eq!(miss["operators"][0]["actualReads"], 1);
    assert_eq!(miss["operators"][0]["nodeRecords"], 0);
    assert_eq!(out[10]["rows"], json!([[i64::MAX]]));
    assert_eq!(out[11], json!({"type":"done","revision":0}));
}
