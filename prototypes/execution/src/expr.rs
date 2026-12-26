//! Scalar expressions and materialized projection. All ASTs must be bound first.
use pavodb_contracts::*;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

fn invalid() -> Error {
    Error::new("execute", "invalid operand or arithmetic overflow")
}
fn float(x: f64) -> Result<Value> {
    x.is_finite().then(|| json!(x)).ok_or_else(invalid)
}
fn integer(x: Option<i64>) -> Result<Value> {
    x.map(Value::from).ok_or_else(invalid)
}
pub(crate) fn compare(a: &Value, b: &Value) -> Ordering {
    use Value::*;
    let rank = |v: &Value| match v {
        #[cfg(feature = "temporal")]
        Object(_) if temporal::tag(v).is_some() => 1,
        Object(_) => 0,
        Array(_) => 2,
        String(_) => 3,
        Bool(_) => 4,
        Number(_) => 5,
        Null => 6,
    };
    match (a, b) {
        #[cfg(feature = "temporal")]
        (Object(_), Object(_)) if temporal::tag(a).is_some() && temporal::tag(b).is_some() => {
            temporal::compare(a, b).unwrap_or_else(|_| a.to_string().cmp(&b.to_string()))
        }
        (Number(x), Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(i), Some(j)) => i.cmp(&j),
            (Some(i), None) => int_float(i, y.as_f64().unwrap()),
            (None, Some(i)) => int_float(i, x.as_f64().unwrap()).reverse(),
            _ => x
                .as_f64()
                .partial_cmp(&y.as_f64())
                .unwrap_or(Ordering::Equal),
        },
        (String(x), String(y)) => x.cmp(y),
        (Bool(x), Bool(y)) => x.cmp(y),
        (Object(x), Object(y)) if rank(a) == rank(b) => x
            .iter()
            .zip(y)
            .map(|((kx, vx), (ky, vy))| kx.cmp(ky).then_with(|| compare(vx, vy)))
            .find(|order| !order.is_eq())
            .unwrap_or_else(|| x.len().cmp(&y.len())),
        (Array(x), Array(y)) => x
            .iter()
            .zip(y)
            .map(|(l, r)| compare(l, r))
            .find(|order| !order.is_eq())
            .unwrap_or_else(|| x.len().cmp(&y.len())),
        (Null, Null) => Ordering::Equal,
        _ => rank(a)
            .cmp(&rank(b))
            .then_with(|| a.to_string().cmp(&b.to_string())),
    }
}
pub(super) fn int_float(i: i64, f: f64) -> Ordering {
    if f >= 9223372036854775808.0 {
        return Ordering::Less;
    }
    if f < -9223372036854775808.0 {
        return Ordering::Greater;
    }
    i.cmp(&(f as i64))
        .then_with(|| 0f64.partial_cmp(&f.fract()).unwrap_or(Ordering::Equal))
}
fn boolean(v: &Value) -> Result<Option<bool>> {
    if v.is_null() {
        Ok(None)
    } else {
        v.as_bool().map(Some).ok_or_else(invalid)
    }
}
// Ordering puts NULL last. Equality instead propagates unknowns, including
// inside lists, unless a definite difference has already ruled out equality.
fn equal(a: &Value, b: &Value, budget: &Budget) -> Result<Option<bool>> {
    if a.is_null() || b.is_null() {
        return Ok(None);
    }
    if let (Value::Object(left), Value::Object(right)) = (a, b) {
        if left.len() != right.len() {
            return Ok(Some(false));
        }
        // Preserve exact record comparisons for objects containing reserved
        // metadata. A nullable entity column cannot make n = n unknown.
        if left
            .keys()
            .chain(right.keys())
            .any(|key| key.starts_with('_'))
        {
            return Ok(Some(a == b));
        }
        let mut result = Some(true);
        for (key, x) in left {
            budget.tick(1)?;
            let Some(y) = right.get(key) else {
                return Ok(Some(false));
            };
            match equal(x, y, budget)? {
                Some(false) => return Ok(Some(false)),
                None => result = None,
                Some(true) => {}
            }
        }
        return Ok(result);
    }
    let (Value::Array(left), Value::Array(right)) = (a, b) else {
        return Ok(Some(compare(a, b).is_eq()));
    };
    if left.len() != right.len() {
        return Ok(Some(false));
    }
    let mut result = Some(true);
    for (x, y) in left.iter().zip(right) {
        budget.tick(1)?;
        match equal(x, y, budget)? {
            Some(false) => return Ok(Some(false)),
            None => result = None,
            Some(true) => {}
        }
    }
    Ok(result)
}

// ORDER BY needs an ordering even across types. Relational predicates
// can be unknown instead. In a list comparison only the first unequal or
// incomparable pair matters; the lengths decide after an equal prefix.
fn range_order(a: &Value, b: &Value, budget: &Budget) -> Result<Option<Ordering>> {
    use Value::*;
    match (a, b) {
        #[cfg(feature = "temporal")]
        (Object(_), Object(_))
            if temporal::tag(a) == Some(TemporalKind::Duration)
                && temporal::tag(b) == Some(TemporalKind::Duration) =>
        {
            Ok((a == b).then_some(Ordering::Equal))
        }
        #[cfg(feature = "temporal")]
        (Object(_), Object(_))
            if temporal::tag(a).is_some() && temporal::tag(a) == temporal::tag(b) =>
        {
            temporal::compare(a, b).map(Some)
        }
        (Number(_), Number(_)) | (String(_), String(_)) | (Bool(_), Bool(_)) => {
            Ok(Some(compare(a, b)))
        }
        (Array(left), Array(right)) => {
            for (x, y) in left.iter().zip(right) {
                budget.tick(1)?;
                match range_order(x, y, budget)? {
                    Some(Ordering::Equal) => {}
                    order => return Ok(order),
                }
            }
            Ok(Some(left.len().cmp(&right.len())))
        }
        _ => Ok(None),
    }
}

pub(crate) fn comparison(a: &Value, op: &str, b: &Value, budget: &Budget) -> Result<Option<bool>> {
    if matches!(op, "=" | "<>") {
        return Ok(equal(a, b, budget)?.map(|value| value == (op == "=")));
    }
    let Some(order) = range_order(a, b, budget)? else {
        return Ok(None);
    };
    Ok(Some(match op {
        "<" => order.is_lt(),
        "<=" => order.is_le(),
        ">" => order.is_gt(),
        ">=" => order.is_ge(),
        _ => return Err(invalid()),
    }))
}

fn membership(a: &Value, b: &Value, budget: &Budget) -> Result<Value> {
    if b.is_null() {
        return Ok(Value::Null);
    }
    let list = b.as_array().ok_or_else(invalid)?;
    // An empty list has no unknown comparisons, even for a NULL needle.
    let mut result = Value::Bool(false);
    for item in list {
        budget.tick(1)?;
        match equal(a, item, budget)? {
            Some(true) => return Ok(Value::Bool(true)),
            None => result = Value::Null,
            Some(false) => {}
        }
    }
    Ok(result)
}

fn binary(a: Value, op: &str, b: Value) -> Result<Value> {
    if matches!(op, "AND" | "OR" | "XOR") {
        let (x, y) = (boolean(&a)?, boolean(&b)?);
        return Ok(match (op, x, y) {
            ("AND", Some(false), _) | ("AND", _, Some(false)) => json!(false),
            ("OR", Some(true), _) | ("OR", _, Some(true)) => json!(true),
            (_, None, _) | (_, _, None) => Value::Null,
            ("XOR", _, _) => json!(x != y),
            _ => json!(op == "AND"),
        });
    }
    if a.is_null() || b.is_null() {
        return Ok(Value::Null);
    }
    Ok(match op {
        "CONTAINS" | "STARTS WITH" | "ENDS WITH" => {
            let (x, y) = (
                a.as_str().ok_or_else(invalid)?,
                b.as_str().ok_or_else(invalid)?,
            );
            json!(match op {
                "CONTAINS" => x.contains(y),
                "STARTS WITH" => x.starts_with(y),
                _ => x.ends_with(y),
            })
        }
        "+" if a.is_string() && b.is_string() => {
            Value::from(format!("{}{}", a.as_str().unwrap(), b.as_str().unwrap()))
        }
        "^" => float(
            a.as_f64()
                .ok_or_else(invalid)?
                .powf(b.as_f64().ok_or_else(invalid)?),
        )?,
        _ => {
            if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
                return integer(match op {
                    "+" => x.checked_add(y),
                    "-" => x.checked_sub(y),
                    "*" => x.checked_mul(y),
                    "/" => x.checked_div(y),
                    "%" => x.checked_rem(y),
                    _ => None,
                });
            }
            let (x, y) = (
                a.as_f64().ok_or_else(invalid)?,
                b.as_f64().ok_or_else(invalid)?,
            );
            return float(match op {
                "+" => x + y,
                "-" => x - y,
                "*" => x * y,
                "/" => x / y,
                "%" => x % y,
                _ => return Err(invalid()),
            });
        }
    })
}
mod containers;
mod grouping;
mod scalars;
mod subquery;
pub(super) use scalars::range_prefix;
#[cfg(feature = "temporal")]
mod temporal;

pub fn eval(expr: &Expr, row: &Row, params: &Params) -> Result<Value> {
    eval_with_budget(expr, row, params, &Budget::default())
}

pub fn eval_with_budget(expr: &Expr, row: &Row, params: &Params, budget: &Budget) -> Result<Value> {
    Ok(operand(expr, row, params, budget)?.into_owned())
}

pub(super) fn evaluate(
    expr: &Expr,
    row: &Row,
    params: &Params,
    budget: &Budget,
    graph: Option<&Graph>,
) -> Result<Value> {
    Ok(scoped(expr, Scope::Row(row, graph), params, budget)?.into_owned())
}

// Predicates can inspect a bound list or property directly. In particular,
// matching a single item in $ids must not clone the entire list per input row.
pub(crate) fn operand<'a>(
    expr: &'a Expr,
    row: &'a Row,
    params: &'a Params,
    budget: &Budget,
) -> Result<Cow<'a, Value>> {
    scoped(expr, Scope::Row(row, None), params, budget)
}

// Quantifiers may nest and shadow one another. Borrow each element and the
// outer row for the duration of a single predicate, including owned inputs.
#[derive(Clone, Copy)]
enum Scope<'a> {
    Row(&'a Row, Option<&'a Graph>),
    Local(&'a str, &'a Value, &'a Scope<'a>),
}

impl<'a> Scope<'a> {
    fn get(self, name: &str) -> Option<&'a Value> {
        match self {
            Self::Row(row, _) => row.get(name),
            Self::Local(key, value, _) if key == name => Some(value),
            Self::Local(_, _, outer) => outer.get(name),
        }
    }
}

fn quantified(q: &QuantifierExpr, outer: Scope, params: &Params, budget: &Budget) -> Result<Value> {
    let values = scoped(&q.input, outer, params, budget)?;
    budget.check()?;
    if values.is_null() {
        return Ok(Value::Null);
    }
    let mut found = false;
    let mut unknown = false;
    for item in values.as_array().ok_or_else(invalid)? {
        budget.tick(1)?;
        let local = Scope::Local(&q.var, item, &outer);
        let result = boolean(scoped(&q.predicate, local, params, budget)?.as_ref())?;
        match (q.kind, result) {
            (Quantifier::All, Some(false)) | (Quantifier::None, Some(true)) => {
                return Ok(Value::Bool(false));
            }
            (Quantifier::Any, Some(true)) => return Ok(Value::Bool(true)),
            (Quantifier::Single, Some(true)) if found => return Ok(Value::Bool(false)),
            (Quantifier::Single, Some(true)) => found = true,
            (_, None) => unknown = true,
            _ => {}
        }
    }
    Ok(if unknown {
        Value::Null
    } else {
        Value::Bool(match q.kind {
            Quantifier::All | Quantifier::None => true,
            Quantifier::Any => false,
            Quantifier::Single => found,
        })
    })
}

// The primary-key link operator borrows its UNWIND item directly. It must
// still apply the same dynamic type checks and component reads as a row.
pub(super) fn property<'a>(
    value: &'a Value,
    key: &str,
    _budget: &Budget,
) -> Result<Cow<'a, Value>> {
    #[cfg(feature = "temporal")]
    if temporal::tag(value).is_some() {
        _budget.tick(1)?;
        return temporal::component(value, key).map(Cow::Owned);
    }
    if !value.is_null() && !value.is_object() {
        return Err(invalid());
    }
    Ok(Cow::Borrowed(&value[key]))
}

fn scoped<'a>(
    expr: &'a Expr,
    row: Scope<'a>,
    params: &'a Params,
    budget: &Budget,
) -> Result<Cow<'a, Value>> {
    Ok(Cow::Owned(match expr {
        Expr::Literal(v) => return Ok(Cow::Borrowed(v)),
        Expr::Param(k) => {
            let value = params
                .get(k)
                .ok_or_else(|| Error::new("bind", format!("missing parameter {k}")))?;
            return Ok(Cow::Borrowed(value));
        }
        Expr::Var(k) => return Ok(Cow::Borrowed(row.get(k).ok_or_else(invalid)?)),
        Expr::Property(var, key) => {
            return property(row.get(var).ok_or_else(invalid)?, key, budget);
        }
        Expr::List(x) => {
            budget.tick(x.len())?;
            budget.charge(x.len().saturating_mul(size_of::<Value>()))?;
            Value::Array(
                x.iter()
                    .map(|e| scoped(e, row, params, budget).map(Cow::into_owned))
                    .collect::<Result<_>>()?,
            )
        }
        Expr::Map(fields) => {
            let mut out = Props::new();
            for (key, expr) in fields {
                budget.tick(1)?;
                let value = scoped(expr, row, params, budget)?;
                budget.charge(64 + key.len() + super::value_cost(&value))?;
                if out.insert(key.clone(), value.into_owned()).is_some() {
                    return Err(Error::new("bind", "duplicate map key"));
                }
            }
            Value::Object(out)
        }
        Expr::Index(expr, key) => {
            budget.tick(1)?;
            let input = scoped(expr, row, params, budget)?;
            let key = scoped(key, row, params, budget)?;
            return containers::index(input, &key);
        }
        Expr::Slice(slice) => containers::slice(slice, row, params, budget)?,
        Expr::Quantified(q) => quantified(q, row, params, budget)?,
        Expr::Subquery(q) => subquery::evaluate(q, row, params, budget)?,
        Expr::Comprehension(c) => containers::comprehension(c, row, params, budget)?,
        Expr::Star | Expr::Distinct(_) => return Err(invalid()),
        Expr::Unary(op, e) => {
            let v = scoped(e, row, params, budget)?;
            match op.as_str() {
                "IS NULL" => json!(v.is_null()),
                "IS NOT NULL" => json!(!v.is_null()),
                _ if v.is_null() => Value::Null,
                "NOT" => json!(!v.as_bool().ok_or_else(invalid)?),
                "+" if v.is_number() => return Ok(v),
                "-" => binary(json!(0), "-", v.into_owned())?,
                _ => return Err(invalid()),
            }
        }
        Expr::Binary(l, op, r) => {
            let a = scoped(l, row, params, budget)?;
            match (op.as_str(), a.as_bool()) {
                ("AND", Some(false)) | ("OR", Some(true)) => return Ok(a),
                _ => {}
            }
            let b = scoped(r, row, params, budget)?;
            match op.as_str() {
                "IN" => membership(&a, &b, budget)?,
                "+" if a.is_array() || b.is_array() => containers::concat(a, b, budget)?,
                "=" | "<>" | "<" | "<=" | ">" | ">=" => {
                    Value::from(comparison(&a, op, &b, budget)?)
                }
                _ => binary(a.into_owned(), op, b.into_owned())?,
            }
        }
        Expr::Case(case) => {
            let subject = case
                .subject
                .as_ref()
                .map(|e| scoped(e, row, params, budget))
                .transpose()?;
            for (when, then) in &case.branches {
                budget.tick(1)?;
                let condition = scoped(when, row, params, budget)?;
                let matches = match &subject {
                    Some(value) => equal(value, &condition, budget)?,
                    None => boolean(&condition)?,
                };
                if matches == Some(true) {
                    return scoped(then, row, params, budget);
                }
            }
            if let Some(fallback) = &case.fallback {
                return scoped(fallback, row, params, budget);
            }
            Value::Null
        }
        Expr::Call(name, args) if name.eq_ignore_ascii_case("coalesce") => {
            for arg in args {
                let v = scoped(arg, row, params, budget)?;
                if !v.is_null() {
                    return Ok(v);
                }
            }
            Value::Null
        }
        Expr::Call(name, args) => {
            budget.tick(1)?;
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(scoped(arg, row, params, budget)?.into_owned());
            }
            scalars::call(&name.to_ascii_lowercase(), values, budget)?
        }
    }))
}
pub fn props(items: &[(String, Expr)], row: &Row, params: &Params) -> Result<Props> {
    props_with_budget(items, row, params, &Budget::default())
}

pub(super) fn props_with_budget(
    items: &[(String, Expr)],
    row: &Row,
    params: &Params,
    budget: &Budget,
) -> Result<Props> {
    items
        .iter()
        .map(|(k, e)| Ok((k.clone(), eval_with_budget(e, row, params, budget)?)))
        .collect()
}
fn aggregate(e: &Expr) -> Option<(String, &Expr)> {
    if let Expr::Call(name, args) = e {
        let n = name.to_ascii_lowercase();
        if matches!(
            n.as_str(),
            "count" | "sum" | "min" | "max" | "avg" | "collect"
        ) {
            return Some((n, args.first()?));
        }
    }
    None
}
fn reduce(
    name: &str,
    arg: &Expr,
    rows: &[Row],
    params: &Params,
    budget: &Budget,
    graph: Option<&Graph>,
) -> Result<Value> {
    if name == "count" && matches!(arg, Expr::Star) {
        return Ok(json!(rows.len()));
    }
    let (arg, mut seen) = match arg {
        Expr::Distinct(inner) => (inner.as_ref(), Some(BTreeSet::new())),
        _ => (arg, None),
    };
    let mut n = 0usize;
    let mut items = Vec::new();
    let mut out = if matches!(name, "sum" | "avg") {
        json!(0)
    } else {
        Value::Null
    };
    for r in rows {
        budget.tick(1)?;
        let v = evaluate(arg, r, params, budget, graph)?;
        if v.is_null() {
            continue;
        }
        let v = if let Some(seen) = &mut seen {
            let Some(v) = grouping::unique(seen, v, budget)? else {
                continue;
            };
            v
        } else {
            v
        };
        n += 1;
        match name {
            "collect" => {
                budget.charge(super::value_cost(&v))?;
                items.push(v)
            }
            "sum" | "avg" => out = binary(out, "+", v)?,
            "max" | "min" if out.is_null() || compare(&v, &out).is_lt() == (name == "min") => {
                out = v
            }
            _ => {}
        }
    }
    Ok(match name {
        "count" => json!(n),
        "collect" => Value::Array(items),
        "avg" if n == 0 => Value::Null,
        "avg" => float(out.as_f64().ok_or_else(invalid)? / n as f64)?,
        _ => out,
    })
}

pub(crate) mod order;

pub fn project(
    proj: &Projection,
    rows: Vec<Row>,
    params: &Params,
    budget: &Budget,
) -> Result<Output> {
    project_on(proj, rows, params, budget, None)
}

pub(super) fn project_on(
    proj: &Projection,
    rows: Vec<Row>,
    params: &Params,
    budget: &Budget,
    graph: Option<&Graph>,
) -> Result<Output> {
    let mut items = Vec::new();
    for (expr, alias) in &proj.items {
        if matches!(expr, Expr::Star) {
            if let Some(first) = rows.first() {
                items.extend(
                    first
                        .keys()
                        .map(|key| (Expr::Var(key.clone()), key.clone())),
                );
            }
        } else {
            items.push((expr.clone(), alias.clone()))
        }
    }
    let columns: Vec<_> = items.iter().map(|(_, k)| k.clone()).collect();
    // Classify once, avoiding per-row function name allocation and case folding.
    let reductions: Vec<_> = items.iter().map(|(e, _)| aggregate(e)).collect();
    let has_agg = reductions.iter().any(Option::is_some);
    let mut seen = BTreeSet::new();
    let mut window = order::Window::new(proj, &columns, params);
    let needs_scope = proj.filter.is_some() || window.needs_scope();
    let consume_var = !needs_scope && items.len() == 1;
    let mut emit = |mut scope: Row, group: &[Row], grouped: Vec<Value>| -> Result<()> {
        budget.tick(1)?;
        let mut grouped = grouped.into_iter();
        let mut vals = Vec::with_capacity(items.len());
        for ((expr, _), reduction) in items.iter().zip(&reductions) {
            let v = if let Some((name, arg)) = reduction {
                reduce(name, arg, group, params, budget, graph)?
            } else if has_agg {
                grouped.next().ok_or_else(invalid)?
            } else if consume_var && let Expr::Var(k) = expr {
                scope.remove(k).ok_or_else(invalid)?
            } else {
                evaluate(expr, &scope, params, budget, graph)?
            };
            budget.charge(super::value_cost(&v).saturating_add(32))?;
            vals.push(v);
        }
        if let Some(f) = &proj.filter {
            // WITH WHERE sees only the projected names. An older variable
            // hidden by WITH must not capture a fresh inner pattern binding.
            let projected = columns.iter().cloned().zip(vals.iter().cloned()).collect();
            if boolean(&evaluate(f, &projected, params, budget, graph)?)? != Some(true) {
                return Ok(());
            }
            scope.extend(projected);
        } else if needs_scope {
            scope.extend(columns.iter().cloned().zip(vals.iter().cloned()));
        }
        if proj.distinct {
            let key = Value::Array(vals);
            let Some(key) = grouping::unique(&mut seen, key, budget)? else {
                return Ok(());
            };
            let Value::Array(unique) = key else {
                unreachable!("constructed an array");
            };
            vals = unique;
        }
        window.push(vals, &scope, params, budget)
    };
    if has_agg {
        let keys: Vec<_> = items
            .iter()
            .zip(&reductions)
            .filter_map(|((expr, _), op)| op.is_none().then_some(expr))
            .collect();
        if keys.is_empty() {
            // Empty input still produces one aggregate row.
            let scope = if needs_scope {
                rows.first().cloned().unwrap_or_default()
            } else {
                Row::new()
            };
            emit(scope, &rows, Vec::new())?;
        } else {
            let mut groups = BTreeMap::new();
            for row in rows {
                budget.tick(1)?;
                let key = keys
                    .iter()
                    .map(|e| evaluate(e, &row, params, budget, graph))
                    .collect::<Result<Vec<_>>>()?;
                grouping::append(&mut groups, key, row, budget)?;
            }
            for (key, group) in groups {
                let scope = if needs_scope {
                    group.first().cloned().unwrap_or_default()
                } else {
                    Row::new()
                };
                emit(scope, &group, key.into_values()?)?;
            }
        }
    } else {
        for row in rows {
            emit(row, &[], Vec::new())?;
        }
    }
    let rows = window.finish(proj, params, budget)?;
    Ok(Output { columns, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_membership_and_boolean_logic() -> Result<()> {
        let budget = Budget::default();
        assert_eq!(
            membership(&json!(1), &json!([2, null]), &budget)?,
            Value::Null
        );
        assert_eq!(
            membership(&json!(1), &json!([null, 1]), &budget)?,
            json!(true)
        );
        assert_eq!(binary(json!(false), "AND", Value::Null)?, json!(false));
        assert_eq!(binary(Value::Null, "XOR", json!(true))?, Value::Null);
        Ok(())
    }

    #[test]
    fn arithmetic_does_not_silently_wrap() {
        assert!(binary(json!(i64::MIN), "/", json!(-1)).is_err());
        assert!(binary(json!(1.0), "/", json!(0)).is_err());
        assert!(compare(&json!(i64::MAX), &json!(9223372036854775808.0)).is_lt());
        assert!(compare(&json!(-1), &json!(-1.5)).is_gt());
    }
}
