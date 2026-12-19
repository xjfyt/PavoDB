//! In the opt-in profile the enclosing expression is unknown if any of
//! its parameter references is absent. Explicit NULL is still a bound value.
use super::*;
use pavodb_contracts::{Clause, Pattern};

fn missing(expr: &Expr, params: &Params) -> bool {
    match expr {
        Expr::Param(name) => !params.contains_key(name),
        Expr::List(items) | Expr::Call(_, items) => items.iter().any(|item| missing(item, params)),
        Expr::Binary(left, _, right) => missing(left, params) || missing(right, params),
        Expr::Unary(_, child) => missing(child, params),
        Expr::Literal(_) | Expr::Var(_) | Expr::Property(..) | Expr::Star => false,
    }
}

fn replace(expr: &mut Expr, params: &Params) {
    if missing(expr, params) {
        *expr = Expr::Literal(Value::Null);
    }
}
fn pattern(p: &mut Pattern, params: &Params) {
    for (_, v) in &mut p.start.props {
        replace(v, params);
    }
    for (rel, node) in &mut p.hops {
        for (_, v) in rel.props.iter_mut().chain(&mut node.props) {
            replace(v, params);
        }
    }
}
fn branch(stmt: &mut Statement, params: &Params) {
    // Procedures keep their own required-argument checks.
    let Statement::Query(clauses) = stmt else {
        return;
    };
    for clause in clauses {
        match clause {
            Clause::Match {
                patterns, filter, ..
            } => {
                for p in patterns {
                    pattern(p, params);
                }
                if let Some(expr) = filter {
                    replace(expr, params);
                }
            }
            Clause::Create(patterns) => {
                for p in patterns {
                    pattern(p, params);
                }
            }
            Clause::Merge(merge) => {
                pattern(&mut merge.pattern, params);
                for assignment in merge.on_create.iter_mut().chain(&mut merge.on_match) {
                    replace(&mut assignment.value, params);
                }
            }
            Clause::Set { assignments, .. } => {
                for assignment in assignments {
                    replace(&mut assignment.value, params);
                }
            }
            Clause::With(proj) | Clause::Return(proj) => {
                for (expr, _) in &mut proj.items {
                    replace(expr, params);
                }
                for (expr, _) in &mut proj.order {
                    replace(expr, params);
                }
                for expr in [&mut proj.filter, &mut proj.skip, &mut proj.limit]
                    .into_iter()
                    .flatten()
                {
                    replace(expr, params);
                }
            }
            Clause::Unwind { expr, .. } => replace(expr, params),
            Clause::Delete { .. } => {}
        }
    }
}
pub(super) fn substitute(stmt: &Prepared, params: &Params, budget: &Budget) -> Result<Parsed> {
    budget.charge(stmt.bytes.saturating_mul(24))?;
    budget.tick(1 + stmt.bytes / 8)?;
    let mut parsed = stmt.parsed.clone();
    match &mut parsed {
        Parsed::Single(stmt) => branch(stmt, params),
        Parsed::Union { branches, .. } => {
            for stmt in branches {
                branch(stmt, params);
            }
        }
    }
    Ok(parsed)
}
