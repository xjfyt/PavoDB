use pavodb::{Budget, BulkNode, Database, ImportMode, ImportStatus, Params, Result, Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

mod support;
use support::Temp;

const ONE: &str = r#"{"nodes":[{"label":"V","properties":{"id":1}}],"edges":[]}"#;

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
    let r = db.import_batch(
        "seed",
        1,
        &[row],
        &[],
        ImportMode::Commit,
        &Budget::default(),
    )?;
    assert_eq!(r.status, ImportStatus::Committed);
    Ok(())
}

fn run(path: &Path, input: &str, source: &str, extra: &[&str]) -> Output {
    let batch = path.with_extension("json");
    fs::write(&batch, input).unwrap();
    Command::new(env!("CARGO_BIN_EXE_pavo"))
        .arg("--disk-import-preview")
        .arg(path)
        .args(["--source", source, "--sequence", "1", "--input"])
        .arg(batch)
        .args(extra)
        .output()
        .unwrap()
}

fn report(out: Output, success: bool) -> Value {
    assert_eq!(out.status.success(), success, "{out:?}");
    String::from_utf8(out.stdout).unwrap().parse().unwrap()
}

#[test]
fn emits_one_report_and_never_advances_position() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("preview.pavo");
    seed(&path)?;
    let before = fs::read(&path).unwrap();
    let mixed = r#"{
        "nodes":[{"label":"V","properties":{"id":1}},
                 {"label":"V","properties":{"id":2,"note":"键:\"值\""}}],
        "edges":[{"label":"E","source":["V",1],"target":["V",2],"properties":{}}]
    }"#;
    for _ in 0..2 {
        let r = report(run(&path, mixed, "来源", &[]), true);
        assert_eq!(
            r,
            json!({
                "status":"ready", "position":0, "inserted":2,
                "updated":0, "unchanged":1, "rejections":[]
            })
        );
    }
    let r = report(run(&path, ONE, "seed", &[]), true);
    assert_eq!(r["status"], "duplicate");
    assert_eq!(r["position"], 1);
    let missing = mixed.replace(r#""target":["V",2]"#, r#""target":["V",3]"#);
    let r = report(run(&path, &missing, "new", &[]), false);
    assert_eq!(r["status"], "rejected");
    assert_eq!(r["position"], 0);
    assert_eq!(r["inserted"], 0);
    assert_eq!(r["unchanged"], 0);
    assert_eq!(
        r["rejections"][0],
        json!({
            "group":"edge", "row":1, "stage":"import", "message":"missing endpoint"
        })
    );
    let r = report(run(&path, mixed, "seed", &[]), false);
    assert_eq!(r["rejections"][0]["group"], "batch");
    assert!(r["rejections"][0]["row"].is_null());
    assert_eq!(r["position"], 1);
    let rows = (1..=4096)
        .map(|id| json!({"label":"V", "properties":{"id":id}}))
        .collect::<Vec<_>>();
    let mut full = json!({"nodes":rows, "edges":[]}).to_string();
    full.extend(std::iter::repeat_n(' ', 4 * 1024 * 1024 - full.len()));
    let r = report(run(&path, &full, "full", &[]), true);
    assert_eq!(r["status"], "ready");
    assert_eq!(r["inserted"], 4095);
    assert_eq!(r["unchanged"], 1);
    assert_eq!(before, fs::read(&path).unwrap());
    Ok(())
}

#[test]
fn invalid_envelopes_options_and_exhausted_budgets_give_no_report() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("preview.pavo");
    let fails = |data: &str, args: &[&str]| {
        let out = run(&path, data, "new", args);
        assert!(
            !out.status.success() && out.stdout.is_empty() && !out.stderr.is_empty(),
            "{out:?}"
        );
    };
    fails(ONE, &[]);
    assert!(!path.exists());
    seed(&path)?;
    let before = fs::read(&path).unwrap();
    for data in [
        r#"{"nodes":[]}"#,
        r#"{"nodes":[],"edges":[],"write":true}"#,
        r#"{"nodes":[],"\u006eodes":[],"edges":[]}"#,
        r#"{"nodes":[{"label":"V","properties":{"id":2,"id":3}}],"edges":[]}"#,
        r#"{"nodes":[{"label":"V","properties":{"id":-9223372036854775809}}],"edges":[]}"#,
        r#"{"nodes":[{"label":"V","properties":{},"other":1}],"edges":[]}"#,
        r#"{"nodes":[],"edges":[{"label":"E","source":["V",1],"target":["V",1.0],"properties":{}}]}"#,
    ] {
        fails(data, &[]);
    }
    let row = json!({"label":"V","properties":{"id":1}});
    fails(&json!({"nodes":vec![row;4097],"edges":[]}).to_string(), &[]);
    fails(&format!("{ONE}{}", " ".repeat(4 * 1024 * 1024)), &[]);
    for args in [
        &["--write"][..],
        &["--sequence", "1"],
        &["--source", "new"],
        &["--max-graph-bytes", "1"],
        &["--query-steps", "1"],
        &["--query-bytes", "1"],
        &["--query-bytes", "0"],
    ] {
        fails(ONE, args);
    }
    assert_eq!(before, fs::read(&path).unwrap());
    Ok(())
}
