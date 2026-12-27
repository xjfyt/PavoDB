//! PavoDB's local CLI. The legacy stdin protocol still uses one statement per line.
#[path = "pavo/disk_import.rs"]
mod disk_import;
#[path = "pavo/disk_session.rs"]
mod disk_session;
#[path = "pavo/format.rs"]
mod format;
#[path = "pavo/indexes.rs"]
mod indexes;
#[path = "pavo/records.rs"]
mod records;
#[path = "pavo/script.rs"]
mod script;

use format::Format;
use pavodb::{
    Budget, Database, DiskProfile, DiskQuery, Params, Session, StoreOptions, Value, json,
};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, IsTerminal, Read, Write};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const HELP: &str = r#"pavo [OPTIONS] [DATABASE.pavo | :memory:]
pavo [--max-graph-bytes N] [--max-open-records N] --copy SOURCE NEW_DIRECTORY
pavo --disk-session DATABASE [--write] [--profile-open] [--statement-cache] [--max-graph-bytes N]
pavo --disk-import-preview DATABASE --source NAME --sequence N --input BATCH.json [--max-graph-bytes N] [--query-steps N] [--query-bytes N]
pavo --import-series-preview DATABASE --source NAME --input SERIES.json [--max-graph-bytes N] [--max-open-records N] [--query-steps N] [--query-bytes N]
pavo --disk-query DATABASE -c QUERY [--explain | --profile [--timing]] [--batch-rows N] [--query-steps N] [--query-bytes N]
pavo --records info|nodes|edges DATABASE [--after ID] [--limit N] [--max-graph-bytes N]
pavo --indexes verify DATABASE [--profile] [--max-graph-bytes N] [--query-bytes N]
pavo --indexes rebuild DATABASE [--max-graph-bytes N] [--query-bytes N]
pavo --indexes rebuild DATABASE [--property TABLE FIELD ... | --clear-properties]

  --create             Create a new database, failing if the path exists
  --existing           Open an existing database, never create on a typo
  --read-only          Open an existing database without writing or recovery
  --version            Print package version and exit
  --disk-session       Audited local v2 JSONL session, read-only unless --write
  --profile-open       Include the initial audit in disk-session info replies
  --statement-cache    Keep parsed disk-session queries (16 entries, 1 MiB)
  --disk-import-preview  Preview one insert-only batch on a closed, indexed v2 file
  --import-series-preview  Load a read-only graph and preview up to 64 batches in sequence
  --input FILE         UTF-8 JSON, 4 MiB per file, 4096 rows per batch, 65536 rows per series
  --disk-query         Read-only v2 MATCH subset with -c, no full-load fallback
  --explain            Show the disk plan without visiting records
  --profile            Report actual work with --disk-query or --indexes verify (JSON)
  --timing             With --profile, also measure first/last row, callback and elapsed time
  --batch-rows N       Emit JSON batches followed by a completion record on success
  --query-steps N      Cumulative work budget for disk query or import preview (default 2000000)
  --indexes            Verify all v2 index keys, or exclusively rebuild from records
  --property T FIELD   Replace the entire optional equality index set (repeatable)
  --clear-properties   Remove all optional property indexes during rebuild
  --query-bytes N      Budget for disk query or import preview (128 MiB) or --indexes (unlimited)
  --max-graph-bytes N  Limit v2 logical value bytes on open and commit (default 256 MiB)
  --max-open-records N  Bound node and edge count on full v2 open only (default unlimited)
  -c, --execute QUERY  Execute one Cypher statement
  -f, --file PATH      Execute a UTF-8, semicolon-delimited script
  --script             Read a semicolon-delimited script from stdin
  --params JSON        Bind a JSON object to all queries
  --params-file PATH   Read the JSON object from a file (up to 4 MiB)
  --format FORMAT      json (one object per statement), csv or table
  --atomic             Commit the entire input as one transaction on success
  -h, --help           Print usage and exit

Without a path, use a temporary in-memory database. A writable path may be
created. Piped input defaults to JSON output and one statement per line.
The terminal uses tables and semicolons. A script may omit the last semicolon.
Use --script or -f for multiple statements on one line. -c and the default
line protocol reject extra statements before running any part of that input.
Each statement is limited to 1 MiB. CSV is raw data with a header per result.

Commands on separate lines:
  :tables  :stats  :procedures  :schema TABLE  :explain QUERY  :help  :quit
  :begin  :begin read  :commit  :rollback
Transactions cannot be nested. A script error or unfinished transaction exits
with failure. Prior commits remain. With --atomic, output is provisional until
successful exit. Do not include manual transaction commands with --atomic."#;

enum Source {
    Stdin,
    Script,
    File(File),
    Execute(String),
}

#[derive(Default)]
struct Options {
    path: Option<String>,
    copy: Option<(String, String)>,
    store: Option<StoreOptions>,
    max_open_records: Option<u64>,
    disk_query: bool,
    explain: bool,
    profile: bool,
    timing: bool,
    query_steps: Option<usize>,
    batch_rows: Option<usize>,
    query_bytes: Option<usize>,
    source: Option<Source>,
    params: Option<Params>,
    format: Option<Format>,
    create: bool,
    existing: bool,
    read_only: bool,
    atomic: bool,
}

fn bind(input: &str) -> Result<Params> {
    if input.len() > 4 * 1024 * 1024 {
        return Err("parameters exceed 4 MiB".into());
    }
    pavodb::check_json_integers(input.as_bytes())?;
    match pavodb::unique_json(input.as_bytes())? {
        Value::Object(values) => Ok(values),
        _ => Err("expected a JSON parameter object".into()),
    }
}

fn once<T>(slot: &mut Option<T>, value: T, message: &str) -> Result<()> {
    if slot.replace(value).is_some() {
        return Err(message.into());
    }
    Ok(())
}

impl Options {
    fn parse(args: Vec<String>) -> Result<Self> {
        let mut opts = Self::default();
        let mut args = args.into_iter();
        let mut positional = false;
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .ok_or_else(|| format!("missing argument to {arg}"))
            };
            match if positional { "" } else { arg.as_str() } {
                "--" => positional = true,
                "--copy" => once(&mut opts.copy, (value()?, value()?), "use only one --copy")?,
                "--disk-query" => opts.disk_query = true,
                "--explain" => opts.explain = true,
                "--profile" if !opts.profile => opts.profile = true,
                "--timing" if !opts.timing => opts.timing = true,
                "--batch-rows" => {
                    let rows = value()?
                        .parse::<std::num::NonZeroUsize>()
                        .map_err(|_| "expected a positive --batch-rows value")?;
                    once(
                        &mut opts.batch_rows,
                        rows.get(),
                        "use only one --batch-rows",
                    )?;
                }
                "--query-steps" => {
                    let steps = value()?
                        .parse::<std::num::NonZeroUsize>()
                        .map_err(|_| "expected a positive --query-steps value")?;
                    once(
                        &mut opts.query_steps,
                        steps.get(),
                        "use only one --query-steps",
                    )?;
                }
                "--query-bytes" => {
                    let bytes = value()?
                        .parse::<std::num::NonZeroUsize>()
                        .map_err(|_| "expected a positive --query-bytes value")?;
                    once(
                        &mut opts.query_bytes,
                        bytes.get(),
                        "use only one --query-bytes",
                    )?;
                }
                "--max-open-records" => {
                    let records = value()?.parse().map_err(|_| "invalid --max-open-records")?;
                    once(
                        &mut opts.max_open_records,
                        records,
                        "use only one --max-open-records",
                    )?;
                }
                "--max-graph-bytes" => {
                    let bytes = value()?.parse().map_err(|_| "invalid --max-graph-bytes")?;
                    once(
                        &mut opts.store,
                        StoreOptions::new(bytes)?,
                        "use only one --max-graph-bytes",
                    )?;
                }
                "--create" => opts.create = true,
                "--existing" => opts.existing = true,
                "--read-only" => opts.read_only = true,
                "--atomic" => opts.atomic = true,
                "-c" | "--execute" | "-f" | "--file" | "--script" => {
                    let source = match arg.as_str() {
                        "--script" => Source::Script,
                        "-c" | "--execute" => Source::Execute(value()?),
                        _ => {
                            let file = File::open(value()?)?;
                            if file.metadata()?.is_dir() {
                                return Err("--file cannot be a directory".into());
                            }
                            Source::File(file)
                        }
                    };
                    once(&mut opts.source, source, "use only one input source")?;
                }
                "--params" | "--params-file" => {
                    let mut input = value()?;
                    if arg == "--params-file" {
                        let file = File::open(&input)?;
                        input.clear();
                        file.take(4 * 1024 * 1024 + 1).read_to_string(&mut input)?;
                    }
                    once(
                        &mut opts.params,
                        bind(&input)?,
                        "use only one parameter object",
                    )?;
                }
                "--format" => {
                    let format = match value()?.as_str() {
                        "json" => Format::Json,
                        "table" => Format::Table,
                        "csv" => Format::Csv,
                        _ => return Err("expected --format json, csv or table".into()),
                    };
                    once(&mut opts.format, format, "use only one output format")?;
                }
                s if s.starts_with('-') => return Err(format!("unknown option {s}").into()),
                _ => once(&mut opts.path, arg, "supply only one database path")?,
            }
        }
        if let Some(records) = opts.max_open_records {
            if opts.disk_query {
                return Err("--max-open-records is only for full opens".into());
            }
            opts.store = Some(
                opts.store
                    .unwrap_or_default()
                    .with_max_open_records(records),
            );
        }
        if opts.query_bytes.is_some() && !opts.disk_query {
            return Err("--query-bytes requires --disk-query".into());
        }
        if (opts.explain || opts.query_steps.is_some()) && !opts.disk_query {
            return Err("--explain and --query-steps require --disk-query".into());
        }
        if opts.timing && !opts.profile {
            return Err("--timing requires --profile".into());
        }
        if opts.profile
            && (!opts.disk_query
                || opts.explain
                || !matches!(opts.format, None | Some(Format::Json)))
        {
            return Err("--profile requires --disk-query JSON output without --explain".into());
        }
        if opts.batch_rows.is_some()
            && (!opts.disk_query
                || opts.explain
                || !matches!(opts.format, None | Some(Format::Json)))
        {
            return Err("--batch-rows requires --disk-query JSON output without --explain".into());
        }
        if opts.disk_query {
            if opts.copy.is_some() || opts.atomic || opts.create {
                return Err("--disk-query conflicts with --copy, --atomic and --create".into());
            }
            if matches!(opts.path.as_deref(), None | Some("" | ":memory:")) {
                return Err("--disk-query requires an existing v2 file path".into());
            }
        }
        if let Some((source, target)) = &opts.copy {
            if opts.source.is_some()
                || opts.params.is_some()
                || opts.format.is_some()
                || opts.path.is_some()
                || opts.atomic
                || opts.create
                || opts.existing
                || opts.read_only
            {
                return Err("--copy accepts only --max-graph-bytes and --max-open-records".into());
            }
            if [source, target].iter().any(|path| {
                matches!(
                    path.as_str(),
                    "" | ":memory:"
                        | "--max-graph-bytes"
                        | "--max-open-records"
                        | "--disk-query"
                        | "--disk-import-preview"
                        | "--import-series-preview"
                        | "--query-bytes"
                        | "--query-steps"
                        | "--batch-rows"
                        | "--explain"
                        | "--profile"
                        | "--profile-open"
                        | "--statement-cache"
                        | "--timing"
                        | "--indexes"
                )
            }) {
                return Err("--copy requires a file and a new directory".into());
            }
            return Ok(opts);
        }
        if opts.create && (opts.existing || opts.read_only) {
            return Err("--create conflicts with --existing and --read-only".into());
        }
        if (opts.create || opts.existing || opts.read_only || opts.store.is_some())
            && matches!(opts.path.as_deref(), None | Some("" | ":memory:"))
        {
            return Err(
                "--create, --existing, --read-only and file limits require a file path".into(),
            );
        }
        Ok(opts)
    }
}

struct Shell<W> {
    session: Session,
    read_only: bool,
    atomic: bool,
    params: Params,
    format: Format,
    writer: W,
}

impl<W: Write> Shell<W> {
    fn execute(&mut self, statement: &str) -> Result<()> {
        let out = match statement {
            ":begin" | ":begin read" | ":commit" | ":rollback" => {
                if self.atomic {
                    return Err("manual transaction commands conflict with --atomic".into());
                }
                match statement {
                    ":commit" => self.session.commit()?,
                    ":rollback" => self.session.rollback()?,
                    _ => self
                        .session
                        .begin(self.read_only || statement == ":begin read")?,
                }
                return Ok(());
            }
            ":help" => {
                eprintln!("{HELP}");
                return Ok(());
            }
            ":stats" => self.session.call("pavo.stats", Params::new())?,
            ":tables" => self.session.call("pavo.tables", Params::new())?,
            ":procedures" => self.session.call("pavo.procedures", Params::new())?,
            s if s.starts_with(":explain ") => {
                let prepared = self.session.prepare(s[9..].trim())?;
                self.session.explain(&prepared, self.params.clone())?
            }
            s if s.starts_with(":schema ") => {
                let name = s[8..].trim();
                self.session.execute(
                    "CALL table_info($table) RETURN *",
                    Params::from_iter([("table".into(), Value::from(name))]),
                )?
            }
            s if s.starts_with(':') => return Err("unknown command, see :help".into()),
            query => self.session.execute(query, self.params.clone())?,
        };
        self.format.write(&mut self.writer, out)?;
        self.writer.flush()?;
        Ok(())
    }

    fn run(&mut self, source: Source, terminal: bool) -> Result<()> {
        let stdin = io::stdin();
        if self.atomic {
            self.session.begin(self.read_only)?;
        }
        match source {
            Source::Execute(query) => self.execute(query.trim())?,
            Source::File(file) => self.input(BufReader::new(file), true, false)?,
            Source::Script => self.input(stdin.lock(), true, false)?,
            Source::Stdin => self.input(stdin.lock(), terminal, terminal)?,
        }
        if self.atomic {
            self.session.commit()?;
        } else if self.session.in_transaction() {
            self.session.rollback()?;
            return Err("uncommitted transaction rolled back".into());
        }
        Ok(())
    }

    fn input(&mut self, mut input: impl BufRead, script: bool, terminal: bool) -> Result<()> {
        let mut buffer = script::Buffer::default();
        let mut line = String::new();
        let mut n = 0usize;
        loop {
            if terminal {
                eprint!(
                    "{}",
                    if buffer.is_empty() {
                        "pavo> "
                    } else {
                        " ...> "
                    }
                );
            }
            line.clear();
            if input.by_ref().take(1_048_579).read_line(&mut line)? == 0 {
                break;
            }
            n += 1;
            if line.trim_end_matches(['\r', '\n']).len() > 1_048_576 || line.len() == 1_048_579 {
                return Err(format!("line {n}: input line exceeds 1 MiB").into());
            }
            let trimmed = line.trim();
            // The lexer also ends a // comment at CR. A read_line() can
            // contain more tokens after that CR, even before the first LF.
            if buffer.is_empty()
                && (trimmed.is_empty()
                    || !script
                        && trimmed.starts_with("//")
                        && trimmed.split('\r').all(|fragment| {
                            let fragment = fragment.trim();
                            fragment.is_empty() || fragment.starts_with("//")
                        }))
            {
                continue;
            }
            if buffer.is_empty() && trimmed == ":quit" {
                if !terminal || self.atomic {
                    return Err(format!(
                        "line {n}: :quit is only available in the non-atomic terminal"
                    )
                    .into());
                }
                break;
            }
            let had_tx = self.session.in_transaction();
            let result = if !script || (buffer.is_empty() && trimmed.starts_with(':')) {
                self.execute(trimmed)
            } else {
                buffer.push(&line, |query| self.execute(query))
            };
            if let Err(err) = result {
                if !terminal || self.atomic || had_tx || self.session.in_transaction() {
                    return Err(format!("line {n}: {err}").into());
                }
                eprintln!("line {n}: {err}");
                buffer = script::Buffer::default();
            }
        }
        if !buffer.is_empty() {
            if terminal {
                return Err("incomplete terminal input, missing ';'".into());
            }
            buffer
                .finish(|query| self.execute(query))
                .map_err(|e| format!("line {n}: {e}"))?;
        }
        Ok(())
    }
}

fn run() -> Result<()> {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().map_err(|_| "arguments must be UTF-8"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if matches!(args.as_slice(), [flag] if flag == "--help" || flag == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    if matches!(args.as_slice(), [flag] if flag == "--version") {
        println!("pavo {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.first().is_some_and(|s| s == "--disk-import-preview") {
        return disk_import::run(disk_import::Mode::Disk, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "--import-series-preview") {
        return disk_import::run(disk_import::Mode::Series, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "--disk-session") {
        return disk_session::run(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "--records") {
        return records::run(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "--indexes") {
        return indexes::run(&args[1..]);
    }
    let opts = Options::parse(args)?;
    let store = opts.store.unwrap_or_default();
    if let Some((source, target)) = opts.copy {
        let output = Database::open_read_only_with_options(source, store)?.copy_to(target)?;
        println!("{}", output.display());
        return Ok(());
    }
    let source = opts.source.unwrap_or(Source::Stdin);
    let terminal = matches!(source, Source::Stdin) && io::stdin().is_terminal();
    let format = opts
        .format
        .unwrap_or(if terminal && io::stdout().is_terminal() {
            Format::Table
        } else {
            Format::Json
        });
    let path = opts.path.as_deref().unwrap_or(":memory:");
    if opts.disk_query {
        let Source::Execute(query) = source else {
            return Err("--disk-query requires one statement via -c or --execute".into());
        };
        let start = opts.profile.then(std::time::Instant::now);
        let db = DiskQuery::open_with_options(path, store)?;
        let open_ns = start.map(|t| u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX));
        let budget = Budget::new(
            opts.query_steps.unwrap_or(2_000_000),
            opts.query_bytes.unwrap_or(128 * 1024 * 1024),
        );
        let params = opts.params.unwrap_or_default();
        let mut writer = BufWriter::new(io::stdout().lock());
        if opts.profile {
            let mut profile = if opts.timing {
                DiskProfile::with_timing()
            } else {
                DiskProfile::default()
            };
            let mut result = json!({});
            let status = if let Some(size) = opts.batch_rows {
                db.profile_batches(query.trim(), params, &budget, size, &mut profile, |batch| {
                    format.write(&mut writer, batch).and_then(|_| writer.flush())
                        .map_err(|e| pavodb::Error::new("output", e.to_string()))
                }).map(|()| {
                    result = json!({"complete":true, "rowCount":profile.rows, "batchCount":profile.batches});
                })
            } else {
                db.profile(query.trim(), params, &budget, &mut profile)
                    .map(|output| {
                        result["columns"] = Value::from(output.columns);
                        result["rows"] =
                            Value::Array(output.rows.into_iter().map(Value::Array).collect());
                    })
            };
            if let Err(e) = status {
                return Err(json!({"code":e.stage,"message":e.message,"openNs":open_ns,"profile":profile.to_json()}).to_string().into());
            }
            result["profile"] = profile.to_json();
            result["openNs"] = json!(open_ns);
            writeln!(writer, "{result}")?;
            writer.flush()?;
            return Ok(());
        }
        if let Some(size) = opts.batch_rows {
            let mut batches = 0_u64;
            let mut rows = 0_u64;
            db.execute_batches(query.trim(), params, &budget, size, |batch| {
                batches += 1;
                rows += batch.rows.len() as u64;
                format
                    .write(&mut writer, batch)
                    .and_then(|_| writer.flush())
                    .map_err(|e| pavodb::Error::new("output", e.to_string()))
            })?;
            writeln!(
                writer,
                "{}",
                pavodb::json!({"complete":true,"batchCount":batches,"rowCount":rows})
            )?;
            writer.flush()?;
            return Ok(());
        }
        let result = if opts.explain {
            db.explain(query.trim(), params, &budget)?
        } else {
            db.execute(query.trim(), params, &budget)?
        };
        format.write(&mut writer, result)?;
        writer.flush()?;
        return Ok(());
    }
    let db = if path == ":memory:" {
        Database::memory()
    } else if opts.read_only {
        Database::open_read_only_with_options(path, store)?
    } else if opts.create {
        Database::create_new_with_options(path, store)?
    } else if opts.existing {
        Database::open_existing_with_options(path, store)?
    } else {
        Database::open_with_options(path, store)?
    };
    let mut shell = Shell {
        session: db.session(),
        params: opts.params.unwrap_or_default(),
        atomic: opts.atomic,
        read_only: db.is_read_only(),
        format,
        writer: BufWriter::new(io::stdout().lock()),
    };
    let result = shell.run(source, terminal);
    if result.is_err() && shell.session.in_transaction() {
        shell.session.rollback()?;
        eprintln!("transaction rolled back");
    }
    result
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("pavo: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[test]
fn json_integer_tokens_are_checked_before_binding_cli_parameters() {
    assert!(bind(r#"{"x":-9223372036854775809}"#).is_err());
    assert!(bind(r#"{"x":[18446744073709551616]}"#).is_err());
    assert_eq!(
        bind(r#"{"x":-9223372036854775808}"#).unwrap()["x"],
        i64::MIN
    );
    assert!(bind(r#"{"x":[18446744073709551616e-2]}"#).is_ok());
    let zeros = bind(r#"{"x":[0,-0,-0.0]}"#).unwrap();
    assert!(zeros["x"][0].is_i64());
    assert!(zeros["x"][1].is_f64());
    assert!(zeros["x"][2].is_f64());
}
