use pavodb::{Value, json};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
mod support;
use support::Temp;

const SETUP: &str =
    ":begin\nCREATE NODE TABLE V(id INT64, PRIMARY KEY(id))\nCREATE (:V {id:1})\n:commit\n";
const QUERY: &str = "MATCH (v:V) RETURN v.id AS id";

impl Temp {
    fn path(&self, name: &str) -> String {
        self.0.join(name).into_os_string().into_string().unwrap()
    }
}

#[test]
fn concurrent_fixtures_keep_distinct_directories() {
    let dirs: Vec<_> = (0..16)
        .map(|_| std::thread::spawn(Temp::new))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|child| child.join().unwrap())
        .collect();
    let paths: std::collections::BTreeSet<_> = dirs.iter().map(|d| &d.0).collect();
    assert_eq!(paths.len(), dirs.len());
    assert!(dirs.iter().all(|d| d.0.is_dir()));
}

fn invoke(args: &[&str], input: &str, success: bool) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pavo"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A rejected open may close stdin before this thread gets scheduled.
    // Always reap the child and check its actual exit code and diagnostic.
    let sent = child.stdin.take().unwrap().write_all(input.as_bytes());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        out.status.code(),
        Some(if success { 0 } else { 1 }),
        "{args:?}: {stdout}, {stderr}"
    );
    if let Err(error) = sent {
        assert!(
            !success
                && error.kind() == std::io::ErrorKind::BrokenPipe
                && stderr.lines().any(|line| line.starts_with("pavo: ")),
            "{args:?}: stdin: {error}, {stderr}"
        );
    }
    if success {
        stdout
    } else {
        assert!(!stderr.is_empty());
        stderr
    }
}

fn run(args: &[&str], input: &str) -> Vec<Value> {
    invoke(args, input, true)
        .lines()
        .map(|line| line.parse().unwrap())
        .collect()
}

#[test]
fn line_protocol_and_introspection() {
    let input = format!(
        "{SETUP}{QUERY}\n:begin read\n:tables\n:schema V\n:stats\n:procedures\n:rollback\n"
    );
    let out = run(&[":memory:"], &input);
    assert_eq!(out.len(), 7);
    assert_eq!(out[2], json!({"columns":["id"],"rows":[[1]]}));
    assert_eq!(out[3]["rows"][0][0], "V");
    assert_eq!(out[4]["rows"][0][1], "id");
    assert_eq!(out[5]["rows"][0][0], 1);
    assert!(
        out[6]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r[0] == "pavo.stats")
    );
}

#[test]
fn script_delimiters_preserve_quoted_text_and_comments() {
    let out = run(
        &["--script"],
        r#"
    // ignore ;
    RETURN/* ;
    */'a;''b' AS `x;y`; RETURN
    "c\";d" AS text; // ignored ;
    RETURN '/* ; */' AS s"#,
    );
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], json!({"columns":["x;y"],"rows":[["a;'b"]]}));
    assert_eq!(out[1]["rows"], json!([["c\";d"]]));
    assert_eq!(out[2]["rows"], json!([["/* ; */"]]));
    for input in ["RETURN 1; /*", "RETURN 'x;", "RETURN `foo;"] {
        assert!(invoke(&["--script"], input, false).contains("unterminated"));
    }
}

#[test]
fn atomic_and_unfinished_writes_roll_back_on_errors() {
    let dir = Temp::new();
    let db = dir.path("test.pavo");
    run(&[&db], SETUP);
    let err = invoke(
        &[&db, "--script", "--atomic"],
        "CREATE (:V {id:2});\nCREATE (:V {id:1});",
        false,
    );
    assert!(
        err.contains("line 2") && err.contains("rolled back"),
        "{err}"
    );
    let err = invoke(&[&db], ":begin\nCREATE (:V {id:3})\n", false);
    assert!(err.contains("uncommitted"));
    invoke(&[&db, "--atomic"], "CREATE (:V {id:4})\n:commit\n", false);
    invoke(
        &[&db, "--script", "--atomic"],
        "CREATE (:V {id:5}); /*",
        false,
    );
    assert_eq!(run(&[&db, "-c", QUERY], "")[0]["rows"], json!([[1]]));
}

#[test]
fn read_only_and_copy_preserve_source() {
    let dir = Temp::new();
    let db = dir.path("test.pavo");
    let target = dir.path("backup");
    invoke(&[&db, "--read-only", "-c", QUERY], "", false);
    assert!(!std::path::Path::new(&db).exists());
    run(&[&db], SETUP);
    let bytes = fs::read(&db).unwrap();
    invoke(&[&db, "--read-only", "-c", "CREATE (:V {id:2})"], "", false);
    run(&[&db, "--read-only", "--atomic"], QUERY);
    invoke(&["--copy", &db, &target], "", true);
    invoke(&["--copy", &db, &target], "", false);
    let copied = dir.path("backup/graph.pavo");
    assert_eq!(
        run(&["--read-only", &copied, "-c", QUERY], "")[0]["rows"],
        json!([[1]])
    );
    assert_eq!(fs::read(&db).unwrap(), bytes);
}

#[test]
fn file_script_and_bound_parameters() {
    let dir = Temp::new();
    let query = dir.path("query.cypher");
    let params = dir.path("params.json");
    fs::write(&query, "RETURN $s AS txt;\nRETURN $x\nAS n;").unwrap();
    fs::write(&params, r#"{"s":"'; RETURN true;","x":42}"#).unwrap();
    let out = run(&["--atomic", "-f", &query, "--params-file", &params], "");
    assert_eq!(out[0]["rows"], json!([["'; RETURN true;"]]));
    assert_eq!(out[1]["rows"], json!([[42]]));
}

#[test]
fn csv_quotes_records_and_table_escapes_controls() {
    let csv = invoke(
        &[
            "--format",
            "csv",
            "--params",
            r#"{"a":"a,\"b\"\nc"}"#,
            "-c",
            "RETURN $a AS a, NULL AS b, '' AS c",
        ],
        "",
        true,
    );
    assert_eq!(csv, "a,b,c\r\n\"a,\"\"b\"\"\nc\",,\"\"\r\n");
    let table = invoke(
        &[
            "--format",
            "table",
            "--params",
            r#"{"s":"图\u001b\n"}"#,
            "-c",
            "RETURN $s AS text",
        ],
        "",
        true,
    );
    assert!(table.contains("图") && table.contains("1 row(s)") && !table.contains('\x1b'));
}

#[test]
fn invalid_options_fail_before_creating_files() {
    let dir = Temp::new();
    let db = dir.path("test.pavo");
    invoke(&[&db, "--format", "tsv"], "", false);
    invoke(&[&db, "--params", "null"], "", false);
    invoke(&[&db, "--script", "-c", "RETURN 1"], "", false);
    invoke(&[&db, "--file", &dir.path("missing.cypher")], "", false);
    invoke(&["--read-only"], "", false);
    assert!(!std::path::Path::new(&db).exists());
    assert!(invoke(&["--help"], "", true).contains(":schema"));
}

#[test]
fn single_statement_inputs_never_execute_prefix_or_discard_suffix() {
    let dir = Temp::new();
    let db = dir.path("test.pavo");
    run(&[&db], SETUP);
    let pair = "CREATE (:V {id:2}); RETURN 3";
    invoke(&[&db, "-c", pair], "", false);
    invoke(&[&db], pair, false);
    invoke(&[&db], &format!("// comment\r{pair}\n"), false);
    assert_eq!(run(&[&db, "-c", QUERY], "")[0]["rows"], json!([[1]]));

    // A bare CR terminates a Cypher line comment even inside one stdin record.
    let input = "// comment\r// next\r\n// header\rRETURN ';' AS s; // tail\n";
    assert_eq!(
        run(&[], input),
        vec![json!({"columns":["s"],"rows":[[";"]]})]
    );
    let out = run(&[&db, "--script", "--atomic"], pair);
    assert_eq!(out.len(), 2);
    assert_eq!(out[1]["rows"], json!([[3]]));
    assert_eq!(
        run(&[&db, "-c", "MATCH (v:V) RETURN count(*)"], "")[0]["rows"],
        json!([[2]])
    );
}

#[test]
fn file_open_modes_fail_closed_and_reopen_only_when_requested() {
    let dir = Temp::new();
    let db = dir.path("test.pavo");
    for flag in ["--create", "--existing"] {
        invoke(&[flag], "", false);
        invoke(&[flag, ":memory:"], "", false);
    }
    invoke(&[&db, "--create", "--existing"], "", false);
    invoke(&[&db, "--read-only", "--create"], "", false);
    invoke(&[&db, "--existing", "-c", QUERY], "", false);
    invoke(&[&db, "--file", &dir.path(".")], "", false);
    assert!(!std::path::Path::new(&db).exists());
    run(&[&db, "--create"], SETUP);
    let before = fs::read(&db).unwrap();
    invoke(&[&db, "--create"], SETUP, false);
    assert_eq!(before, fs::read(&db).unwrap());
    run(&[&db, "--existing", "-c", "CREATE (:V {id:2})"], "");
    let out = run(
        &[
            &db,
            "--existing",
            "--read-only",
            "-c",
            "MATCH (v:V) RETURN count(*)",
        ],
        "",
    );
    assert_eq!(out[0]["rows"], json!([[2]]));
}

#[test]
fn logical_size_limit_applies_to_open_commit_and_copy() {
    let dir = Temp::new();
    let db = dir.path("bounded.pavo");
    let target = dir.path("backup");
    let limit = "--max-graph-bytes";
    for bad in ["", "-1", "0", "4294967297", "256MiB"] {
        invoke(&[&db, limit, bad], "", false);
    }
    invoke(&[&db, limit, "100", limit, "200"], "", false);
    invoke(&[&db, limit], "", false);
    invoke(&[limit, "1"], "", false);
    invoke(&[limit, "1", ":memory:"], "", false);
    assert!(!std::path::Path::new(&db).exists());

    run(&[&db, "--create", limit, "4096"], SETUP);
    // Each command is valid by itself. Commit would exceed the v2 byte limit.
    let batch = "CREATE (:V {id:2}); UNWIND range(3,500) AS i CREATE (:V {id:i});";
    let error = invoke(
        &[&db, "--existing", limit, "4096", "--script", "--atomic"],
        batch,
        false,
    );
    assert!(error.contains("storage"), "{error}");
    for mode in ["--existing", "--read-only"] {
        invoke(&[&db, mode, limit, "1", "-c", QUERY], "", false);
    }
    invoke(&[&db, limit, "1", "-c", QUERY], "", false);
    invoke(&["--copy", &db, &target, limit, "1"], "", false);
    invoke(&["--copy", &db, &target, "-c", QUERY], "", false);
    assert!(!std::path::Path::new(&target).exists());

    invoke(&[limit, "4096", "--copy", &db, &target], "", true);
    let copy = dir.path("backup/graph.pavo");
    assert_eq!(
        run(&[&copy, "--read-only", "-c", QUERY], "")[0]["rows"],
        json!([[1]])
    );
    // Capacity is a handle policy. The same batch succeeds after reopening.
    run(&[&db, "--existing", "--script", "--atomic"], batch);
    assert_eq!(
        run(
            &[&db, "--read-only", "-c", "MATCH (v:V) RETURN count(*)"],
            ""
        )[0]["rows"],
        json!([[500]])
    );
}

#[test]
fn full_open_count_is_checked_before_copy_and_before_cli_work() {
    let temp = Temp::new();
    let file = temp.path("counted.pavo");
    let target = temp.path("bounded-copy");
    let cap = "--max-open-records";
    for args in [
        vec![cap, "-1", &file],
        vec![cap, "0", cap, "1", &file],
        vec![cap, "1", ":memory:"],
        vec![cap, "1"],
        vec![cap, "text", &file],
    ] {
        invoke(&args, "", false);
    }
    assert!(!std::path::Path::new(&file).exists());
    run(&["--create", &file, cap, "0"], SETUP);
    let before = fs::read(&file).unwrap();
    assert!(invoke(&["--read-only", &file, cap, "0", "-c", QUERY], "", false).contains("budget"));
    invoke(&[cap, "0", "--copy", &file, &target], "", false);
    assert!(!std::path::Path::new(&target).exists());
    assert_eq!(fs::read(&file).unwrap(), before);
    for args in [
        vec!["--disk-query", &file, cap, "1", "-c", QUERY],
        vec!["--indexes", "verify", &file, cap, "1"],
        vec!["--records", "info", &file, cap, "1"],
    ] {
        invoke(&args, "", false);
    }
    invoke(
        &[
            cap,
            "1",
            "--copy",
            &file,
            &target,
            "--max-graph-bytes",
            "4096",
        ],
        "",
        true,
    );
    let copied = temp.path("bounded-copy/graph.pavo");
    assert_eq!(
        run(
            &["--max-graph-bytes", "4096", &copied, cap, "1", "-c", QUERY],
            ""
        )[0]["rows"],
        json!([[1]])
    );
}

#[test]
fn snapshot_growth_does_not_publish_unverifiable_backup() -> pavodb::Result<()> {
    let temp = Temp::new();
    let db = pavodb::Database::create_new_with_options(
        temp.path("grow.pavo"),
        pavodb::StoreOptions::default().with_max_open_records(0),
    )?;
    let mut session = db.session();
    session.execute(
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY)",
        pavodb::Params::new(),
    )?;
    session.execute("CREATE (:V {id:1})", pavodb::Params::new())?;
    let dest = temp.0.join("cannot-reopen");
    assert_eq!(db.copy_to(&dest).unwrap_err().stage, "budget");
    assert!(!dest.exists());
    Ok(())
}

#[test]
fn rejected_create_can_exit_before_consuming_the_input_pipe() {
    let dir = Temp::new();
    let db = dir.path("existing.pavo");
    run(&[&db, "--create"], SETUP);
    let before = fs::read(&db).unwrap();
    // Larger than the usual OS pipe. Opening the file fails before the
    // command can run, irrespective of whether the parent sent any bytes.
    let input = format!("CREATE (:V {{id:2}})\n{}", " ".repeat(1 << 20));
    let error = invoke(&[&db, "--create"], &input, false);
    assert!(error.starts_with("pavo: "), "{error}");
    assert_eq!(fs::read(&db).unwrap(), before);
    assert_eq!(
        run(&[&db, "--existing", "-c", QUERY], "")[0]["rows"],
        json!([[1]])
    );
}
