use super::*;

mod endpoint;
mod fixed;
mod paths;

// One indexed root, a single fixed-width chain and a direct read from its
// bound endpoint. No later match can change a returned row or raise a
// projection error. The walker still checks the step count and hop predicates
// before using this hint. The ordinary projection applies SKIP and LIMIT.
pub(super) fn match_prefix(clauses: &[Clause], graph: &Graph, params: &Params) -> Option<usize> {
    let [
        Clause::Match {
            patterns,
            optional: false,
            filter: None,
        },
        Clause::Return(proj),
    ] = clauses
    else {
        return None;
    };
    let (skip, take) = expr::order::unordered_page(proj, params)?;
    let [pattern] = patterns.as_slice() else {
        return None;
    };
    let start = &pattern.start;
    let pk = graph
        .tables
        .get(start.label.as_ref()?)?
        .primary_key
        .as_ref()?;
    let end = pattern.hops.last()?.1.var.as_ref()?;
    if pattern.var.is_some()
        || pattern.hops.iter().any(|(rel, _)| rel.range.is_some())
        || !start.props.iter().any(|(key, _)| key == pk)
        || start
            .props
            .iter()
            .any(|(_, expr)| fixed::static_value(expr, params).is_none())
        || !proj
            .items
            .iter()
            .all(|(e, _)| matches!(e, Expr::Property(v, _) if v == end))
    {
        return None;
    }
    if take == 0 {
        Some(0)
    } else {
        skip.checked_add(take)
    }
}

impl Context<'_> {
    pub(super) fn select(
        &self,
        graph: &Graph,
        input: Vec<Row>,
        optional: bool,
        patterns: &[Pattern],
        filter: Option<&Expr>,
        prefix: Option<usize>,
    ) -> Result<Vec<Row>> {
        let first_seek = pushdown_from(patterns, filter, self.params);
        let mut output = Vec::new();
        for row in input {
            self.budget.tick(1)?;
            let before = output.len();
            let mut group = Vec::new();
            let mut remaining = patterns.iter().enumerate();
            if let Some((_, pattern)) = remaining.next() {
                self.matches(
                    graph,
                    &row,
                    pattern,
                    filter.filter(|_| first_seek == 0),
                    prefix,
                    &mut group,
                )?;
            } else {
                group.push(row.clone());
            }
            for (offset, pattern) in remaining {
                if group.is_empty() {
                    break;
                }
                let mut joined = Vec::new();
                for partial in group {
                    self.matches(
                        graph,
                        &partial,
                        pattern,
                        filter.filter(|_| offset >= first_seek),
                        None,
                        &mut joined,
                    )?;
                }
                group = joined;
            }
            for candidate in group {
                self.budget.tick(1)?;
                if let Some(predicate) = filter {
                    match expr::evaluate(
                        predicate,
                        &candidate,
                        self.params,
                        self.budget,
                        Some(graph),
                    )? {
                        Value::Bool(true) => {}
                        Value::Bool(false) | Value::Null => continue,
                        _ => return Err(Error::new("execute", "WHERE expects a boolean")),
                    }
                }
                output.push(candidate);
            }
            // OPTIONAL is a left join on the whole clause, including its WHERE.
            if optional && before == output.len() {
                let mut missing = row;
                for pattern in patterns {
                    let names = [&pattern.var, &pattern.start.var]
                        .into_iter()
                        .chain(pattern.hops.iter().flat_map(|(r, n)| [&r.var, &n.var]));
                    for name in names.flatten() {
                        missing.entry(name.clone()).or_insert(Value::Null);
                    }
                }
                self.budget.charge(row_cost(&missing))?;
                output.push(missing);
            }
        }
        Ok(output)
    }

    pub(super) fn matches<'g>(
        &self,
        graph: &'g Graph,
        row: &Row,
        pattern: &Pattern,
        filter: Option<&Expr>,
        prefix: Option<usize>,
        output: &mut Vec<Row>,
    ) -> Result<()> {
        let start = &pattern.start;
        let props = expr::props_with_budget(&start.props, row, self.params, self.budget)?;
        self.budget.tick(1)?;
        let mut walk = fixed::walker(graph, pattern, row, self.params, self.budget, prefix)?;
        let mut visit = |node: &'g Value| -> Result<()> {
            self.budget.tick(1)?;
            if !compatible(node, &start.label, &props) {
                return Ok(());
            }
            if let Some(walk) = &mut walk {
                return walk(node, output);
            }
            self.walk(graph, row, node, pattern, output)
        };
        if let Some(bound) = start.var.as_ref().and_then(|v| row.get(v)) {
            if !bound.is_null()
                && let Some(node) = graph.nodes.get(&identity(bound)?)
            {
                visit(node)?;
            }
        } else if let Some(label) = &start.label
            && let Some(pk) = graph
                .tables
                .get(label)
                .and_then(|schema| schema.primary_key.as_ref())
            && let Some(key) = props
                .get(pk)
                .or_else(|| seek_key(filter?, start.var.as_deref()?, Some(pk), self.params, row))
        {
            if let Some(node) = graph.lookup(label, key) {
                visit(node)?;
            }
        } else if let Some(var) = &start.var
            && let Some(key) = filter.and_then(|expr| seek_key(expr, var, None, self.params, row))
            && let Some(id) = key.as_u64()
        {
            if let Some(node) = graph.nodes.get(&id) {
                visit(node)?;
            }
        } else if let Some(roots) = seek_list(graph, start, filter, self.params, self.budget)? {
            for (_, node) in roots {
                visit(node)?;
            }
        } else if let Some(plan) = endpoint::plan(graph, pattern, filter, self.params, row) {
            plan.expand(self, graph, row, &props, output)?;
        } else {
            for node in graph.nodes.values() {
                visit(node)?;
            }
        }
        Ok(())
    }
}

fn bind(row: &mut Row, name: &Option<String>, value: &Value) -> bool {
    if let Some(name) = name {
        if let Some(existing) = row.get(name) {
            return existing == value;
        }
        row.insert(name.clone(), value.clone());
    }
    true
}

// Resolve equality against a constant or an already-bound value. None for
// the primary key means id(variable), the internal snapshot identity. Always
// evaluate the complete WHERE on joined rows after visiting candidates.
pub(super) fn seek_key<'a>(
    expr: &'a Expr,
    var: &str,
    pk: Option<&str>,
    params: &'a Params,
    row: &'a Row,
) -> Option<&'a Value> {
    let Expr::Binary(lhs, op, rhs) = expr else {
        return None;
    };
    match op.as_str() {
        "AND" => {
            // The right operand has not run yet. Seeking on it could suppress
            // an error on the left. A NULL equality must still evaluate the
            // right side, so it cannot exclude any rows at this point.
            seek_key(lhs, var, pk, params, row).filter(|v| !v.is_null())
        }
        "=" => {
            let property = |expr: &Expr| match (pk, expr) {
                (Some(pk), Expr::Property(name, key)) => name == var && key == pk,
                (None, Expr::Call(name, args)) => {
                    name.eq_ignore_ascii_case("id")
                        && matches!(args.as_slice(), [Expr::Var(v)] if v == var)
                }
                _ => false,
            };
            let other = if property(lhs) {
                rhs
            } else if property(rhs) {
                lhs
            } else {
                return None;
            };
            let value = match other.as_ref() {
                Expr::Literal(value) => value,
                Expr::Param(key) => params.get(key)?,
                Expr::Var(key) => row.get(key)?,
                Expr::Property(name, key) => row.get(name)?.get(key)?,
                _ => return None,
            };
            // WHERE compares integral and floating point numbers by value,
            // but the primary-key and identity indexes take exact keys.
            (!value.is_f64()).then_some(value)
        }
        _ => None,
    }
}

// Only a standalone membership predicate is eligible. The residual WHERE is
// responsible for nulls and mixed-type equality, just as for scalar seeks.
fn seek_list<'g>(
    graph: &'g Graph,
    start: &NodePattern,
    filter: Option<&Expr>,
    params: &Params,
    budget: &Budget,
) -> Result<Option<Vec<(u64, &'g Value)>>> {
    let (Some(label), Some(Expr::Binary(lhs, op, rhs))) = (&start.label, filter) else {
        return Ok(None);
    };
    let Expr::Property(var, key) = lhs.as_ref() else {
        return Ok(None);
    };
    if op != "IN"
        || start.var.as_ref() != Some(var)
        || graph.tables.get(label).and_then(|s| s.primary_key.as_ref()) != Some(key)
    {
        return Ok(None);
    }
    match rhs.as_ref() {
        Expr::List(values) => lookup_keys(
            graph,
            label,
            budget,
            values.iter().map(|e| match e {
                Expr::Literal(v) => Some(v),
                Expr::Param(k) => params.get(k),
                _ => None,
            }),
        ),
        Expr::Param(k) => match params.get(k) {
            Some(Value::Array(values)) => {
                lookup_keys(graph, label, budget, values.iter().map(Some))
            }
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

fn lookup_keys<'g, 'k>(
    graph: &'g Graph,
    label: &str,
    budget: &Budget,
    keys: impl ExactSizeIterator<Item = Option<&'k Value>> + Clone,
) -> Result<Option<Vec<(u64, &'g Value)>>> {
    // Keep sorting bounded even when a caller supplies a large parameter.
    if keys.len() > graph.nodes.len().min(256) || keys.clone().any(|v| v.is_none_or(Value::is_f64))
    {
        return Ok(None);
    }
    budget.charge(keys.len() * size_of::<(u64, &Value)>())?;
    let mut roots = Vec::with_capacity(keys.len());
    for key in keys.flatten() {
        budget.tick(1)?;
        if let Some(node) = graph.lookup(label, key) {
            roots.push((identity(node)?, node));
        }
    }
    // Reproduce scan order. A duplicate key must not multiply graph matches.
    roots.sort_unstable_by_key(|(id, _)| *id);
    roots.dedup_by_key(|(id, _)| *id);
    Ok(Some(roots))
}

/// Static access path for the first pattern, before any row bindings.
pub fn start_operator(
    g: &Graph,
    start: &NodePattern,
    filter: Option<&Expr>,
    params: &Params,
) -> &'static str {
    let row = Row::new();
    if let Some(pk) = start
        .label
        .as_ref()
        .and_then(|l| g.tables.get(l))
        .and_then(|s| s.primary_key.as_ref())
        && (start.props.iter().any(|(key, _)| key == pk)
            || filter
                .and_then(|e| seek_key(e, start.var.as_deref()?, Some(pk), params, &row))
                .is_some())
    {
        return "PrimaryKeySeek";
    }
    if filter
        .and_then(|e| seek_key(e, start.var.as_deref()?, None, params, &row))
        .and_then(Value::as_u64)
        .is_some()
    {
        return "IdentitySeek";
    }
    "Match"
}

// The WHERE predicate runs after the complete join. A failed seek must not
// hide errors evaluating later pattern properties, or an expression on the
// current edge/target. Start properties are evaluated before choosing roots.
fn pushdown_from(patterns: &[Pattern], filter: Option<&Expr>, params: &Params) -> usize {
    if filter.is_some() {
        let dynamic = |(_, expr): &(String, Expr)| fixed::static_value(expr, params).is_none();
        for (i, pattern) in patterns.iter().enumerate().rev() {
            if pattern
                .hops
                .iter()
                .any(|(r, n)| r.props.iter().chain(&n.props).any(dynamic))
            {
                return i + 1;
            }
            if i > 0 && pattern.start.props.iter().any(dynamic) {
                return i;
            }
        }
    }
    0
}

/// Access path for the first pattern in a clause with no outer bindings.
/// Bound endpoints of subsequent patterns are resolved at execution time.
pub fn pattern_operator(
    g: &Graph,
    patterns: &[Pattern],
    filter: Option<&Expr>,
    params: &Params,
) -> &'static str {
    let Some(pattern) = patterns.first() else {
        return "Match";
    };
    let filter = filter.filter(|_| pushdown_from(patterns, filter, params) == 0);
    let left = start_operator(g, &pattern.start, filter, params);
    if left != "Match" {
        return left;
    }
    // A small IN list may instead use the existing start-side list seek.
    if let Some(Expr::Binary(lhs, op, _)) = filter
        && op == "IN"
        && let Expr::Property(var, key) = lhs.as_ref()
        && pattern.start.var.as_ref() == Some(var)
        && pattern
            .start
            .label
            .as_ref()
            .and_then(|l| g.tables.get(l))
            .and_then(|s| s.primary_key.as_ref())
            == Some(key)
    {
        return left;
    }
    endpoint::plan(g, pattern, filter, params, &Row::new()).map_or(left, |plan| plan.operator())
}
