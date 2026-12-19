use std::collections::{BTreeMap, VecDeque};

use super::*;

mod fixed;

// Path segments reference the transaction snapshot. Only named bindings are
// materialized as owned JSON in a row.
#[derive(Clone)]
struct Path<'g> {
    nodes: Vec<&'g Value>,
    edges: Vec<&'g Value>,
}

impl Path<'_> {
    fn last(&self) -> &Value {
        // Paths start at one node. No operation removes nodes.
        self.nodes[self.edges.len()]
    }

    fn cost(&self) -> usize {
        size_of::<Self>() + (self.nodes.len() + self.edges.len()) * size_of::<&Value>()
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
    ) -> Result<Vec<Row>> {
        let mut output = Vec::new();
        for row in input {
            self.budget.tick(1)?;
            let before = output.len();
            let mut group = Vec::new();
            let mut remaining = patterns.iter();
            if let Some(first) = remaining.next() {
                self.matches(graph, &row, first, filter, &mut group)?;
            } else {
                group.push(row.clone());
            }
            for pattern in remaining {
                if group.is_empty() {
                    break;
                }
                let mut joined = Vec::new();
                for partial in group {
                    self.matches(graph, &partial, pattern, filter, &mut joined)?;
                }
                group = joined;
            }
            for candidate in group {
                self.budget.tick(1)?;
                if let Some(predicate) = filter {
                    match expr::eval_with_budget(predicate, &candidate, self.params, self.budget)? {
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
        output: &mut Vec<Row>,
    ) -> Result<()> {
        let start = &pattern.start;
        let props = expr::props_with_budget(&start.props, row, self.params, self.budget)?;
        self.budget.tick(1)?;
        let mut walk = fixed::walker(graph, pattern, row, self.params, self.budget)?;
        let mut visit = |node: &'g Value| -> Result<()> {
            self.budget.tick(1)?;
            if !compatible(node, &start.label, &props) {
                return Ok(());
            }
            if let Some(walk) = &mut walk {
                return walk(node, output);
            }
            let mut first = row.clone();
            if !bind(&mut first, &start.var, node) {
                return Ok(());
            }
            self.budget.charge(row_cost(&first))?;
            let mut paths = vec![(
                first,
                Path {
                    nodes: vec![node],
                    edges: Vec::new(),
                },
            )];
            for hop in &pattern.hops {
                let mut next = Vec::new();
                for (partial, path) in paths {
                    self.expand(graph, partial, path, hop, &mut next)?;
                }
                paths = next;
                if paths.is_empty() {
                    break;
                }
            }
            for (mut matched, path) in paths {
                if pattern.var.is_some() {
                    let bytes = path
                        .nodes
                        .iter()
                        .chain(&path.edges)
                        .map(|v| value_cost(v))
                        .sum();
                    self.budget.charge(bytes)?;
                    let value = json!({"_nodes":path.nodes, "_rels":path.edges});
                    if !bind(&mut matched, &pattern.var, &value) {
                        continue;
                    }
                }
                output.push(matched);
            }
            Ok(())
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
        } else {
            for node in graph.nodes.values() {
                visit(node)?;
            }
        }
        Ok(())
    }

    fn expand<'g>(
        &self,
        graph: &'g Graph,
        row: Row,
        prefix: Path<'g>,
        (rel, node): &(RelPattern, NodePattern),
        output: &mut Vec<(Row, Path<'g>)>,
    ) -> Result<()> {
        let (min, max, mode) = match &rel.range {
            None => (1, 1, Mode::Walk),
            // Only shortest-path modes allow an omitted upper bound.
            Some(range) => (
                range.min,
                range.max.unwrap_or(graph.nodes.len()),
                range.mode,
            ),
        };
        let props = expr::props_with_budget(&rel.props, &row, self.params, self.budget)?;
        let base = prefix.edges.len();
        let shortest = matches!(mode, Mode::Shortest | Mode::AllShortest);
        let mut distances = BTreeMap::new();
        if shortest {
            distances.insert(identity(prefix.last())?, 0);
        }
        let mut queue = VecDeque::from([prefix]);
        while let Some(path) = queue.pop_front() {
            self.budget.tick(1)?;
            let depth = path.edges.len() - base;
            let current = path.last();
            if depth >= min
                && let Some(matched) = self.endpoint(&row, &path, base, rel, node)?
            {
                self.budget.charge(row_cost(&matched) + path.cost())?;
                output.push((matched, path.clone()));
            }
            if depth >= max {
                continue;
            }
            for (edge, target) in graph.neighbors(identity(current)?, rel.direction) {
                self.budget.tick(1)?;
                if !compatible(edge, &rel.label, &props) {
                    continue;
                }
                match mode {
                    Mode::Trail if path.edges[base..].contains(&edge) => continue,
                    Mode::Acyclic if path.nodes[base..].contains(&target) => continue,
                    Mode::Shortest | Mode::AllShortest => {
                        // BFS first discovery fixes shortest distance. Equal-depth
                        // paths are distinct results only in ALL SHORTEST.
                        let id = identity(target)?;
                        if let Some(&distance) = distances.get(&id)
                            && (mode == Mode::Shortest || distance < depth + 1)
                        {
                            continue;
                        }
                        distances.insert(id, depth + 1);
                    }
                    _ => {}
                }
                // Storage enumerates each physical edge once. An undirected loop
                // admits both orientations in Kuzu 0.11.1 and Ladybug 0.21.2.
                let two = rel.direction == Direction::Both
                    && mode != Mode::Shortest
                    && identity(current)? == identity(target)?;
                for _ in 0..if two { 2 } else { 1 } {
                    self.budget.charge(path.cost() + 2 * size_of::<&Value>())?;
                    let mut next = path.clone();
                    next.nodes.push(target);
                    next.edges.push(edge);
                    queue.push_back(next);
                }
            }
        }
        Ok(())
    }

    fn endpoint(
        &self,
        row: &Row,
        path: &Path<'_>,
        base: usize,
        rel: &RelPattern,
        node: &NodePattern,
    ) -> Result<Option<Row>> {
        let mut matched = row.clone();
        if rel.var.is_some() {
            let bound = if rel.range.is_some() {
                let edges = &path.edges[base..];
                self.budget
                    .charge(edges.iter().map(|v| value_cost(v)).sum())?;
                Value::Array(edges.iter().copied().cloned().collect())
            } else {
                path.edges[base].clone()
            };
            if !bind(&mut matched, &rel.var, &bound) {
                return Ok(None);
            }
        }
        let props = expr::props_with_budget(&node.props, &matched, self.params, self.budget)?;
        if !compatible(path.last(), &node.label, &props)
            || !bind(&mut matched, &node.var, path.last())
        {
            return Ok(None);
        }
        Ok(Some(matched))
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
fn seek_key<'a>(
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
