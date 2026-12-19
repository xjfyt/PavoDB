//! 独立整库候选，JSON Lines 为与其他引擎的唯一交界。
mod ddl;
mod store;
#[cfg(test)]
mod tests;
mod values;

use relate::{Connection, Database, Error, ErrorStage, QueryType, error_info, params_from_value};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

#[derive(Debug)]
struct Failure(&'static str, String);

type Result<T> = std::result::Result<T, Failure>;

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let info = error_info(&error);
        let stage = match &error {
            Error::Syntax(_) => "parse",
            Error::ProcedureNotFound { .. } => "unsupported",
            Error::Cancelled => "cancelled",
            Error::Storage(_) | Error::Io(_) | Error::Locked(_) => "storage",
            Error::Capacity { .. } => "budget",
            Error::ConstraintCreationFailed { .. } => "constraint",
            _ if relate::binding_error_metadata(&error).1 == "ConstraintVerificationFailed" => {
                "constraint"
            }
            _ if info.stage == ErrorStage::Compile => "bind",
            _ => "execute",
        };
        Failure(stage, error.to_string())
    }
}

fn protocol(message: &str) -> Failure {
    Failure("protocol", message.into())
}

fn field<'a>(req: &'a Json, key: &str) -> Result<&'a str> {
    req[key]
        .as_str()
        .ok_or_else(|| protocol(&format!("string {key} required")))
}

fn empty() -> Json {
    json!({"columns":[],"rows":[],"more":false})
}

struct Cursor {
    columns: Vec<String>,
    rows: std::vec::IntoIter<Json>,
    page_size: usize,
}

impl Cursor {
    fn fetch(&mut self) -> Json {
        let page = self.rows.by_ref().take(self.page_size).collect::<Vec<_>>();
        json!({"columns":self.columns,"rows":page,"more":!self.rows.as_slice().is_empty()})
    }
}

struct Session {
    conn: Connection,
    _db: Database,
    read_only: bool,
    failed: bool,
    statements: BTreeMap<u64, String>,
    cursor: Option<Cursor>,
}

impl Session {
    fn open(path: &str) -> Result<Self> {
        let db = store::open(path)?;
        Ok(Self {
            conn: db.connect()?,
            _db: db,
            read_only: false,
            failed: false,
            statements: BTreeMap::new(),
            cursor: None,
        })
    }

    fn run(&mut self, query: &str, req: &Json) -> Result<Cursor> {
        let page_size = match req.get("pageSize") {
            None => usize::MAX,
            Some(n) => n
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| protocol("positive pageSize required"))?,
        };
        let params = req
            .get("params")
            .map(params_from_value)
            .transpose()
            .map_err(protocol_owned)?
            .unwrap_or_default();
        if self.read_only {
            let plan = self
                .conn
                .query_with_params(&format!("EXPLAIN {query}"), params.clone())?;
            if plan.header.query_type != QueryType::Read {
                return Err(Failure("transaction", "read-only transaction".into()));
            }
        }
        let result = self.conn.query_with_params(query, params)?;
        let rows = result
            .rows
            .iter()
            .map(|r| values::row(r))
            .collect::<Result<Vec<_>>>()?;
        Ok(Cursor {
            columns: result.header.columns,
            rows: rows.into_iter(),
            page_size,
        })
    }

    fn execute(&mut self, req: &Json) -> Result<Json> {
        let query = match (req.get("query"), req.get("handle")) {
            (Some(Json::String(query)), None) => ddl::translate(query)?,
            (None, Some(id)) => id
                .as_u64()
                .and_then(|i| self.statements.get(&i))
                .ok_or_else(|| protocol("unknown handle"))?
                .clone(),
            _ => return Err(protocol("require either query or handle")),
        };
        // 保留回滚能力直到结果编码完成。显式事务出错后只允许回滚或关闭。
        let implicit = !self.conn.in_transaction();
        if implicit {
            self.conn.begin()?;
        }
        let cursor = match self.run(&query, req) {
            Ok(c) => c,
            Err(err) => {
                if implicit && self.conn.in_transaction() {
                    self.conn.rollback()?;
                    self.read_only = false;
                }
                return Err(err);
            }
        };
        if implicit && let Err(error) = self.conn.commit() {
            if self.conn.in_transaction() {
                self.conn.rollback()?;
            }
            return Err(error.into());
        }
        self.cursor = Some(cursor);
        self.fetch()
    }

    fn fetch(&mut self) -> Result<Json> {
        let cursor = self
            .cursor
            .as_mut()
            .ok_or_else(|| protocol("no pending page"))?;
        let result = cursor.fetch();
        if cursor.rows.as_slice().is_empty() {
            self.cursor = None;
        }
        Ok(result)
    }

    fn request(&mut self, op: &str, req: &Json, next_handle: &mut u64) -> Result<Json> {
        if self.failed && !matches!(op, "rollback" | "cancel") {
            return Err(Failure(
                "transaction",
                "transaction failed, rollback required".into(),
            ));
        }
        if self.cursor.is_some() && !matches!(op, "fetch" | "cancel" | "rollback") {
            return Err(protocol("fetch or cancel pending page first"));
        }
        match op {
            "prepare" => {
                if self.statements.len() >= 256 {
                    return Err(Failure("budget", "too many handles".into()));
                }
                let query = ddl::translate(field(req, "query")?)?;
                // 跟随上游工作线程的解析栈限制。句柄只缓存语句，绑定在执行时完成。
                std::thread::Builder::new()
                    .stack_size(relate::QUERY_WORKER_STACK_BYTES)
                    .spawn({
                        let query = query.clone();
                        move || {
                            relate_parser::parser::parse(&query)
                                .map(|_| ())
                                .map_err(|e| Failure("parse", e.to_string()))
                        }
                    })
                    .map_err(|e| Failure("budget", e.to_string()))?
                    .join()
                    .map_err(|_| Failure("parse", "parser worker failed".into()))??;
                *next_handle += 1;
                self.statements.insert(*next_handle, query);
                let mut out = empty();
                out["handle"] = json!(*next_handle);
                return Ok(out);
            }
            "execute" => {
                let result = self.execute(req);
                if result.is_err() && self.conn.in_transaction() {
                    self.failed = true;
                }
                return result;
            }
            "fetch" => return self.fetch(),
            "begin" => {
                let read_only = match req.get("readOnly") {
                    Some(Json::Bool(b)) => *b,
                    None => false,
                    _ => return Err(protocol("readOnly must be boolean")),
                };
                self.conn.begin().map_err(tx_error)?;
                self.read_only = read_only;
            }
            "commit" => {
                if let Err(e) = self.conn.commit() {
                    self.failed = self.conn.in_transaction();
                    return Err(tx_error(e));
                }
                self.read_only = false;
            }
            "cancel" if !self.conn.in_transaction() => self.cursor = None,
            "rollback" | "cancel" => {
                self.conn.rollback().map_err(tx_error)?;
                self.read_only = false;
                self.cursor = None;
                self.failed = false;
            }
            _ => return Err(protocol("unknown operation")),
        }
        Ok(empty())
    }
}

fn protocol_owned(msg: String) -> Failure {
    Failure("protocol", msg)
}
fn tx_error(error: Error) -> Failure {
    Failure("transaction", error.to_string())
}

#[derive(Default)]
struct Runner {
    session: Option<Session>,
    next_handle: u64,
}

impl Runner {
    fn request(&mut self, req: &Json) -> Result<Json> {
        if req.get("id").is_none() {
            return Err(protocol("id required"));
        }
        let op = field(req, "op")?;
        match op {
            "open" if self.session.is_some() => Err(protocol("close current database first")),
            "open" => {
                self.session = Some(Session::open(field(req, "path")?)?);
                Ok(empty())
            }
            "close" => {
                self.session = None;
                Ok(empty())
            }
            _ => self
                .session
                .as_mut()
                .ok_or_else(|| protocol("database not open"))?
                .request(op, req, &mut self.next_handle),
        }
    }
    fn reply(&mut self, req: Json) -> Json {
        let mut result = match self.request(&req) {
            Ok(mut data) => {
                data["ok"] = json!(true);
                data
            }
            Err(Failure(stage, error)) => json!({"ok":false,"stage":stage,"error":error}),
        };
        result["id"] = req["id"].clone();
        result
    }
}

fn main() -> io::Result<()> {
    let mut runner = Runner::default();
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let response = match serde_json::from_str(&line?) {
            Ok(req) => runner.reply(req),
            Err(error) => {
                json!({"id":null,"ok":false,"stage":"protocol","error":error.to_string()})
            }
        };
        writeln!(stdout, "{response}")?;
        stdout.flush()?;
    }
    Ok(())
}
