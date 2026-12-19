//! Scalar expressions and materialized projection. All ASTs must be bound first.
use pavodb_contracts::*;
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
fn compare(a: &Value, b: &Value) -> Ordering {
    use Value::*;
    let rank = |v: &Value| match v {
        Object(_) => 0,
        Array(_) => 1,
        String(_) => 2,
        Bool(_) => 3,
        Number(_) => 4,
        Null => 5,
    };
    match (a, b) {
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
        (Null, Null) => Ordering::Equal,
        _ => rank(a)
            .cmp(&rank(b))
            .then_with(|| a.to_string().cmp(&b.to_string())),
    }
}
fn int_float(i: i64, f: f64) -> Ordering {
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
        "=" => json!(compare(&a, &b).is_eq()),
        "<>" => json!(!compare(&a, &b).is_eq()),
        ">" => json!(compare(&a, &b).is_gt()),
        "<" => json!(compare(&a, &b).is_lt()),
        ">=" => json!(compare(&a, &b).is_ge()),
        "<=" => json!(compare(&a, &b).is_le()),
        "IN" => {
            let list = b.as_array().ok_or_else(invalid)?;
            if list.iter().any(|v| compare(&a, v).is_eq()) {
                json!(true)
            } else if list.iter().any(Value::is_null) {
                Value::Null
            } else {
                json!(false)
            }
        }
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
fn function(name: &str, v: Value) -> Result<Value> {
    if v.is_null() {
        return Ok(v);
    }
    let string = || v.as_str().ok_or_else(invalid);
    let attr = |key: &str| v.get(key).cloned().ok_or_else(invalid);
    Ok(match name {
        "lower" => json!(string()?.to_lowercase()),
        "upper" => json!(string()?.to_uppercase()),
        "tostring" if v.is_string() => v,
        "tostring" => json!(v.to_string()),
        "size" | "length" => json!(match &v {
            Value::String(x) => x.chars().count(),
            Value::Array(x) => x.len(),
            _ => v["_rels"].as_array().ok_or_else(invalid)?.len(),
        }),
        "nodes" => attr("_nodes")?,
        "relationships" => attr("_rels")?,
        "label" | "type" => attr("_label")?,
        "labels" => json!([attr("_label")?]),
        "id" => attr("_id")?,
        "properties" => {
            let mut obj = v.as_object().ok_or_else(invalid)?.clone();
            obj.retain(|k, _| !k.starts_with('_'));
            Value::Object(obj)
        }
        _ => return Err(invalid()),
    })
}
pub fn eval(expr: &Expr, row: &Row, params: &Params) -> Result<Value> {
    Ok(match expr {
        Expr::Literal(v) => v.clone(),
        Expr::Param(k) => params
            .get(k)
            .cloned()
            .ok_or_else(|| Error::new("bind", format!("missing parameter {k}")))?,
        Expr::Var(k) => row.get(k).cloned().ok_or_else(invalid)?,
        Expr::Property(var, key) => row.get(var).ok_or_else(invalid)?[key].clone(),
        Expr::List(x) => Value::Array(
            x.iter()
                .map(|e| eval(e, row, params))
                .collect::<Result<_>>()?,
        ),
        Expr::Star => return Err(invalid()),
        Expr::Unary(op, e) => {
            let v = eval(e, row, params)?;
            match op.as_str() {
                "IS NULL" => json!(v.is_null()),
                "IS NOT NULL" => json!(!v.is_null()),
                _ if v.is_null() => v,
                "NOT" => json!(!v.as_bool().ok_or_else(invalid)?),
                "+" if v.is_number() => v,
                "-" => binary(json!(0), "-", v)?,
                _ => return Err(invalid()),
            }
        }
        Expr::Binary(l, op, r) => binary(eval(l, row, params)?, op, eval(r, row, params)?)?,
        Expr::Call(name, args) if name.eq_ignore_ascii_case("coalesce") => {
            for arg in args {
                let v = eval(arg, row, params)?;
                if !v.is_null() {
                    return Ok(v);
                }
            }
            Value::Null
        }
        Expr::Call(name, args) => function(
            &name.to_ascii_lowercase(),
            eval(args.first().ok_or_else(invalid)?, row, params)?,
        )?,
    })
}
pub fn props(items: &[(String, Expr)], row: &Row, params: &Params) -> Result<Props> {
    items
        .iter()
        .map(|(k, e)| Ok((k.clone(), eval(e, row, params)?)))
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
fn reduce(name: &str, arg: &Expr, rows: &[Row], params: &Params, budget: &Budget) -> Result<Value> {
    if name == "count" && matches!(arg, Expr::Star) {
        return Ok(json!(rows.len()));
    }
    let mut n = 0usize;
    let mut items = Vec::new();
    let mut out = if matches!(name, "sum" | "avg") {
        json!(0)
    } else {
        Value::Null
    };
    for r in rows {
        budget.tick(1)?;
        let v = eval(arg, r, params)?;
        if v.is_null() {
            continue;
        }
        n += 1;
        match name {
            "collect" => {
                budget.charge(v.to_string().len())?;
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

pub fn project(
    proj: &Projection,
    rows: Vec<Row>,
    params: &Params,
    budget: &Budget,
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
    let has_agg = items.iter().any(|(e, _)| aggregate(e).is_some());
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    let mut emit = |mut scope: Row, group: &[Row]| -> Result<()> {
        budget.tick(1)?;
        let mut vals = Vec::new();
        for (expr, _) in &items {
            let v = if let Some((name, arg)) = aggregate(expr) {
                reduce(&name, arg, group, params, budget)?
            } else {
                eval(expr, &scope, params)?
            };
            budget.charge(super::value_cost(&v).saturating_add(32))?;
            vals.push(v);
        }
        scope.extend(columns.iter().cloned().zip(vals.iter().cloned()));
        if let Some(f) = &proj.filter
            && boolean(&eval(f, &scope, params)?)? != Some(true)
        {
            return Ok(());
        }
        if proj.distinct && !seen.insert(json!(vals).to_string()) {
            return Ok(());
        }
        let order = proj
            .order
            .iter()
            .map(|(e, _)| eval(e, &scope, params))
            .collect::<Result<Vec<_>>>()?;
        result.push((vals, order));
        Ok(())
    };
    if has_agg {
        let keys = items
            .iter()
            .filter(|(e, _)| aggregate(e).is_none())
            .collect::<Vec<_>>();
        let mut groups = BTreeMap::<String, Vec<Row>>::new();
        if keys.is_empty() {
            groups.insert(String::new(), rows);
        } else {
            for row in rows {
                budget.tick(1)?;
                let key = keys
                    .iter()
                    .map(|(e, _)| eval(e, &row, params))
                    .collect::<Result<Vec<_>>>()?;
                groups
                    .entry(Value::Array(key).to_string())
                    .or_default()
                    .push(row)
            }
        }
        for group in groups.into_values() {
            emit(group.first().cloned().unwrap_or_default(), &group)?;
        }
    } else {
        for row in rows {
            emit(row, &[])?;
        }
    }
    if !proj.order.is_empty() {
        result.sort_by(|(_, left), (_, right)| {
            for ((x, y), (_, desc)) in left.iter().zip(right).zip(&proj.order) {
                let cmp = compare(x, y);
                if !cmp.is_eq() {
                    return if *desc { cmp.reverse() } else { cmp };
                }
            }
            Ordering::Equal
        });
    }
    let bound = |expr: &Option<Expr>, default| -> Result<usize> {
        if let Some(e) = expr {
            eval(e, &Row::new(), params)?
                .as_u64()
                .and_then(|x| usize::try_from(x).ok())
                .ok_or_else(invalid)
        } else {
            Ok(default)
        }
    };
    let rows = result
        .into_iter()
        .skip(bound(&proj.skip, 0)?)
        .take(bound(&proj.limit, usize::MAX)?)
        .map(|(v, _)| v)
        .collect();
    Ok(Output { columns, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_membership_and_boolean_logic() -> Result<()> {
        assert_eq!(binary(json!(1), "IN", json!([2, null]))?, Value::Null);
        assert_eq!(binary(json!(1), "IN", json!([null, 1]))?, json!(true));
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
