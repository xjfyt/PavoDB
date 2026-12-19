//! Read bound node and directed one-hop MATCH plans from owned records. The caller supplies
//! a catalogue and fallible, budgeted readers from the exact same snapshot.
use super::*;

fn unsupported() -> Error {
    Error::new(
        "unsupported",
        "unsupported disk MATCH, predicate or projection shape",
    )
}

/// Execute a pre-bound statement without building a resident graph. The source
/// receives a possible primary key. It must return either the matching record
/// or a scan in identity order. All predicates and pattern properties are
/// checked again here. The source accounts for decoding, this plan for output.
fn read_node_stream<I>(
    stmt: &Statement,
    catalogue: &Graph,
    params: &Params,
    budget: &Budget,
    source: impl FnOnce(Option<(&str, &Value)>) -> Result<I>,
) -> Result<Output>
where
    I: Iterator<Item = Result<Value>>,
{
    budget.check()?;
    let Statement::Query(clauses) = stmt else {
        return Err(unsupported());
    };
    let Plan {
        projection,
        scan,
        predicate,
    } = select(clauses, Source::Stream(params)).ok_or_else(unsupported)?;
    let Clause::Match {
        patterns, filter, ..
    } = &clauses[0]
    else {
        return Err(unsupported());
    };
    let pattern = &patterns[0];
    if !pattern.hops.is_empty() {
        return Err(unsupported());
    }
    if !projection.order.is_empty() && projection.limit.is_none() {
        return Err(Error::new("unsupported", "disk ORDER BY requires LIMIT"));
    }
    let start = &pattern.start;
    budget.tick(1)?;
    let empty = Row::new();
    let props = expr::props_with_budget(&start.props, &empty, params, budget)?;
    let seek = start.label.as_deref().and_then(|label| {
        let pk = catalogue.tables.get(label)?.primary_key.as_deref()?;
        let value = props.get(pk).or_else(|| {
            traversal::seek_key(
                filter.as_ref()?,
                start.var.as_deref()?,
                Some(pk),
                params,
                &empty,
            )
        })?;
        Some((label, value))
    });
    let columns: Vec<_> = projection.items.iter().map(|(_, k)| k.clone()).collect();
    let matches = |node: &Value| -> Result<bool> {
        if !compatible(node, &start.label, &props) {
            return Ok(false);
        }
        match &predicate {
            Some(p) => Ok(p.evaluate(node, budget)? == Some(true)),
            None => Ok(true),
        }
    };

    match scan {
        Scan::Edges(_) => Err(unsupported()),
        Scan::Nodes(_) | Scan::NonNull(..) => {
            let mut count = 0;
            for entry in source(seek)? {
                let node = entry?;
                if matches(&node)? && !matches!(scan, Scan::NonNull(_, key) if node[key].is_null())
                {
                    count += 1;
                }
            }
            count_output(count, columns, budget)
        }
        Scan::Project(_, keys) => {
            let (skip, take) = order::bounds(projection, params, budget)?;
            let mut rows = Vec::new();
            if take == 0 {
                return Ok(Output { columns, rows });
            }
            if keys.is_empty() {
                let mut remaining = skip;
                for entry in source(seek)? {
                    let node = entry?;
                    if !matches(&node)? {
                        continue;
                    }
                    if remaining > 0 {
                        remaining -= 1;
                        continue;
                    }
                    rows.push(project_node(projection, &node, budget)?);
                    // Do not peek at the following entry. It may be expensive
                    // or corrupt and is outside this page.
                    if rows.len() == take {
                        break;
                    }
                }
            } else {
                let mut window = order::Window::with_capacity(
                    projection,
                    &columns,
                    skip,
                    skip.saturating_add(take),
                );
                for entry in source(seek)? {
                    let node = entry?;
                    if matches(&node)? {
                        let values = project_node(projection, &node, budget)?;
                        // Column aliases already refer to projected values.
                        // The recognizer only admits direct properties for
                        // other keys, including a projected node's alias.
                        window.push_with(values, budget, |expr| {
                            let Expr::Property(_, key) = expr else {
                                return Err(unsupported());
                            };
                            Ok(node[key].clone())
                        })?;
                    }
                }
                rows = window.finish_page(skip, take, budget)?;
            }
            Ok(Output { columns, rows })
        }
    }
}

/// Execute a bound node scan or a directed one-hop scan rooted at an exact
/// primary key. Both readers must share the catalogue's snapshot. The latter
/// supplies checked (edge, neighbor) pairs in ascending edge identity order.
pub fn read_match_stream<I, J>(
    mut stmt: Statement,
    catalogue: &Graph,
    params: &Params,
    budget: &Budget,
    nodes: impl FnOnce(Option<(&str, &Value)>) -> Result<I>,
    neighbors: impl FnOnce(&str, &Value, Direction) -> Result<J>,
) -> Result<Output>
where
    I: Iterator<Item = Result<Value>>,
    J: Iterator<Item = Result<(Value, Value)>>,
{
    budget.check()?;
    let Some((root, rel)) = take_hop(&mut stmt)? else {
        return read_node_stream(&stmt, catalogue, params, budget, nodes);
    };
    let label = root.label.as_deref().ok_or_else(unsupported)?;
    let [(name, expr)] = root.props.as_slice() else {
        return Err(unsupported());
    };
    if catalogue
        .tables
        .get(label)
        .and_then(|s| s.primary_key.as_ref())
        != Some(name)
    {
        return Err(unsupported());
    }
    let key = match expr {
        Expr::Literal(v) => v,
        Expr::Param(k) => params.get(k).ok_or_else(unsupported)?,
        _ => return Err(unsupported()),
    };
    let props = expr::props_with_budget(&rel.props, &Row::new(), params, budget)?;
    // A predicate on the target must not turn into a unique seek here:
    // parallel edges to the same neighbor all contribute a result.
    read_node_stream(&stmt, catalogue, params, budget, |_| {
        Ok(
            neighbors(label, key, rel.direction)?.filter_map(|entry| match entry {
                Ok((edge, node)) => compatible(&edge, &rel.label, &props).then_some(Ok(node)),
                Err(e) => Some(Err(e)),
            }),
        )
    })
}

// Normalize only the bound plan we own. Its remaining node recognizer rejects
// predicates, sort keys and projections referring to the removed variables.
// Dynamic properties could depend on such a variable and must not be hoisted.
fn take_hop(stmt: &mut Statement) -> Result<Option<(NodePattern, RelPattern)>> {
    let Statement::Query(clauses) = stmt else {
        return Ok(None);
    };
    let [
        Clause::Match {
            patterns,
            optional: false,
            ..
        },
        Clause::Return(_),
    ] = clauses.as_mut_slice()
    else {
        return Ok(None);
    };
    let [pattern] = patterns.as_mut_slice() else {
        return Ok(None);
    };
    let Some((rel, end)) = pattern.hops.pop() else {
        return Ok(None);
    };
    if pattern.var.is_some()
        || !pattern.hops.is_empty()
        || rel.range.is_some()
        || rel.direction == Direction::Both
        || (pattern.start.var.is_some() && pattern.start.var == end.var)
        || rel
            .props
            .iter()
            .chain(&end.props)
            .any(|(_, e)| !matches!(e, Expr::Literal(_) | Expr::Param(_)))
    {
        return Err(unsupported());
    }
    Ok(Some((std::mem::replace(&mut pattern.start, end), rel)))
}
