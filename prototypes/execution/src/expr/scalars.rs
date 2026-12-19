//! Bound scalar calls. Coalesce is lazy and stays in the expression evaluator.
use super::{float, integer, invalid};
use pavodb_contracts::*;

fn too_large() -> Error {
    Error::new("budget", "scalar result too large")
}

fn int(value: &Value) -> Result<i64> {
    value.as_i64().ok_or_else(invalid)
}
fn index(value: &Value) -> Result<usize> {
    usize::try_from(int(value)?).map_err(|_| invalid())
}
fn text(value: &Value) -> Result<&str> {
    value.as_str().ok_or_else(invalid)
}

fn array(count: usize, budget: &Budget) -> Result<Vec<Value>> {
    budget.tick(count)?;
    budget.charge(
        count
            .checked_mul(size_of::<Value>())
            .ok_or_else(too_large)?,
    )?;
    let mut out = Vec::new();
    out.try_reserve_exact(count).map_err(|_| too_large())?;
    Ok(out)
}

// Called only on a read statement's initial UNWIND. The next projection
// must pass through just the item. Do not bypass evaluation of later rows
// if they can change a group, order, predicate, value, error or side effect.
pub(crate) fn range_prefix(
    expr: &Expr,
    var: &str,
    next: &Clause,
    params: &Params,
    budget: &Budget,
) -> Option<Result<Value>> {
    use super::order::hint;
    let Expr::Call(name, args) = expr else {
        return None;
    };
    let (Clause::With(p) | Clause::Return(p)) = next else {
        return None;
    };
    if !name.eq_ignore_ascii_case("range")
        || p.distinct
        || p.filter.is_some()
        || !p.order.is_empty()
        || p.items.is_empty()
        || p.items
            .iter()
            .any(|(e, _)| !matches!(e,Expr::Var(v) if v==var))
    {
        return None;
    }
    let skip = if p.skip.is_some() {
        hint(p.skip.as_ref(), params)?
    } else {
        0
    };
    let cap = skip.checked_add(hint(p.limit.as_ref(), params)?)?;
    let number = |expr: &Expr| match expr {
        Expr::Literal(v) => v.as_i64(),
        Expr::Param(k) => params.get(k)?.as_i64(),
        _ => None,
    };
    let (start, stop, step) = match args.as_slice() {
        [a, b] => (number(a)?, number(b)?, 1),
        [a, b, c] => (number(a)?, number(b)?, number(c)?),
        _ => return None,
    };
    Some(
        budget
            .tick(1)
            .and_then(|_| range(start, stop, step, Some(cap), budget)),
    )
}

fn range(start: i64, stop: i64, step: i64, cap: Option<usize>, budget: &Budget) -> Result<Value> {
    if step == 0 {
        return Err(Error::new("execute", "range step cannot be zero"));
    }
    if (step > 0 && start > stop) || (step < 0 && start < stop) {
        return Ok(Value::Array(Vec::new()));
    }
    // The inclusive INT64 domain has 2^64 values, one more than u64::MAX.
    let total = u128::from(start.abs_diff(stop) / step.unsigned_abs()) + 1;
    let count =
        usize::try_from(cap.map_or(total, |n| total.min(n as u128))).map_err(|_| too_large())?;
    let mut out = array(count, budget)?;
    let mut next = start;
    for j in 0..count {
        if j.is_multiple_of(1024) {
            budget.check()?;
        }
        if j != 0 {
            next = next.checked_add(step).ok_or_else(invalid)?;
        }
        out.push(Value::from(next));
    }
    Ok(Value::Array(out))
}

fn split(s: &str, delimiter: &str, budget: &Budget) -> Result<Value> {
    budget.charge(s.len())?;
    let fields = if delimiter.is_empty() {
        let mut fields = array(s.chars().count(), budget)?;
        fields.extend(s.chars().map(|ch| Value::String(ch.to_string())));
        fields
    } else {
        let mut fields = array(s.split(delimiter).count(), budget)?;
        fields.extend(s.split(delimiter).map(Value::from));
        fields
    };
    Ok(Value::Array(fields))
}

fn replace(s: &str, from: &str, to: &str, budget: &Budget) -> Result<Value> {
    // UTF-8 boundaries, including both endpoints, count for an empty search term.
    let n = s.matches(from).count();
    let size = n
        .checked_mul(to.len())
        .and_then(|extra| (s.len() - n * from.len()).checked_add(extra))
        .ok_or_else(too_large)?;
    budget.tick(n)?;
    budget.charge(size)?;
    let mut out = String::new();
    out.try_reserve_exact(size).map_err(|_| too_large())?;
    let mut offset = 0;
    for (i, _) in s.match_indices(from) {
        out.push_str(&s[offset..i]);
        out.push_str(to);
        offset = i + from.len();
    }
    out.push_str(&s[offset..]);
    Ok(Value::String(out))
}

// Truncate base-10 text without an intermediate f64. This keeps every
// integer bit near 2^53 and both asymmetric INT64 boundaries.
fn decimal_integer(input: &str) -> Option<i64> {
    let text = input.trim();
    if !text.contains(['.', 'e', 'E']) {
        return text.parse().ok();
    }
    let (sign, unsigned) = match text.as_bytes().first()? {
        b'-' => (-1, &text[1..]),
        b'+' => (1, &text[1..]),
        _ => (1, text),
    };
    let (mantissa, power) = match unsigned.split_once(['e', 'E']) {
        Some((value, exponent)) => (value, exponent.parse::<i32>().ok()?),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut places = whole.len().saturating_add_signed(power as isize);
    let mut value = 0i64;
    for byte in whole.bytes().chain(fraction.bytes()) {
        if !byte.is_ascii_digit() {
            return None;
        }
        if places != 0 {
            value = value
                .checked_mul(10)?
                .checked_add(sign * i64::from(byte - b'0'))?;
            places -= 1;
        } else if byte != b'0' && matches!(value, i64::MIN | i64::MAX) {
            // The exact input lies outside the representable interval.
            return None;
        }
    }
    if value == 0 || places == 0 {
        return Some(value);
    }
    // An exponent may be enormous. Never iterate or allocate by its value.
    value.checked_mul(10i64.checked_pow(u32::try_from(places).ok()?)?)
}

fn convert(name: &str, v: &Value) -> Result<Value> {
    match (name, v) {
        ("tointeger", Value::String(s)) => Ok(json!(decimal_integer(s))),
        ("tointeger", Value::Bool(b)) => Ok(Value::from(i64::from(*b))),
        ("tointeger", Value::Number(n)) if n.is_i64() => Ok(v.clone()),
        ("tointeger", Value::Number(n)) if n.is_f64() => {
            let f = n.as_f64().ok_or_else(invalid)?;
            // i64::MAX rounds up to 2^63 as f64. Reject that exclusive bound.
            Ok(if (i64::MIN as f64..-(i64::MIN as f64)).contains(&f) {
                Value::from(f.trunc() as i64)
            } else {
                Value::Null
            })
        }
        ("tofloat", Value::String(s)) => Ok(json!(
            s.trim().parse::<f64>().ok().filter(|f| f.is_finite())
        )),
        ("tofloat", Value::Number(n)) => float(n.as_f64().ok_or_else(invalid)?),
        ("toboolean", Value::Bool(_)) => Ok(v.clone()),
        ("toboolean", Value::Number(_)) => Ok(Value::from(int(v)? != 0)),
        ("toboolean", Value::String(s)) => Ok(match s.trim() {
            s if s.eq_ignore_ascii_case("true") => Value::Bool(true),
            s if s.eq_ignore_ascii_case("false") => Value::Bool(false),
            _ => Value::Null,
        }),
        _ => Err(invalid()),
    }
}

fn numeric(name: &str, v: &Value) -> Result<Value> {
    if name == "abs"
        && let Some(i) = v.as_i64()
    {
        return integer(i.checked_abs());
    }
    let x = v.as_f64().ok_or_else(invalid)?;
    float(match name {
        "abs" => x.abs(),
        "sign" => {
            return Ok(Value::from(if x == 0.0 {
                0
            } else if x < 0.0 {
                -1
            } else {
                1
            }));
        }
        "floor" => x.floor(),
        "ceil" => x.ceil(),
        "sqrt" => x.sqrt(),
        "round" if x.fract() == -0.5 => x.ceil(),
        "round" => x.round(),
        _ => return Err(invalid()),
    })
}

// Sample 53 bits for an exactly representable f64 in [0,1). The counter
// changes on each evaluation, even within the same projected row.
fn sample() -> f64 {
    use std::cell::Cell;
    use std::hash::{BuildHasher, RandomState};
    thread_local! {
        static STREAM: (RandomState, Cell<u64>) = (RandomState::new(), Cell::new(0));
    }
    STREAM.with(|(state, counter)| {
        let n = counter.get();
        counter.set(n.wrapping_add(1));
        (state.hash_one(n) >> 11) as f64 / ((1u64 << 53) as f64)
    })
}

pub(super) fn call(name: &str, mut args: Vec<Value>, budget: &Budget) -> Result<Value> {
    if args.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    for value in &args {
        if let Value::String(s) = value {
            budget.tick(s.len().div_ceil(64))?;
        }
    }
    #[cfg(feature = "temporal")]
    if name == "timestamp" && args.is_empty() {
        return super::temporal::timestamp(budget);
    }
    #[cfg(feature = "temporal")]
    if let Some((kind, source)) = TemporalClock::function(name, args.len()) {
        if args.len() > 1 {
            return Err(invalid());
        }
        return super::temporal::clock(kind, source, args.first(), budget);
    }
    #[cfg(feature = "temporal")]
    if matches!(
        name,
        "duration.between" | "duration.inmonths" | "duration.indays" | "duration.inseconds"
    ) {
        return super::temporal::difference(name, &args, budget);
    }
    #[cfg(feature = "temporal")]
    if let Some(kind) = name
        .strip_suffix(".truncate")
        .and_then(TemporalKind::from_name)
        .filter(|k| *k != TemporalKind::Duration)
    {
        return super::temporal::truncate(kind, &args, budget);
    }
    #[cfg(feature = "temporal")]
    if matches!(name, "datetime.fromepoch" | "datetime.fromepochmillis") {
        return super::temporal::epoch(&args, budget);
    }
    #[cfg(feature = "temporal")]
    if let [arg] = args.as_slice() {
        if let Some(kind) = TemporalKind::from_name(name) {
            return super::temporal::construct(kind, arg, budget);
        }
        if super::temporal::tag(arg).is_some() {
            if name == "tostring" {
                return Ok(arg["iso"].clone());
            }
            return Err(invalid());
        }
    }
    match (name, args.as_slice()) {
        ("rand", []) => return float(sample()),
        ("range", [a, b]) => return range(int(a)?, int(b)?, 1, None, budget),
        ("range", [a, b, step]) => return range(int(a)?, int(b)?, int(step)?, None, budget),
        ("replace", [x, y, z]) => return replace(text(x)?, text(y)?, text(z)?, budget),
        ("split", [x, y]) => return split(text(x)?, text(y)?, budget),
        ("string_split", [s, d]) => {
            let delim = text(d)?;
            if delim.is_empty() {
                return Err(Error::new(
                    "execute",
                    "string_split requires a nonempty delimiter",
                ));
            }
            let mut fields = split(text(s)?, delim, budget)?;
            if let Value::Array(items) = &mut fields {
                items.retain(|item| item != "");
            }
            return Ok(fields);
        }
        ("substr", [s, start, length]) => {
            let s = text(s)?;
            let (start, len) = (int(start)?, int(length)?);
            if start <= 0 || len <= 0 {
                return Ok(Value::String(String::new()));
            }
            budget.charge(s.len())?;
            return Ok(Value::String(
                s.chars()
                    .skip(usize::try_from(start - 1).unwrap_or(usize::MAX))
                    .take(usize::try_from(len).unwrap_or(usize::MAX))
                    .collect(),
            ));
        }
        ("list_extract", [v, pos]) => {
            let items = v.as_array().ok_or_else(invalid)?;
            let idx = int(pos)?;
            let offset = if idx < 0 {
                (items.len() as i128) + i128::from(idx)
            } else {
                i128::from(idx) - 1
            };
            let n = usize::try_from(offset).map_err(|_| invalid())?;
            if n >= items.len() {
                return Err(Error::new("execute", "list_extract index outside list"));
            }
            let Value::Array(mut owned) = args.swap_remove(0) else {
                return Err(invalid());
            };
            return Ok(owned.swap_remove(n));
        }
        ("list_reverse", [v]) if v.is_array() => {
            budget.tick(v.as_array().map_or(0, Vec::len))?;
            let Value::Array(mut owned) = args.swap_remove(0) else {
                return Err(invalid());
            };
            owned.reverse();
            return Ok(Value::Array(owned));
        }
        ("round", [v, digits]) => {
            let places = int(digits)?;
            if !(-308..=308).contains(&places) {
                return Err(invalid());
            }
            let x = v.as_f64().ok_or_else(invalid)?;
            let scale = 10f64.powi(places as i32);
            return float((x * scale).round() / scale);
        }
        ("substring", [x, y] | [x, y, _]) | ("left" | "right", [x, y]) => {
            let s = text(x)?;
            let at = index(y)?;
            let (skip, take) = match name {
                "left" => (0, at),
                "right" => (s.chars().count().saturating_sub(at), at),
                _ => (
                    at,
                    args.get(2).map(index).transpose()?.unwrap_or(usize::MAX),
                ),
            };
            budget.charge(s.len())?;
            return Ok(Value::String(s.chars().skip(skip).take(take).collect()));
        }
        (_, [_]) => {}
        _ => return Err(invalid()),
    }
    let v = args.pop().ok_or_else(invalid)?;
    let attr = |key: &str| v.get(key).cloned().ok_or_else(invalid);
    Ok(match name {
        "tointeger" | "tofloat" | "toboolean" => return convert(name, &v),
        "abs" | "sign" | "floor" | "ceil" | "sqrt" | "round" => return numeric(name, &v),
        "lower" | "tolower" | "upper" | "toupper" | "trim" | "ltrim" | "rtrim" | "reverse"
            if v.is_string() =>
        {
            let s = text(&v)?;
            budget.charge(s.len())?;
            Value::String(match name {
                "lower" | "tolower" => s.to_lowercase(),
                "upper" | "toupper" => s.to_uppercase(),
                "trim" => s.trim().to_owned(),
                "ltrim" => s.trim_start().to_owned(),
                "rtrim" => s.trim_end().to_owned(),
                _ => s.chars().rev().collect(),
            })
        }
        "head" | "last" | "tail" | "reverse" => {
            let Value::Array(mut list) = v else {
                return Err(invalid());
            };
            match name {
                "head" => list.into_iter().next().unwrap_or(Value::Null),
                "last" => list.pop().unwrap_or(Value::Null),
                _ => {
                    budget.tick(list.len())?;
                    if name == "reverse" {
                        list.reverse();
                    } else if !list.is_empty() {
                        list.remove(0);
                    }
                    Value::Array(list)
                }
            }
        }
        "isempty" => Value::Bool(match &v {
            Value::String(s) => s.is_empty(),
            Value::Array(list) => list.is_empty(),
            Value::Object(map) => map.is_empty(),
            _ => return Err(invalid()),
        }),
        "keys" => {
            let Value::Object(map) = v else {
                return Err(invalid());
            };
            let mut keys = array(map.len(), budget)?;
            keys.extend(
                map.into_iter()
                    .filter(|(k, _)| !k.starts_with('_'))
                    .map(|(k, _)| Value::String(k)),
            );
            Value::Array(keys)
        }
        "tostring" if v.is_string() => v,
        "tostring" => Value::String(v.to_string()),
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
            let Value::Object(mut obj) = v else {
                return Err(invalid());
            };
            obj.retain(|k, _| !k.starts_with('_'));
            Value::Object(obj)
        }
        _ => return Err(invalid()),
    })
}
