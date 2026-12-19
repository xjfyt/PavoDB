//! Zero-based Cypher list access and map lookups. The one-based
//! list_extract() dialect function intentionally has different bounds.
use super::*;

pub(super) fn comprehension(
    expr: &ComprehensionExpr,
    row: Scope,
    params: &Params,
    budget: &Budget,
) -> Result<Value> {
    let input = scoped(&expr.input, row, params, budget)?;
    budget.check()?;
    if input.is_null() {
        return Ok(Value::Null);
    }
    let mut out = Vec::new();
    for item in input.as_array().ok_or_else(invalid)? {
        budget.tick(1)?;
        let local = Scope::Local(&expr.var, item, &row);
        if let Some(filter) = &expr.filter
            && boolean(scoped(filter, local, params, budget)?.as_ref())? != Some(true)
        {
            continue;
        }
        let result = match &expr.projection {
            Some(projection) => scoped(projection, local, params, budget)?,
            None => Cow::Borrowed(item),
        };
        budget.charge(crate::value_cost(&result))?;
        out.push(result.into_owned());
    }
    Ok(Value::Array(out))
}

pub(super) fn concat(a: Cow<Value>, b: Cow<Value>, budget: &Budget) -> Result<Value> {
    if a.is_null() || b.is_null() {
        return Ok(Value::Null);
    }
    let mut out = Vec::new();
    for v in [a, b] {
        budget.tick(v.as_array().map_or(1, Vec::len))?;
        budget.charge(crate::value_cost(&v))?;
        match v.into_owned() {
            Value::Array(list) => out.extend(list),
            scalar => out.push(scalar),
        }
    }
    Ok(Value::Array(out))
}

fn offset(value: &Value, len: usize) -> Result<i128> {
    let i = value.as_i64().ok_or_else(invalid)?;
    Ok(if i < 0 {
        len as i128 + i128::from(i)
    } else {
        i128::from(i)
    })
}

pub(super) fn index<'a>(input: Cow<'a, Value>, key: &Value) -> Result<Cow<'a, Value>> {
    if input.is_null() || key.is_null() {
        return Ok(Cow::Owned(Value::Null));
    }
    #[cfg(feature = "temporal")]
    if temporal::tag(&input).is_some() {
        return temporal::component(&input, key.as_str().ok_or_else(invalid)?).map(Cow::Owned);
    }
    let item = match input {
        Cow::Borrowed(Value::Array(list)) => usize::try_from(offset(key, list.len())?)
            .ok()
            .and_then(|i| list.get(i))
            .map(Cow::Borrowed),
        Cow::Owned(Value::Array(mut list)) => usize::try_from(offset(key, list.len())?)
            .ok()
            .filter(|i| *i < list.len())
            .map(|i| Cow::Owned(list.swap_remove(i))),
        Cow::Borrowed(Value::Object(map)) => map
            .get(key.as_str().ok_or_else(invalid)?)
            .map(Cow::Borrowed),
        Cow::Owned(Value::Object(mut map)) => map
            .remove(key.as_str().ok_or_else(invalid)?)
            .map(Cow::Owned),
        _ => return Err(invalid()),
    };
    Ok(item.unwrap_or(Cow::Owned(Value::Null)))
}

pub(super) fn slice(s: &SliceExpr, row: Scope, params: &Params, budget: &Budget) -> Result<Value> {
    budget.tick(1)?;
    let list = scoped(&s.list, row, params, budget)?;
    let start = s
        .start
        .as_ref()
        .map(|e| scoped(e, row, params, budget))
        .transpose()?;
    let end = s
        .end
        .as_ref()
        .map(|e| scoped(e, row, params, budget))
        .transpose()?;
    if list.is_null() || start.iter().chain(&end).any(|x| x.is_null()) {
        return Ok(Value::Null);
    }
    let values = list.as_array().ok_or_else(invalid)?;
    let bound = |v: Option<&Value>, default| -> Result<usize> {
        Ok(match v {
            Some(v) => offset(v, values.len())?.clamp(0, values.len() as i128) as usize,
            None => default,
        })
    };
    let from = bound(start.as_deref(), 0)?;
    let to = bound(end.as_deref(), values.len())?;
    let items = &values[from.min(to)..to];
    budget.tick(items.len())?;
    let mut out = Vec::new();
    for item in items {
        budget.charge(crate::value_cost(item))?;
        out.push(item.clone());
    }
    Ok(Value::Array(out))
}
