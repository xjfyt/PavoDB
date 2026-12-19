use std::collections::{BTreeMap, VecDeque};

use super::*;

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
            let mut group = vec![row.clone()];
            for pattern in patterns {
                let mut joined = Vec::new();
                for partial in group {
                    self.matches(graph, &partial, pattern, filter, &mut joined)?;
                }
                group = joined;
                if group.is_empty() {
                    break;
                }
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

    pub(super) fn matches(
        &self,
        graph: &Graph,
        row: &Row,
        pattern: &Pattern,
        filter: Option<&Expr>,
        output: &mut Vec<Row>,
    ) -> Result<()> {
        let start = &pattern.start;
        let props = expr::props_with_budget(&start.props, row, self.params, self.budget)?;
        self.budget.tick(1)?;
        let mut visit = |node: &Value| -> Result<()> {
            self.budget.tick(1)?;
            if !compatible(node, &start.label, &props) {
                return Ok(());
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
            && let Some(key) = props.get(pk).or_else(|| {
                seek_key(filter?, start.var.as_deref()?, pk, self.params).filter(|v| !v.is_f64())
            })
        {
            if let Some(node) = graph.lookup(label, key) {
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

// Only seek on simple constant equality predicates. Keep the complete WHERE
// in the plan, even when a primary key is available.
fn seek_key<'a>(expr: &'a Expr, var: &str, pk: &str, params: &'a Params) -> Option<&'a Value> {
    let Expr::Binary(lhs, op, rhs) = expr else {
        return None;
    };
    match op.as_str() {
        "AND" => seek_key(lhs, var, pk, params).or_else(|| seek_key(rhs, var, pk, params)),
        "=" => {
            let property =
                |expr: &Expr| matches!(expr, Expr::Property(name, key) if name == var && key == pk);
            let constant = if property(lhs) {
                rhs
            } else if property(rhs) {
                lhs
            } else {
                return None;
            };
            match constant.as_ref() {
                Expr::Literal(value) => Some(value),
                Expr::Param(key) => params.get(key),
                _ => None,
            }
        }
        _ => None,
    }
}
