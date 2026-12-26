//! Local process boundary. One session and at most one outstanding result.
//! All output on stdout is protocol traffic.

mod cache;

use cache::Cache;
use pavodb::{Database, Error, Output, Params, Prepared, Result, Session, StoreOptions};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, Read, Write};
use std::num::NonZeroUsize;
use std::sync::Arc;

const MAX_LINE: usize = 4 * 1024 * 1024;
const REUSABLE_LINE: usize = 64 * 1024;
const MAX_RESULT: usize = 16 * 1024 * 1024;
const MAX_PLANS: usize = 64;

fn protocol(message: &str) -> Error {
    Error::new("protocol", message)
}

#[derive(Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Command {
    Open {
        path: String,
        cache_queries: Option<bool>,
        max_graph_bytes: Option<u64>,
        #[serde(default)]
        existing: bool,
        #[serde(default)]
        missing_parameters_as_null: bool,
        #[serde(default)]
        read_only: bool,
        #[serde(default)]
        ordinary_only: bool,
    },
    Begin {
        #[serde(default)]
        read_only: bool,
    },
    Commit {},
    Rollback {},
    Prepare {
        query: String,
    },
    ClosePrepared {
        handle: u64,
    },
    CacheStats {},
    ClearCache {},
    Execute {
        query: Option<String>,
        handle: Option<u64>,
        #[serde(default)]
        params: Params,
        page_size: Option<NonZeroUsize>,
    },
    Fetch {
        page_size: Option<NonZeroUsize>,
    },
    Cancel {},
    Close {},
}

#[derive(Default, Serialize)]
struct Page {
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
    more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<u64>,
}

struct Cursor {
    columns: Vec<String>,
    rows: VecDeque<Vec<Value>>,
    size: usize,
}

impl Cursor {
    fn page(&mut self) -> Page {
        if self.size >= self.rows.len() {
            // Also the common, unpaged case. Move both containers into
            // the reply instead of collecting a second vector of rows.
            return Page {
                columns: std::mem::take(&mut self.columns),
                rows: std::mem::take(&mut self.rows).into(),
                ..Page::default()
            };
        }
        let rows = self.rows.drain(..self.size).collect();
        // Release the backing allocation of delivered row slots between
        // requests. Shrinking geometrically keeps total copying linear.
        if self.rows.capacity() > 4096 && self.rows.len() <= self.rows.capacity() / 4 {
            self.rows.shrink_to_fit();
        }
        Page {
            columns: self.columns.clone(),
            rows,
            more: true,
            handle: None,
        }
    }
}

// Count encoded bytes without allocating another copy of a materialized result.
struct Limit(usize);

impl Write for Limit {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other("result too large"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn bounded(output: Output) -> Result<Output> {
    serde_json::to_writer(Limit(MAX_RESULT), &(&output.columns, &output.rows))
        .map_err(|_| Error::new("budget", "encoded result exceeds 16 MiB"))?;
    Ok(output)
}

struct Handle {
    plan: Arc<Prepared>,
    bytes: usize,
}

struct Connection {
    session: Session,
    plans: BTreeMap<u64, Handle>,
    cache: Cache,
    prepared_bytes: usize,
    pending: Option<Cursor>,
    rollback_only: bool,
}

impl Connection {
    fn open(
        path: String,
        existing: bool,
        read_only: bool,
        cache_queries: bool,
        max_graph_bytes: Option<u64>,
    ) -> Result<Self> {
        if path.is_empty() {
            return Err(protocol("empty database path"));
        }
        if (existing || read_only || max_graph_bytes.is_some()) && path == ":memory:" {
            return Err(Error::new("storage", "existing regular file required"));
        }
        let options = max_graph_bytes
            .map(StoreOptions::new)
            .transpose()?
            .unwrap_or_default();
        let database = if read_only {
            Database::open_read_only_with_options(&path, options)?
        } else if existing {
            Database::open_existing_with_options(&path, options)?
        } else if path == ":memory:" {
            Database::memory()
        } else {
            Database::open_with_options(path, options)?
        };
        Ok(Self {
            session: database.session(),
            plans: BTreeMap::new(),
            cache: Cache::new(cache_queries),
            prepared_bytes: 0,
            pending: None,
            rollback_only: false,
        })
    }

    fn fetch(&mut self, size: Option<NonZeroUsize>) -> Result<Page> {
        let cursor = self
            .pending
            .as_mut()
            .ok_or_else(|| protocol("no pending result"))?;
        if let Some(size) = size {
            cursor.size = size.get();
        }
        let page = cursor.page();
        if !page.more {
            self.pending = None;
        }
        Ok(page)
    }

    fn execute(
        &mut self,
        query: Option<String>,
        handle: Option<u64>,
        params: Params,
        page_size: Option<NonZeroUsize>,
    ) -> Result<Page> {
        let plan = match (query, handle) {
            (Some(text), None) => self.cache.plan(&self.session, text)?,
            (None, Some(id)) => self
                .plans
                .get(&id)
                .map(|h| Arc::clone(&h.plan))
                .ok_or_else(|| protocol("unknown prepared handle"))?,
            _ => return Err(protocol("execute requires exactly one of query and handle")),
        };
        // Check the entire encoded result before autocommit, including later pages.
        let auto_write = plan.is_write() && !self.session.in_transaction();
        if auto_write {
            self.session.begin(false)?;
        }
        let output = match self.session.run(&plan, params).and_then(bounded) {
            Ok(output) => output,
            Err(error) => {
                if auto_write && self.session.in_transaction() {
                    self.session.rollback()?;
                }
                return Err(error);
            }
        };
        if auto_write {
            self.session.commit()?;
        }
        self.pending = Some(Cursor {
            columns: output.columns,
            rows: output.rows.into(),
            size: page_size.map_or(usize::MAX, NonZeroUsize::get),
        });
        self.fetch(None)
    }

    fn prepare(&mut self, query: String, last_handle: &mut u64) -> Result<Page> {
        let bytes = query.len();
        if self.plans.len() >= MAX_PLANS || self.prepared_bytes + bytes > MAX_LINE {
            return Err(Error::new("budget", "prepared statement limit reached"));
        }
        let handle = last_handle
            .checked_add(1)
            .ok_or_else(|| protocol("handle space exhausted"))?;
        let plan = Arc::new(self.session.prepare(&query)?);
        self.plans.insert(handle, Handle { plan, bytes });
        *last_handle = handle;
        self.prepared_bytes += bytes;
        Ok(Page {
            handle: Some(handle),
            ..Page::default()
        })
    }

    fn complete_statement(&mut self, result: Result<Page>) -> Result<Page> {
        // Syntax and protocol result-size checks can fail outside Session::run.
        // A failed statement must not let preceding writes commit by accident.
        if let Err(err) = &result
            && err.stage != "protocol"
            && self.session.in_transaction()
        {
            // Keep the protocol state, not the private graph or snapshot.
            // In particular, prepare and encoding may fail outside run().
            self.session.mark_rollback_only();
            self.rollback_only = true;
        }
        result
    }

    fn dispatch(&mut self, cmd: Command, last_handle: &mut u64) -> Result<Page> {
        if self.rollback_only && !matches!(cmd, Command::Rollback {} | Command::Cancel {}) {
            return Err(Error::new("transaction", "rollback required"));
        }
        if self.pending.is_some()
            && !matches!(
                cmd,
                Command::Fetch { .. } | Command::Cancel {} | Command::Rollback {}
            )
        {
            return Err(protocol("fetch or cancel the pending result first"));
        }
        match cmd {
            Command::Open { .. } => return Err(protocol("database already open")),
            Command::Close {} => unreachable!("handled by Runner"),
            Command::Begin { read_only } => self.session.begin(read_only)?,
            Command::Commit {} => self.session.commit()?,
            Command::Cancel {} | Command::Rollback {} => {
                if matches!(cmd, Command::Rollback {}) || self.session.in_transaction() {
                    self.session.rollback()?;
                }
                self.rollback_only = false;
                self.pending = None;
            }
            Command::Prepare { query } => {
                let result = self.prepare(query, last_handle);
                return self.complete_statement(result);
            }
            Command::ClosePrepared { handle } => {
                let released = self
                    .plans
                    .remove(&handle)
                    .ok_or_else(|| protocol("unknown prepared handle"))?;
                self.prepared_bytes -= released.bytes;
            }
            Command::CacheStats {} => {
                return Ok(self.cache.stats(self.plans.len(), self.prepared_bytes));
            }
            Command::ClearCache {} => self.cache.clear(),
            Command::Execute {
                query,
                handle,
                params,
                page_size,
            } => {
                let result = self.execute(query, handle, params, page_size);
                return self.complete_statement(result);
            }
            Command::Fetch { page_size } => return self.fetch(page_size),
        }
        Ok(Page::default())
    }
}

// Parsing directly to Value would silently overwrite duplicate command
// fields, including op, readOnly or query, before dispatch validates them.
struct Envelope;
impl<'de> Visitor<'de> for Envelope {
    type Value = serde_json::Map<String, Value>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON object with unique fields")
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some((key, value)) = map.next_entry::<String, Value>()? {
            if fields.insert(key, value).is_some() {
                return Err(serde::de::Error::custom("duplicate field"));
            }
        }
        Ok(fields)
    }
}

#[derive(Default)]
struct Runner {
    connection: Option<Connection>,
    last_handle: u64,
}

impl Runner {
    fn dispatch(&mut self, cmd: Command) -> Result<Page> {
        match cmd {
            Command::Close {} => {
                self.connection = None;
                Ok(Page::default())
            }
            Command::Open {
                path,
                cache_queries,
                max_graph_bytes,
                existing,
                missing_parameters_as_null,
                read_only,
                ordinary_only,
            } if self.connection.is_none() => {
                if ordinary_only && !read_only {
                    return Err(protocol("ordinaryOnly requires readOnly"));
                }
                let mut conn = Connection::open(
                    path,
                    existing,
                    read_only,
                    cache_queries.unwrap_or(true),
                    max_graph_bytes,
                )?;
                if ordinary_only {
                    conn.session.require_ordinary_catalog()?;
                }
                conn.session
                    .set_missing_parameters_as_null(missing_parameters_as_null)?;
                self.connection = Some(conn);
                Ok(Page::default())
            }
            op => self
                .connection
                .as_mut()
                .ok_or_else(|| protocol("open a database first"))?
                .dispatch(op, &mut self.last_handle),
        }
    }

    fn request(&mut self, line: &[u8], id: &mut Value) -> Result<Page> {
        let mut decoder = serde_json::Deserializer::from_slice(line);
        let mut fields = decoder
            .deserialize_map(Envelope)
            .map_err(|_| protocol("expected one JSON object with unique fields"))?;
        decoder.end().map_err(|_| protocol("invalid JSON"))?;
        let token = fields.remove("id").ok_or_else(|| protocol("missing id"))?;
        if !token.is_i64() && !token.is_u64() && token.as_str().is_none_or(|s| s.len() > 128) {
            return Err(protocol("invalid id"));
        }
        *id = token;
        pavodb::check_json_integers(line).map_err(protocol)?;
        if fields.values().any(Value::is_null) {
            return Err(protocol("omit optional fields instead of passing null"));
        }
        let cmd = serde_json::from_value(Value::Object(fields))
            .map_err(|_| protocol("invalid operation or arguments"))?;
        self.dispatch(cmd)
    }
}

#[derive(Serialize)]
struct Success<'a> {
    id: &'a Value,
    ok: bool,
    #[serde(flatten)]
    page: Page,
    #[serde(rename = "inTransaction")]
    in_transaction: bool,
}

fn serve(mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut runner = Runner::default();
    let mut line = Vec::new();
    loop {
        let n = input
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        let mut id = Value::Null;
        let result = if n > MAX_LINE {
            if !line.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            Err(protocol("request line exceeds 4 MiB"))
        } else {
            runner.request(&line, &mut id)
        };
        // Avoid carrying a multi-MiB frame into the next connection or
        // retaining it indefinitely while waiting for another request.
        if line.capacity() > REUSABLE_LINE || runner.connection.is_none() {
            line = Vec::new();
        } else {
            line.clear();
        }
        match result {
            Ok(page) => {
                let in_transaction = runner
                    .connection
                    .as_ref()
                    .is_some_and(|c| c.session.in_transaction());
                serde_json::to_writer(
                    &mut output,
                    &Success {
                        id: &id,
                        ok: true,
                        page,
                        in_transaction,
                    },
                )?;
            }
            Err(err) => {
                let end = err.message.floor_char_boundary(4096);
                let failure = serde_json::json!({"id":id,"ok":false,"stage":err.stage,"error":&err.message[..end]});
                serde_json::to_writer(&mut output, &failure)?;
            }
        }
        output.write_all(b"\n")?;
        output.flush()?;
    }
}

fn main() -> io::Result<()> {
    serve(io::stdin().lock(), io::stdout().lock())
}

#[cfg(test)]
mod tests;
