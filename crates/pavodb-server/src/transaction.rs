//! One HTTP request maps to one transaction. Serialize before publication so
//! that output limits and encoding failures roll back even the final mutation.
use crate::request;
use pavodb::{Budget, Database, Error, Output, Result};
use serde::Serialize;
use std::{
    io::{self, Write},
    time::Instant,
};

const MAX_RESPONSE: usize = 8 * 1024 * 1024;
const MAX_QUERY: usize = 1024 * 1024;

#[derive(Debug)]
pub struct Failure {
    pub error: Error,
    pub statement_index: Option<usize>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self {
            error,
            statement_index: None,
        }
    }
}

#[derive(Serialize)]
struct Rows {
    columns: Vec<String>,
    rows: Vec<Vec<pavodb::Value>>,
}

struct Bounded(Vec<u8>);

impl Write for Bounded {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.0.len() + b.len() > MAX_RESPONSE {
            return Err(io::Error::other("response limit"));
        }
        self.0.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn denied() -> Error {
    Error::new("forbidden", "write permission required")
}
fn oversized() -> Error {
    Error::new("budget", "encoded response exceeds 8 MiB")
}

// Do not rely exclusively on the async timeout task having run on time.
// A busy runtime must not let an already-expired write enter commit.
fn checkpoint(budget: &Budget, deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        budget.cancel();
    }
    budget.check()
}

pub fn execute(
    db: &Database,
    path: &str,
    body: &[u8],
    writer: bool,
    budget: &Budget,
    deadline: Instant,
    authorized: impl FnOnce() -> bool,
) -> std::result::Result<Vec<u8>, Failure> {
    checkpoint(budget, deadline)?;
    let batch = request::decode(body, path == "/v1/transaction")
        .map_err(|_| Error::new("protocol", "invalid request fields or JSON"))?;
    if !batch.read_only && !writer {
        return Err(denied().into());
    }
    checkpoint(budget, deadline)?;
    let mut s = db.session();
    s.begin(batch.read_only)?;
    let mut out = Bounded(br#"{"ok":true,"results":["#.to_vec());
    for (i, q) in batch.statements.into_iter().enumerate() {
        let run = || -> Result<()> {
            checkpoint(budget, deadline)?;
            if q.query.len() > MAX_QUERY {
                return Err(Error::new("budget", "statement exceeds 1 MiB"));
            }
            let query = s.prepare(&q.query)?;
            checkpoint(budget, deadline)?;
            let Output { columns, rows } = if path == "/v1/explain" {
                s.explain(&query, q.params)?
            } else {
                if batch.read_only && query.is_write() {
                    return Err(denied());
                }
                let result = s.run_with_budget(&query, q.params, budget)?;
                if query.is_write() {
                    crate::catalog::ordinary(&mut s)?;
                }
                result
            };
            checkpoint(budget, deadline)?;
            if i != 0 {
                out.write_all(b",").map_err(|_| oversized())?
            }
            serde_json::to_writer(&mut out, &Rows { columns, rows }).map_err(|_| oversized())
        };
        run().map_err(|error| Failure {
            error,
            statement_index: Some(i),
        })?;
    }
    out.write_all(b"]}").map_err(|_| oversized())?;
    if !authorized() {
        return Err(Error::new("forbidden", "authorization expired").into());
    }
    checkpoint(budget, deadline)?;
    s.commit()?;
    Ok(out.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn cancellation_and_shared_work_limits_release_writer() {
        let db = Database::memory();
        let tx=br#"{"readOnly":false,"statements":[{"query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY)"},{"query":"CREATE (:V {id:1})"}]}"#;
        let now = Instant::now();
        let future = now + Duration::from_secs(60);
        let run = |budget: &Budget, deadline| {
            execute(&db, "/v1/transaction", tx, true, budget, deadline, || true)
        };
        let expired = Budget::default();
        assert_eq!(run(&expired, now).unwrap_err().error.stage, "cancelled");
        assert!(expired.check().is_err());
        assert_eq!(run(&expired, future).unwrap_err().error.stage, "cancelled");

        let failure = run(&Budget::new(0, 0), future).unwrap_err();
        assert_eq!(failure.error.stage, "budget");
        assert_eq!(failure.statement_index, Some(1));
        run(&Budget::default(), future).unwrap();
    }

    #[test]
    fn stale_permission_stops_an_already_encoded_transaction() {
        let db = Database::memory();
        let tx=br#"{"readOnly":false,"statements":[{"query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY)"},{"query":"CREATE (:V {id:1})"}]}"#;
        let run = |allowed| {
            execute(
                &db,
                "/v1/transaction",
                tx,
                true,
                &Budget::default(),
                Instant::now() + Duration::from_secs(60),
                || allowed,
            )
        };
        assert_eq!(run(false).unwrap_err().error.stage, "forbidden");
        run(true).unwrap();
    }
}
