//! Bind on the current snapshot without evaluating expressions, invoking
//! procedures, or opening a write transaction. No literals in the output.
use super::*;
use pavodb_contracts::{Clause, Projection};
use pavodb_language::UnionMode;
impl Session {
    /// Show logical operators. Like prepare(), errors here do not poison a transaction.
    pub fn explain(&self, stmt: &Prepared, params: Params) -> Result<Output> {
        self.explain_with_budget(stmt, &params, &Budget::default())
    }

    pub(super) fn explain_with_budget(
        &self,
        stmt: &Prepared,
        params: &Params,
        budget: &Budget,
    ) -> Result<Output> {
        if self.failed {
            return Err(transaction("rollback required"));
        }
        budget.check()?;
        let substituted;
        let parsed =
            if self.missing_as_null && stmt.names.iter().any(|key| !params.contains_key(key)) {
                substituted = parameters::substitute(stmt, params, budget)?;
                &substituted
            } else {
                &stmt.parsed
            };
        let pinned;
        let graph = match &self.txn {
            Some(Transaction::Read(g)) => g.as_ref(),
            Some(Transaction::Write(tx)) => tx.view(),
            None => {
                pinned = self.store.snapshot()?;
                pinned.as_ref()
            }
        };
        let mut out = Output {
            columns: vec!["branch".into(), "operator".into(), "detail".into()],
            rows: Vec::new(),
        };
        match parsed {
            Parsed::Single(Statement::Call { name, args }) if name.contains('.') => {
                let name = name.to_ascii_lowercase();
                if !procedures::registry().contains(&name.as_str()) {
                    return Err(Error::new("bind", "unknown procedure"));
                }
                match args.as_slice() {
                    [] => {}
                    [Expr::Param(k)]
                        if params
                            .get(k)
                            .and_then(Value::as_object)
                            .is_some_and(|p| !name.starts_with("pavo.") || p.is_empty()) => {}
                    _ => return Err(Error::new("bind", "invalid procedure arguments")),
                }
                step(&mut out, 0, "Procedure", &name)
            }
            Parsed::Single(s) => {
                let bound = pavodb_binder::plan_with_budget(s, graph, params, budget)?;
                describe(&mut out, 0, &bound, graph, params);
            }
            Parsed::Union { branches, mode } => {
                if *mode == UnionMode::Mixed {
                    return Err(Error::new("bind", "cannot mix UNION and UNION ALL"));
                }
                let (plans, _) = pavodb_binder::union_plans(branches, graph, params, budget)?;
                for (i, plan) in plans.iter().enumerate() {
                    describe(&mut out, i + 1, plan, graph, params);
                }
                step(
                    &mut out,
                    0,
                    if *mode == UnionMode::Distinct {
                        "UnionDistinct"
                    } else {
                        "UnionAll"
                    },
                    "",
                )
            }
        }
        Ok(out)
    }
}
fn step(out: &mut Output, b: usize, op: &str, detail: &str) {
    out.rows.push(vec![json!(b), json!(op), json!(detail)])
}
fn page(out: &mut Output, b: usize, p: &Projection) {
    if p.filter.is_some() {
        step(out, b, "Filter", "")
    }
    if p.distinct {
        step(out, b, "Distinct", "")
    }
    if !p.order.is_empty() {
        step(out, b, if p.limit.is_some() { "TopK" } else { "Sort" }, "")
    }
    if p.skip.is_some() || p.limit.is_some() {
        step(out, b, "Slice", "")
    }
}
fn describe(out: &mut Output, b: usize, stmt: &Statement, g: &Graph, params: &Params) {
    match stmt {
        Statement::CreateTable { schema, .. } => step(out, b, "CreateTable", &schema.name),
        Statement::Call { name, .. } => step(out, b, "Metadata", name),
        Statement::Query(cs) => {
            if pavodb_execution::link_operator(cs, g) {
                if cs.len() == 3 {
                    step(out, b, "Unwind", "")
                }
                step(out, b, "PrimaryKeyLink", "");
                return;
            }
            if let Some(op) = pavodb_execution::scan_operator_with_context(cs, g, params) {
                step(out, b, op, "");
                if let Some(Clause::Return(p)) = cs.last() {
                    page(out, b, p)
                }
                return;
            }
            for (i, c) in cs.iter().enumerate() {
                match c {
                    Clause::Match {
                        patterns,
                        optional,
                        filter,
                    } => {
                        if *optional {
                            step(out, b, "Optional", "")
                        }
                        for (j, p) in patterns.iter().enumerate() {
                            let op = if i == 0 && j == 0 {
                                pavodb_execution::pattern_operator(
                                    g,
                                    patterns,
                                    filter.as_ref(),
                                    params,
                                )
                            } else {
                                "Match"
                            };
                            let root = match op {
                                "EndpointPrimaryKeySeek" | "EndpointIdentitySeek" => &p.hops[0].1,
                                _ => &p.start,
                            };
                            step(out, b, op, root.label.as_deref().unwrap_or("*"));
                            for (r, _) in &p.hops {
                                step(
                                    out,
                                    b,
                                    if r.range.is_some() {
                                        "ExpandRange"
                                    } else {
                                        "Expand"
                                    },
                                    r.label.as_deref().unwrap_or("*"),
                                )
                            }
                        }
                        if filter.is_some() {
                            step(out, b, "Filter", "")
                        }
                    }
                    Clause::With(p) | Clause::Return(p) => {
                        step(
                            out,
                            b,
                            if matches!(c, Clause::With(_)) {
                                "With"
                            } else {
                                "Return"
                            },
                            "",
                        );
                        page(out, b, p)
                    }
                    Clause::Create(_) => step(out, b, "Create", ""),
                    Clause::Set { .. } => step(out, b, "Set", ""),
                    Clause::Merge(_) => step(out, b, "Merge", ""),
                    Clause::Unwind { .. } => step(out, b, "Unwind", ""),
                    Clause::Delete { detach, .. } => {
                        step(out, b, if *detach { "DetachDelete" } else { "Delete" }, "")
                    }
                }
            }
        }
    }
}
