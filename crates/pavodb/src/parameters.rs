//! In the opt-in profile the enclosing expression is unknown if any of
//! its parameter references is absent. Explicit NULL is still a bound value.
use super::*;
use pavodb_contracts::{Clause, Pattern, PropertyChange};

fn missing(expr: &Expr, params: &Params) -> bool {
    match expr {
        Expr::Param(name) => !params.contains_key(name),
        Expr::List(items) | Expr::Call(_, items) => items.iter().any(|item| missing(item, params)),
        Expr::Map(fields) => fields.iter().any(|(_, value)| missing(value, params)),
        Expr::Binary(left, _, right) | Expr::Index(left, right) => {
            missing(left, params) || missing(right, params)
        }
        Expr::Slice(slice) => {
            missing(&slice.list, params)
                || slice
                    .start
                    .iter()
                    .chain(&slice.end)
                    .any(|bound| missing(bound, params))
        }
        Expr::Unary(_, child) | Expr::Distinct(child) => missing(child, params),
        Expr::Quantified(q) => missing(&q.input, params) || missing(&q.predicate, params),
        Expr::Subquery(q) => {
            let absent = |(_, expr): &(String, Expr)| missing(expr, params);
            q.pattern.start.props.iter().any(absent)
                || q.pattern
                    .hops
                    .iter()
                    .any(|(r, n)| r.props.iter().chain(&n.props).any(absent))
                || q.filter
                    .as_ref()
                    .is_some_and(|filter| missing(filter, params))
        }
        Expr::Comprehension(c) => {
            missing(&c.input, params)
                || c.filter
                    .iter()
                    .chain(&c.projection)
                    .any(|expr| missing(expr, params))
        }
        Expr::Case(case) => {
            case.subject.as_ref().is_some_and(|e| missing(e, params))
                || case
                    .branches
                    .iter()
                    .any(|(when, then)| missing(when, params) || missing(then, params))
                || case.fallback.as_ref().is_some_and(|e| missing(e, params))
        }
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
fn assignment_expr(change: &mut PropertyChange, params: &Params) {
    match change {
        PropertyChange::Field(_, expr) | PropertyChange::Patch(expr) => replace(expr, params),
        PropertyChange::Fields(items) => {
            for (_, expr) in items {
                replace(expr, params)
            }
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
                    assignment_expr(&mut assignment.change, params);
                }
            }
            Clause::Set { assignments, .. } => {
                for assignment in assignments {
                    assignment_expr(&mut assignment.change, params);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantifiers_check_both_the_source_and_predicate_for_missing_parameters() -> Result<()> {
        let mut session = Database::memory().session();
        let stmt =
            session.prepare("RETURN any(x IN $xs WHERE true), none(x IN [] WHERE x=$value)")?;
        assert_eq!(session.run(&stmt, Params::new()).unwrap_err().stage, "bind");
        session.set_missing_parameters_as_null(true)?;
        assert_eq!(
            json!(session.run(&stmt, Params::new())?.rows),
            json!([[null, null]])
        );
        let params = Params::from_iter([("xs".into(), json!([1])), ("value".into(), Value::Null)]);
        assert_eq!(
            json!(session.run(&stmt, params)?.rows),
            json!([[true, true]])
        );
        Ok(())
    }

    #[test]
    fn missing_parameters_in_comprehensions_cover_each_position() -> Result<()> {
        let mut session = Database::memory().session();
        let stmt = session.prepare("RETURN [x IN $a | x], [x IN [] WHERE $b], [x IN [] | $c]")?;
        assert_eq!(session.run(&stmt, Params::new()).unwrap_err().stage, "bind");
        session.set_missing_parameters_as_null(true)?;
        assert_eq!(
            json!(session.run(&stmt, Params::new())?.rows),
            json!([[null, null, null]])
        );
        let params = Params::from_iter(["a", "b", "c"].map(|name| (name.to_owned(), Value::Null)));
        assert_eq!(
            json!(session.run(&stmt, params)?.rows),
            json!([[null, [], []]])
        );
        Ok(())
    }

    #[test]
    fn missing_case_parameters_follow_the_enclosing_expression_profile() -> Result<()> {
        let mut session = Database::memory().session();
        let stmt = session.prepare(
            "RETURN CASE $a WHEN null THEN 1 ELSE 2 END,
                    CASE 1 WHEN 1 THEN 3 WHEN $b THEN 4 END,
                    CASE WHEN false THEN $c ELSE 5 END,
                    CASE WHEN true THEN 6 ELSE $d END",
        )?;
        assert_eq!(session.run(&stmt, Params::new()).unwrap_err().stage, "bind");
        session.set_missing_parameters_as_null(true)?;
        assert_eq!(
            json!(session.run(&stmt, Params::new())?.rows),
            json!([[null, null, null, null]])
        );
        let params =
            Params::from_iter(["a", "b", "c", "d"].map(|name| (name.to_string(), Value::Null)));
        assert_eq!(
            json!(session.run(&stmt, params)?.rows),
            json!([[2, 3, 5, 6]])
        );
        Ok(())
    }
}
