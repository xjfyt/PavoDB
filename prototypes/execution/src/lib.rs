//! Query execution over a caller-owned transaction snapshot.
//! The caller must discard all writes on failure. No operator commits a transaction.

pub mod expr;
mod link;
pub use link::operator as link_operator;
mod traversal;
pub use traversal::{pattern_operator, start_operator};
mod scan;
pub use scan::{
    StreamAccess, StreamEvent, StreamMatch, read_match_stream, scan_operator,
    scan_operator_with_context,
};
mod updates;
mod writes;

use pavodb_contracts::*;

enum Access<'a> {
    Snapshot(&'a Graph),
    Writer(&'a mut Graph),
}

impl Access<'_> {
    fn graph(&self) -> &Graph {
        match self {
            Self::Snapshot(g) => g,
            Self::Writer(g) => g,
        }
    }

    fn writer(&mut self) -> Result<&mut Graph> {
        match self {
            Self::Writer(g) => Ok(g),
            Self::Snapshot(_) => Err(Error::new("transaction", "read-only snapshot")),
        }
    }
}

/// Run a bound query in a private write transaction.
pub fn execute(
    stmt: &Statement,
    graph: &mut Graph,
    params: &Params,
    budget: &Budget,
) -> Result<Output> {
    Context { params, budget }.run(stmt, Access::Writer(graph))
}

/// Read directly from an immutable snapshot, without cloning the graph.
pub fn read(stmt: &Statement, graph: &Graph, params: &Params, budget: &Budget) -> Result<Output> {
    if stmt.is_write() {
        return Err(Error::new("transaction", "read-only snapshot"));
    }
    Context { params, budget }.run(stmt, Access::Snapshot(graph))
}

struct Context<'a> {
    params: &'a Params,
    budget: &'a Budget,
}

impl Context<'_> {
    fn run(&self, stmt: &Statement, mut access: Access<'_>) -> Result<Output> {
        let Statement::Query(clauses) = stmt else {
            return Err(Error::new("unsupported", "expected query"));
        };
        // Reject unsupported pattern shapes before touching a writer, even
        // when a preceding clause would yield no rows.
        for clause in clauses {
            self.budget.check()?;
            match clause {
                Clause::Match { patterns, .. } => validate_hops(patterns, false)?,
                Clause::Create(patterns) => validate_hops(patterns, true)?,
                Clause::Set { references, .. } if references.is_empty() => {
                    return Err(Error::new("bind", "SET requires a bound plan"));
                }
                Clause::Merge(merge) => {
                    if merge.references.is_empty()
                        && (!merge.on_create.is_empty() || !merge.on_match.is_empty())
                    {
                        return Err(Error::new("bind", "MERGE actions require a bound plan"));
                    }
                    validate_hops(std::slice::from_ref(&merge.pattern), true)?
                }
                _ => {}
            }
        }
        if let Some(output) = scan::execute(clauses, access.graph(), self.params, self.budget)? {
            return Ok(output);
        }
        if let Access::Writer(g) = &mut access
            && self.link(clauses, g)?
        {
            return Ok(Output::default());
        }
        let mut rows = vec![Row::new()];
        for (index, clause) in clauses.iter().enumerate() {
            self.budget.check()?;
            rows = match clause {
                Clause::Match {
                    optional,
                    patterns,
                    filter,
                } => self.select(
                    access.graph(),
                    rows,
                    *optional,
                    patterns,
                    filter.as_ref(),
                    traversal::match_prefix(clauses, access.graph(), self.params),
                )?,
                Clause::Unwind { expr, var } => {
                    let next = if index == 0 && !stmt.is_write() {
                        clauses.get(1)
                    } else {
                        None
                    };
                    self.unwind(rows, expr, var, next)?
                }
                Clause::With(proj) => {
                    let Output { columns, rows } = expr::project_on(
                        proj,
                        rows,
                        self.params,
                        self.budget,
                        Some(access.graph()),
                    )?;
                    rows.into_iter()
                        .map(|row| columns.iter().cloned().zip(row).collect())
                        .collect()
                }
                Clause::Return(proj) => {
                    return expr::project_on(
                        proj,
                        rows,
                        self.params,
                        self.budget,
                        Some(access.graph()),
                    );
                }
                Clause::Create(patterns) => {
                    for row in &mut rows {
                        for pattern in patterns {
                            self.create(access.writer()?, row, pattern, false)?;
                        }
                    }
                    rows
                }
                Clause::Merge(merge) => self.merge(access.writer()?, rows, merge)?,
                Clause::Set {
                    assignments,
                    references,
                } => {
                    let graph = access.writer()?;
                    self.assign(graph, &mut rows, assignments, references)?;
                    self.refresh_all(graph, &mut rows, references)?;
                    rows
                }
                Clause::Delete { detach, vars } => {
                    self.delete(access.writer()?, &rows, *detach, vars)?;
                    rows
                }
            };
        }
        self.budget.check()?;
        Ok(Output::default())
    }

    fn unwind(
        &self,
        rows: Vec<Row>,
        expr: &Expr,
        var: &str,
        next: Option<&Clause>,
    ) -> Result<Vec<Row>> {
        let mut output = Vec::new();
        for row in rows {
            self.budget.tick(1)?;
            let source = match next
                .and_then(|p| expr::range_prefix(expr, var, p, self.params, self.budget))
            {
                Some(result) => result?,
                None => expr::eval_with_budget(expr, &row, self.params, self.budget)?,
            };
            match source {
                Value::Null => {}
                Value::Array(values) => {
                    for value in values {
                        self.budget.tick(1)?;
                        self.budget.charge(row_cost(&row) + value_cost(&value))?;
                        let mut next = row.clone();
                        next.insert(var.to_owned(), value);
                        output.push(next);
                    }
                }
                _ => return Err(Error::new("execute", "UNWIND expects a list")),
            }
        }
        Ok(output)
    }
}

fn identity(entity: &Value) -> Result<u64> {
    entity
        .get("_id")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::new("execute", "expected graph entity"))
}

// The binder permits INT64 inputs for DOUBLE fields. Compare exactly as
// WHERE does, without rounding the input or widening typed integer keys.
fn property_matches(entity: &Value, key: &str, expected: &Value) -> bool {
    if expected.is_null() {
        return false;
    }
    let actual = &entity[key];
    if actual.is_f64() && expected.is_i64() {
        return expr::compare(actual, expected).is_eq();
    }
    actual == expected
}

fn compatible(entity: &Value, label: &Option<String>, props: &Props) -> bool {
    label
        .as_ref()
        .is_none_or(|name| entity["_label"].as_str() == Some(name))
        && props
            .iter()
            .all(|(key, value)| property_matches(entity, key, value))
}

// Approximate owned JSON and map allocation cost, without serializing a row per expansion.
fn row_cost(row: &Row) -> usize {
    64 + row
        .iter()
        .map(|(k, v)| 64 + k.len() + value_cost(v))
        .sum::<usize>()
}

fn value_cost(value: &Value) -> usize {
    size_of::<Value>()
        + match value {
            Value::String(s) => s.len(),
            Value::Array(a) => a.iter().map(value_cost).sum(),
            Value::Object(m) => row_cost(m),
            _ => 0,
        }
}

fn validate_hops(patterns: &[Pattern], writing: bool) -> Result<()> {
    for (rel, _) in patterns.iter().flat_map(|pattern| &pattern.hops) {
        if writing && (rel.range.is_some() || rel.direction == Direction::Both) {
            return Err(Error::new(
                "unsupported",
                "writes require directed single edges",
            ));
        }
        if let Some(range) = &rel.range {
            match range.max {
                Some(max) if max < range.min => {
                    return Err(Error::new("bind", "invalid path range"));
                }
                None if !matches!(range.mode, Mode::Shortest | Mode::AllShortest) => {
                    return Err(Error::new("unsupported", "path requires an upper bound"));
                }
                _ => {}
            }
        }
    }
    Ok(())
}
