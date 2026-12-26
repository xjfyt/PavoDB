//! Correlated read patterns share the caller's snapshot, parameters and limits.
use super::*;
use crate::{Context, row_cost, validate_hops, value_cost};

impl<'a> Scope<'a> {
    fn read_row(self, budget: &Budget) -> Result<(&'a Graph, Cow<'a, Row>)> {
        match self {
            Self::Row(row, Some(graph)) => Ok((graph, Cow::Borrowed(row))),
            Self::Row(_, None) => Err(Error::new("bind", "read subquery requires a graph scope")),
            Self::Local(key, value, outer) => {
                let (graph, mut row) = outer.read_row(budget)?;
                if matches!(row, Cow::Borrowed(_)) {
                    budget.charge(row_cost(&row))?;
                }
                budget.charge(64 + key.len() + value_cost(value))?;
                row.to_mut().insert(key.to_owned(), value.clone());
                Ok((graph, row))
            }
        }
    }
}

pub(super) fn evaluate(
    query: &ReadSubquery,
    outer: Scope,
    params: &Params,
    budget: &Budget,
) -> Result<Value> {
    budget.tick(1)?;
    let (graph, row) = outer.read_row(budget)?;
    let start = &query.pattern.start;
    let bound = start.var.as_ref().is_some_and(|v| row.contains_key(v));
    let keyed = start
        .label
        .as_ref()
        .and_then(|label| graph.tables.get(label))
        .and_then(|schema| schema.primary_key.as_ref())
        .is_some_and(|pk| start.props.iter().any(|(key, _)| key == pk));
    if !bound && !keyed {
        return Err(Error::new("bind", "unbound subquery start"));
    }
    validate_hops(std::slice::from_ref(&query.pattern), false)?;
    let mut rows = Vec::new();
    Context { params, budget }.matches(graph, &row, &query.pattern, None, None, &mut rows)?;
    let mut count = 0i64;
    for row in rows {
        budget.tick(1)?;
        if let Some(filter) = &query.filter
            && boolean(&eval_with_budget(filter, &row, params, budget)?)? != Some(true)
        {
            continue;
        }
        if query.kind == ReadKind::Exists {
            return Ok(Value::Bool(true));
        }
        count = count.checked_add(1).ok_or_else(invalid)?;
    }
    Ok(match query.kind {
        ReadKind::Count => json!(count),
        ReadKind::Exists => Value::Bool(false),
    })
}
