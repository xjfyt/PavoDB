//! Variable-length and named paths, breadth first within each pattern segment.
//! Each extension stores one predecessor index. Avoid cloning the entire chain
//! on every hop and avoid recursively dropping a linked list of path objects.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
struct Step<'g> {
    parent: usize,
    node: &'g Value,
    edge: Option<&'g Value>,
    depth: usize,
}

struct Paths<'g> {
    steps: Vec<Step<'g>>,
}

impl<'g> Paths<'g> {
    fn append(&mut self, step: Step<'g>, budget: &Budget) -> Result<()> {
        if self.steps.len() == self.steps.capacity() {
            // Grow geometrically, but never size the allocation from a query bound.
            let added = self.steps.capacity().max(4);
            budget.charge(added.saturating_mul(size_of::<Step>()))?;
            self.steps
                .try_reserve_exact(added)
                .map_err(|_| Error::new("budget", "path storage exhausted"))?;
        }
        self.steps.push(step);
        Ok(())
    }

    fn chain(&self, tail: usize, base: usize) -> impl Iterator<Item = Step<'g>> + '_ {
        let mut at = tail;
        std::iter::from_fn(move || {
            if at == base {
                return None;
            }
            let step = self.steps[at];
            at = step.parent;
            Some(step)
        })
    }

    // Include the segment's first node in ACYCLIC checks, but no preceding
    // edge or node. Traversal cost also bounds unsuccessful reuse checks.
    fn reused(
        &self,
        tail: usize,
        base: usize,
        mode: Mode,
        edge: &Value,
        target: &Value,
        budget: &Budget,
    ) -> Result<bool> {
        if mode == Mode::Acyclic && std::ptr::eq(self.steps[base].node, target) {
            return Ok(true);
        }
        for step in self.chain(tail, base) {
            budget.tick(1)?;
            if match mode {
                Mode::Acyclic => std::ptr::eq(step.node, target),
                Mode::Trail => step.edge.is_some_and(|e| std::ptr::eq(e, edge)),
                _ => false,
            } {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn values(&self, tail: usize, base: usize, nodes: bool, budget: &Budget) -> Result<Value> {
        let mut values = Vec::new();
        for step in self.chain(tail, base) {
            budget.tick(1)?;
            let value = if nodes {
                step.node
            } else {
                // Only the root lacks an incoming edge, excluded by chain().
                step.edge.expect("non-root path step")
            };
            budget.charge(value_cost(value))?;
            values.push(value.clone());
        }
        if nodes {
            let root = self.steps[base].node;
            budget.charge(value_cost(root))?;
            values.push(root.clone());
        }
        values.reverse();
        Ok(Value::Array(values))
    }
}

impl Context<'_> {
    pub(super) fn walk<'g>(
        &self,
        graph: &'g Graph,
        row: &Row,
        root: &'g Value,
        pattern: &Pattern,
        output: &mut Vec<Row>,
    ) -> Result<()> {
        let mut first = row.clone();
        if !bind(&mut first, &pattern.start.var, root) {
            return Ok(());
        }
        self.budget.charge(row_cost(&first))?;
        let mut paths = Paths { steps: Vec::new() };
        paths.append(
            Step {
                parent: 0,
                node: root,
                edge: None,
                depth: 0,
            },
            self.budget,
        )?;
        let mut states = vec![(first, 0)];
        for hop in &pattern.hops {
            let mut next = Vec::new();
            for state in states {
                self.expand(graph, &mut paths, state, hop, &mut next)?;
            }
            states = next;
            if states.is_empty() {
                return Ok(());
            }
        }
        for (mut matched, tail) in states {
            if let Some(name) = &pattern.var {
                let value = Value::Object(Props::from_iter([
                    ("_nodes".into(), paths.values(tail, 0, true, self.budget)?),
                    ("_rels".into(), paths.values(tail, 0, false, self.budget)?),
                ]));
                if !put(&mut matched, name, value) {
                    continue;
                }
            }
            output.push(matched);
        }
        Ok(())
    }

    fn expand<'g>(
        &self,
        graph: &'g Graph,
        paths: &mut Paths<'g>,
        (row, base): (Row, usize),
        hop: &(RelPattern, NodePattern),
        output: &mut Vec<(Row, usize)>,
    ) -> Result<()> {
        let rel = &hop.0;
        let (min, max, mode) = match &rel.range {
            None => (1, 1, Mode::Walk),
            Some(r) => (r.min, r.max.unwrap_or(graph.nodes.len()), r.mode),
        };
        let props = expr::props_with_budget(&rel.props, &row, self.params, self.budget)?;
        let shortest = matches!(mode, Mode::Shortest | Mode::AllShortest);
        let mut distances = BTreeMap::new();
        if shortest {
            self.budget.charge(64)?;
            distances.insert(identity(paths.steps[base].node)?, 0);
        }
        // The base may be followed by siblings from the previous segment.
        // Only the base and steps appended by this search belong to its queue.
        let mut next = paths.steps.len();
        let mut current = base;
        loop {
            self.budget.tick(1)?;
            let step = paths.steps[current];
            let depth = step.depth - paths.steps[base].depth;
            if depth >= min
                && let Some(matched) = self.endpoint(&row, paths, base, current, hop)?
            {
                self.budget
                    .charge(row_cost(&matched) + size_of::<usize>())?;
                output.push((matched, current));
            }
            if depth < max {
                for (edge, target) in graph.neighbors(identity(step.node)?, rel.direction) {
                    self.budget.tick(1)?;
                    if !compatible(edge, &rel.label, &props) {
                        continue;
                    }
                    if matches!(mode, Mode::Trail | Mode::Acyclic)
                        && paths.reused(current, base, mode, edge, target, self.budget)?
                    {
                        continue;
                    }
                    if shortest {
                        let id = identity(target)?;
                        if let Some(&distance) = distances.get(&id) {
                            if mode == Mode::Shortest || distance < depth + 1 {
                                continue;
                            }
                        } else {
                            self.budget.charge(64)?;
                            distances.insert(id, depth + 1);
                        }
                    }
                    // Both orientations of an undirected loop are matches.
                    let double =
                        rel.direction == Direction::Both && std::ptr::eq(step.node, target);
                    for _ in 0..if double { 2 } else { 1 } {
                        paths.append(
                            Step {
                                parent: current,
                                node: target,
                                edge: Some(edge),
                                depth: step.depth + 1,
                            },
                            self.budget,
                        )?;
                    }
                }
            }
            if next == paths.steps.len() {
                break;
            }
            current = next;
            next += 1;
        }
        Ok(())
    }

    fn endpoint(
        &self,
        row: &Row,
        paths: &Paths<'_>,
        base: usize,
        tail: usize,
        (rel, node): &(RelPattern, NodePattern),
    ) -> Result<Option<Row>> {
        // Static endpoint checks can reject a candidate before reconstructing a
        // long relationship array or copying wide bindings. Dynamic properties
        // may refer to the segment's relationship variable or raise an error.
        let target = paths.steps[tail].node;
        let static_props = node
            .props
            .iter()
            .all(|(_, e)| fixed::static_value(e, self.params).is_some());
        if static_props
            && (!fixed::accepts(target, &node.label, &node.props, self.params)
                || node
                    .var
                    .as_ref()
                    .and_then(|name| row.get(name))
                    .is_some_and(|v| v != target))
        {
            return Ok(None);
        }
        let mut matched = row.clone();
        if let Some(name) = &rel.var {
            let value = if rel.range.is_some() {
                paths.values(tail, base, false, self.budget)?
            } else {
                paths.steps[tail].edge.expect("single hop").clone()
            };
            if !put(&mut matched, name, value) {
                return Ok(None);
            }
        }
        if !static_props {
            let props = expr::props_with_budget(&node.props, &matched, self.params, self.budget)?;
            if !compatible(target, &node.label, &props) {
                return Ok(None);
            }
        }
        if !bind(&mut matched, &node.var, target) {
            return Ok(None);
        }
        Ok(Some(matched))
    }
}

fn put(row: &mut Row, name: &str, value: Value) -> bool {
    if let Some(old) = row.get(name) {
        return old == &value;
    }
    row.insert(name.to_owned(), value);
    true
}
