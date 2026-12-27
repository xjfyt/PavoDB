//! Interactive, half-duplex JSONL over a single local v2 file owner.
//! A batch is provisional until its consumer acknowledges it and sees done.
use pavodb::{
    Budget, DiskProfile, DiskQuery, DiskStatementCache, Error, Output, Params, PointSnapshot,
    PointWriter, RecordReader, Result, StoreOptions, Value, json,
};
use std::io::{self, BufRead, BufWriter, Read, Write};
use std::time::Instant;

const FRAME: usize = 1024 * 1024;
const RESPONSE: usize = 16 * 1024 * 1024;
const STEPS: usize = 2_000_000;
const BYTES: usize = 128 * 1024 * 1024;
const MAX_ROWS: usize = 4096;

fn protocol(message: &str) -> Error {
    Error::new("protocol", message)
}

fn transport(err: io::Error) -> Error {
    Error::new("io", err.to_string())
}

fn object(value: Value) -> Result<Params> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(protocol("expected a JSON object")),
    }
}

fn string(map: &mut Params, name: &str) -> Result<String> {
    match map.remove(name) {
        Some(Value::String(value)) => Ok(value),
        _ => Err(protocol(&format!("expected string {name}"))),
    }
}

fn number(map: &mut Params, name: &str, default: usize) -> Result<usize> {
    match map.remove(name) {
        None => Ok(default),
        Some(n) => n
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| protocol(&format!("expected nonnegative integer {name}"))),
    }
}

fn complete(map: &Params) -> Result<()> {
    if map.is_empty() {
        Ok(())
    } else {
        Err(protocol("unexpected field"))
    }
}

fn budget(map: &mut Params) -> Result<Budget> {
    Ok(Budget::new(
        number(map, "steps", STEPS)?,
        number(map, "bytes", BYTES)?,
    ))
}

// Serialize into bounded scratch space before writing any part of a frame.
// A caller may lower batchRows and restart after an oversized response.
struct Frame(String);

impl std::fmt::Write for Frame {
    fn write_str(&mut self, value: &str) -> std::fmt::Result {
        if value.len() > RESPONSE - self.0.len() {
            return Err(std::fmt::Error);
        }
        self.0.push_str(value);
        Ok(())
    }
}

struct Channel<R, W> {
    input: R,
    output: W,
}

impl<R: BufRead, W: Write> Channel<R, W> {
    fn send(&mut self, frame: Value) -> Result<()> {
        let mut bytes = Frame(String::new());
        std::fmt::write(&mut bytes, format_args!("{frame}"))
            .map_err(|_| Error::new("budget", "response frame exceeds 16 MiB"))?;
        self.output
            .write_all(bytes.0.as_bytes())
            .map_err(transport)?;
        self.output.write_all(b"\n").map_err(transport)?;
        self.output.flush().map_err(transport)
    }

    fn send_error(
        &mut self,
        error: Error,
        commit_unknown: Option<bool>,
        profile: Option<&DiskProfile>,
    ) -> Result<()> {
        // Leave room for worst-case JSON escaping in diagnostics.
        let message = if error.message.len() > RESPONSE / 8 {
            "diagnostic exceeds size limit"
        } else {
            &error.message
        };
        let mut frame = json!({"type":"error","code":error.stage,"message":message});
        if let Some(unknown) = commit_unknown {
            frame["commitUnknown"] = Value::Bool(unknown);
        }
        if let Some(report) = profile {
            frame["profile"] = report.to_json();
            // Even a response serialization error cannot turn a failed
            // exchange into a successfully acknowledged report.
            frame["profile"]["complete"] = Value::Bool(false);
        }
        self.send(frame)
    }

    fn receive(&mut self) -> Result<Option<Params>> {
        let mut raw = Vec::new();
        let len = (&mut self.input)
            .take((FRAME + 1) as u64)
            .read_until(b'\n', &mut raw)
            .map_err(transport)?;
        if len == 0 {
            return Ok(None);
        }
        // Never treat a truncated final write as an accepted request.
        if raw.pop() != Some(b'\n') {
            self.input.skip_until(b'\n').map_err(transport)?;
            return Err(protocol("expected a newline-terminated frame up to 1 MiB"));
        }
        std::str::from_utf8(&raw).map_err(|_| protocol("expected UTF-8"))?;
        pavodb::check_json_integers(&raw).map_err(protocol)?;
        object(pavodb::unique_json(&raw).map_err(|_| protocol("expected JSON with unique fields"))?)
            .map(Some)
    }

    fn deliver(&mut self, batch: Output, budget: &Budget) -> Result<()> {
        // Move each cell into the reply, avoiding an extra copy of a full batch.
        let mut frame = json!({"type":"batch","columns":batch.columns});
        frame["rows"] = Value::Array(batch.rows.into_iter().map(Value::Array).collect());
        self.send(frame)?;
        let mut ack = self
            .receive()?
            .ok_or_else(|| Error::new("io", "disconnected before acknowledgement"))?;
        let op = string(&mut ack, "op")?;
        complete(&ack)?;
        match op.as_str() {
            "next" => Ok(()),
            "cancel" => {
                budget.cancel();
                budget.check()
            }
            _ => Err(protocol("expected next or cancel after each batch")),
        }
    }
}

enum Owner<'a> {
    Read(&'a RecordReader),
    Write(&'a PointWriter),
}

enum View<'a> {
    Read(&'a RecordReader),
    Snapshot(PointSnapshot<'a>),
}

impl View<'_> {
    fn reader(&self) -> &RecordReader {
        match self {
            Self::Read(reader) => reader,
            Self::Snapshot(snapshot) => snapshot,
        }
    }
}

impl<'a> Owner<'a> {
    fn current(&self) -> Result<View<'a>> {
        match self {
            Self::Read(reader) => Ok(View::Read(reader)),
            Self::Write(writer) => writer.snapshot().map(View::Snapshot),
        }
    }
}

enum SessionEnd {
    Eof,
    CommitUnknown,
}

struct Session<'a> {
    owner: Owner<'a>,
    // Redb holds superseded pages until unpin. Keep at most one old view.
    pinned: Option<(u64, View<'a>)>,
    revision: u64,
    open_ms: f64,
    open_audit: Option<Value>,
    cache: Option<DiskStatementCache>,
    options: StoreOptions,
}

impl Session<'_> {
    fn info(&self) -> Result<Value> {
        let view = self.owner.current()?;
        let reader = view.reader();
        let info = reader.info();
        let properties = reader.property_indexes().map(|(table,field,non_null,distinct)|
            json!({"table":table,"field":field,"nonNull":non_null,"distinct":distinct})
        ).collect::<Vec<_>>();
        let mut frame = json!({
            "type":"done","revision":self.revision,"pinnedRevision":self.pinned.as_ref().map(|p| p.0),
            "format":2,"epoch":info.epoch,"nodes":info.nodes,"edges":info.edges,
            "logicalBytes":info.logical_bytes,"writable":matches!(self.owner,Owner::Write(_)),
            "hasIndexes":reader.has_indexes(),"propertyIndexes":properties,
            "openMs":self.open_ms,"audits":1,
            "limits":{"maxGraphBytes":self.options.max_graph_bytes(),"frameBytes":FRAME,"responseBytes":RESPONSE,
                "defaultSteps":STEPS,"defaultBytes":BYTES,"maxBatchRows":MAX_ROWS,
                "maxUpdates":PointWriter::MAX_BATCH_ROWS,"maxPins":1,
                "write":"same-width non-null unindexed non-key INT64 on distinct existing nodes"}
        });
        if let Some(audit) = &self.open_audit {
            frame["openAudit"] = audit.clone();
        }
        if let Some(cache) = &self.cache {
            let s = cache.stats();
            frame["statementCache"] = json!({
                "maxEntries":s.max_entries,"maxBytes":s.max_bytes,
                "entries":s.entries,"bytes":s.bytes,"hits":s.hits,
                "misses":s.misses,"evictions":s.evictions,"skipped":s.skipped,
            });
        }
        Ok(frame)
    }

    fn set(&mut self, mut request: Params) -> Result<Value> {
        let Owner::Write(writer) = self.owner else {
            return Err(Error::new("transaction", "read-only disk session"));
        };
        let label = string(&mut request, "label")?;
        let field = string(&mut request, "field")?;
        let budget = budget(&mut request)?;
        let Some(Value::Array(rows)) = request.remove("updates") else {
            return Err(protocol("expected updates array"));
        };
        complete(&request)?;
        if !(1..=PointWriter::MAX_BATCH_ROWS).contains(&rows.len()) {
            return Err(protocol("expected 1..4096 updates"));
        }
        let mut updates = Vec::with_capacity(rows.len());
        for row in rows {
            let mut fields = object(row)?;
            let key = fields
                .remove("key")
                .ok_or_else(|| protocol("missing key"))?;
            let value = fields
                .remove("value")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| protocol("expected INT64 value"))?;
            complete(&fields)?;
            updates.push((key, value));
        }
        let stats = writer.set_i64_batch(&label, &field, &updates, &budget)?;
        self.revision += u64::from(stats.changed_records != 0);
        Ok(json!({"type":"done","revision":self.revision,
            "changed":stats.changed_records,"encodedBytes":stats.encoded_bytes}))
    }

    fn request(
        &mut self,
        mut request: Params,
        io: &mut Channel<impl BufRead, impl Write>,
        profile: &mut Option<DiskProfile>,
    ) -> Result<Value> {
        let op = string(&mut request, "op")?;
        let mut revision = self.revision;
        match op.as_str() {
            "info" => {
                complete(&request)?;
                return self.info();
            }
            "pin" => {
                complete(&request)?;
                if self.pinned.is_some() {
                    return Err(protocol("snapshot already pinned"));
                }
                self.pinned = Some((revision, self.owner.current()?));
            }
            "unpin" => {
                complete(&request)?;
                self.pinned = None;
            }
            "set" => return self.set(request),
            "query" | "explain" | "profile" => {
                if op == "profile" {
                    *profile = Some(match request.remove("timing") {
                        Some(Value::Bool(true)) => DiskProfile::with_timing(),
                        None | Some(Value::Bool(false)) => DiskProfile::default(),
                        _ => return Err(protocol("expected boolean timing")),
                    });
                }
                let query = string(&mut request, "query")?;
                let params = request
                    .remove("params")
                    .map(object)
                    .transpose()?
                    .unwrap_or_default();
                let batch = number(&mut request, "batchRows", 256)?;
                if !(1..=MAX_ROWS).contains(&batch) {
                    return Err(protocol("expected batchRows in 1..4096"));
                }
                let budget = budget(&mut request)?;
                let current;
                let view = match request.remove("pinned") {
                    None | Some(Value::Bool(false)) => {
                        current = self.owner.current()?;
                        &current
                    }
                    Some(Value::Bool(true)) => {
                        let (previous, snapshot) = self
                            .pinned
                            .as_ref()
                            .ok_or_else(|| protocol("no pinned snapshot"))?;
                        revision = *previous;
                        snapshot
                    }
                    _ => return Err(protocol("expected boolean pinned")),
                };
                complete(&request)?;
                let mut reader = DiskQuery::from_reader(view.reader());
                if let Some(cache) = &self.cache {
                    reader = reader.with_cache(cache);
                }
                if let Some(report) = profile {
                    reader.profile_batches(&query, params, &budget, batch, report, |rows| {
                        io.deliver(rows, &budget)
                    })?;
                    return Ok(
                        json!({"type":"done","revision":revision,"profile":report.to_json()}),
                    );
                } else if op == "explain" {
                    reader
                        .explain_with(&query, params, &budget, |rows| io.deliver(rows, &budget))?;
                } else {
                    reader.execute_batches(&query, params, &budget, batch, |rows| {
                        io.deliver(rows, &budget)
                    })?;
                }
            }
            _ => return Err(protocol("unknown operation")),
        }
        Ok(json!({"type":"done","revision":revision}))
    }

    fn serve(mut self, mut io: Channel<impl BufRead, impl Write>) -> Result<SessionEnd> {
        loop {
            let mut writing = false;
            let mut profile = None;
            let reply = match io.receive() {
                Ok(None) => return Ok(SessionEnd::Eof),
                Ok(Some(request)) => {
                    writing = request.get("op").and_then(Value::as_str) == Some("set");
                    self.request(request, &mut io, &mut profile)
                }
                Err(err) => Err(err),
            };
            if let Err(e) = reply.and_then(|frame| io.send(frame)) {
                if e.stage == "io" {
                    return Err(e);
                }
                // This session is the only writer. Once commit starts, any
                // error seals its current snapshot, even if an old pin lives.
                // Checking the handle does no I/O and never parses diagnostics.
                let unknown =
                    (writing && e.stage == "storage").then(|| self.owner.current().is_err());
                io.send_error(e, unknown, profile.as_ref())?;
                if unknown == Some(true) {
                    return Ok(SessionEnd::CommitUnknown);
                }
            }
        }
    }
}

pub(super) fn run(args: &[String]) -> super::Result<()> {
    let [path, flags @ ..] = args else {
        return Err("--disk-session requires a database".into());
    };
    if path.is_empty() || path == ":memory:" || path.starts_with("--") {
        return Err("expected an existing v2 database path".into());
    }
    let mut write = false;
    let mut profile_open = false;
    let mut cache = None;
    let mut options = None;
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--write" if !write => write = true,
            "--profile-open" if !profile_open => profile_open = true,
            "--statement-cache" if cache.is_none() => cache = Some(DiskStatementCache::default()),
            "--max-graph-bytes" if options.is_none() => {
                options = Some(StoreOptions::new(
                    flags.next().ok_or("missing graph size limit")?.parse()?,
                )?)
            }
            _ => return Err(format!("invalid or duplicate option: {flag}").into()),
        }
    }
    let options = options.unwrap_or_default();
    let budget = Budget::new(usize::MAX, usize::MAX);
    let start = Instant::now();
    let mut audit = None;
    let writer = if write {
        Some(if profile_open {
            let (writer, report) = PointWriter::open_profiled(path, options, &budget)?;
            audit = Some(report);
            writer
        } else {
            PointWriter::open_with_options(path, options, &budget)?
        })
    } else {
        None
    };
    let reader;
    let owner = if let Some(writer) = &writer {
        Owner::Write(writer)
    } else {
        reader = RecordReader::open_with_options(path, options)?;
        if profile_open {
            audit = Some(reader.verify_indexes_profiled(&budget)?);
        } else {
            reader.verify_indexes(&budget)?;
        }
        Owner::Read(&reader)
    };
    let elapsed = start.elapsed();
    let end = Session {
        owner,
        pinned: None,
        revision: 0,
        open_ms: elapsed.as_secs_f64() * 1000.0,
        open_audit: audit.map(|a| super::indexes::audit_summary(&a, elapsed)),
        cache,
        options,
    }
    .serve(Channel {
        input: io::stdin().lock(),
        output: BufWriter::new(io::stdout().lock()),
    })?;
    // serve has dropped any pinned snapshot. Report shutdown errors via
    // process status, never as a second frame for an acknowledged request.
    if let (SessionEnd::Eof, Some(writer)) = (end, writer) {
        writer.close()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_error_frames_distinguish_commit_outcome_from_diagnostics() {
        for status in [None, Some(false), Some(true)] {
            let mut io = Channel {
                input: &[][..],
                output: Vec::new(),
            };
            io.send_error(Error::new("storage", "write failed"), status, None)
                .unwrap();
            let frame: Value = std::str::from_utf8(&io.output).unwrap().parse().unwrap();
            assert_eq!(frame["type"], "error");
            assert_eq!(frame["code"], "storage");
            assert_eq!(frame["message"], "write failed");
            assert_eq!(frame.get("commitUnknown").cloned(), status.map(Value::Bool));
        }
    }

    #[test]
    fn oversized_integer_fails_before_dispatch_and_preserves_the_next_frame() {
        let mut io = Channel {
            input: br#"{"op":"set","updates":[{"key":1,"value":-9223372036854775809}]}
{"op":"info"}
"#
            .as_slice(),
            output: Vec::new(),
        };
        assert_eq!(io.receive().unwrap_err().stage, "protocol");
        assert_eq!(io.receive().unwrap().unwrap()["op"], "info");
    }

    #[test]
    fn oversized_escaped_frame_emits_no_prefix_and_consumes_no_ack() {
        let mut io = Channel {
            input: br#"{"op":"info"}
"#
            .as_slice(),
            output: Vec::new(),
        };
        let batch = Output {
            columns: vec!["value".into()],
            rows: vec![vec![Value::String("\0".repeat(RESPONSE / 6 + 1))]],
        };
        assert_eq!(
            io.deliver(batch, &Budget::default()).unwrap_err().stage,
            "budget"
        );
        assert!(io.output.is_empty());
        assert_eq!(io.receive().unwrap().unwrap()["op"], "info");
        io.send(json!({"type":"done","revision":0})).unwrap();
        assert_eq!(io.output.last(), Some(&b'\n'));
    }
}
