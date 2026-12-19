//! One HTTP request maps to one transaction. Serialize before publication so
//! that output limits and encoding failures roll back even the final mutation.
use pavodb::{Budget, Database, Error, Output, Params, Result};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

const MAX_RESPONSE: usize = 8 * 1024 * 1024;
const MAX_STATEMENTS: usize = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    query: String,
    #[serde(default)]
    params: Params,
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Batch {
    #[serde(default = "yes")]
    read_only: bool,
    statements: Vec<Query>,
}

#[derive(Serialize)]
struct Rows {
    columns: Vec<String>,
    rows: Vec<Vec<pavodb::Value>>,
}
impl From<Output> for Rows {
    fn from(out: Output) -> Self {
        Self {
            columns: out.columns,
            rows: out.rows,
        }
    }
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

fn invalid() -> Error {
    Error::new("protocol", "invalid request fields or JSON")
}
fn denied() -> Error {
    Error::new("forbidden", "write permission required")
}
fn oversized() -> Error {
    Error::new("budget", "encoded response exceeds 8 MiB")
}

pub fn execute(
    db: &Database,
    path: &str,
    body: &[u8],
    writer: bool,
    budget: &Budget,
) -> Result<Vec<u8>> {
    let batch = if path == "/v1/transaction" {
        serde_json::from_slice::<Batch>(body).map_err(|_| invalid())?
    } else {
        Batch {
            read_only: true,
            statements: vec![serde_json::from_slice(body).map_err(|_| invalid())?],
        }
    };
    if batch.statements.is_empty() || batch.statements.len() > MAX_STATEMENTS {
        return Err(Error::new("protocol", "expected 1..128 statements"));
    }
    if !batch.read_only && !writer {
        return Err(denied());
    }
    let mut s = db.session();
    s.begin(batch.read_only)?;
    let mut out = Bounded(br#"{"ok":true,"results":["#.to_vec());
    for (i, q) in batch.statements.into_iter().enumerate() {
        budget.check()?;
        let query = s.prepare(&q.query)?;
        let output = if path == "/v1/explain" {
            s.explain(&query, q.params)?
        } else {
            if batch.read_only && query.is_write() {
                return Err(denied());
            }
            s.run_with_budget(&query, q.params, budget)?
        };
        if i != 0 {
            out.write_all(b",").map_err(|_| oversized())?
        }
        serde_json::to_writer(&mut out, &Rows::from(output)).map_err(|_| oversized())?;
    }
    out.write_all(b"]}").map_err(|_| oversized())?;
    budget.check()?;
    s.commit()?;
    Ok(out.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_and_shared_work_limits_release_writer() {
        let db = Database::memory();
        let tx=br#"{"readOnly":false,"statements":[{"query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY)"},{"query":"CREATE (:V {id:1})"}]}"#;
        let budget = Budget::default();
        budget.cancel();
        for (budget, stage) in [(budget, "cancelled"), (Budget::new(0, 0), "budget")] {
            assert_eq!(
                execute(&db, "/v1/transaction", tx, true, &budget)
                    .unwrap_err()
                    .stage,
                stage
            );
        }
        execute(&db, "/v1/transaction", tx, true, &Budget::default()).unwrap();
    }
}
