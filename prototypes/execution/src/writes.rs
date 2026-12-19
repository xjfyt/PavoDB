use std::collections::BTreeSet;

use super::*;

impl Context<'_> {
    pub(super) fn merge(
        &self,
        graph: &mut Graph,
        rows: Vec<Row>,
        merge: &Merge,
    ) -> Result<Vec<Row>> {
        let pattern = &merge.pattern;
        let mut output = Vec::new();
        for mut row in rows {
            self.refresh(graph, &mut row, &merge.references)?;
            let before = output.len();
            // Match the complete pattern in this write transaction. A partial
            // match does not authorize reusing previously unbound nodes.
            self.matches(graph, &row, pattern, None, &mut output)?;
            let actions = if before == output.len() {
                self.create(graph, &mut row, pattern)?;
                output.push(row);
                &merge.on_create
            } else {
                &merge.on_match
            };
            if !actions.is_empty() {
                self.assign(graph, &mut output[before..], actions, &merge.references)?;
            }
        }
        self.refresh_all(graph, &mut output, &merge.references)?;
        Ok(output)
    }

    pub(super) fn create(&self, graph: &mut Graph, row: &mut Row, pattern: &Pattern) -> Result<()> {
        let mut current = self.create_node(graph, row, &pattern.start)?;
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        if pattern.var.is_some() {
            let root = &graph.nodes[&current];
            self.budget.charge(value_cost(root))?;
            nodes.push(root.clone());
        }
        for (rel, node) in &pattern.hops {
            self.budget.tick(1)?;
            if rel.var.as_ref().is_some_and(|name| row.contains_key(name)) {
                return Err(Error::new("bind", "edge is already bound"));
            }
            let target = self.create_node(graph, row, node)?;
            let (from, to) = match rel.direction {
                Direction::In => (target, current),
                _ => (current, target),
            };
            let label = rel
                .label
                .as_deref()
                .ok_or_else(|| Error::new("bind", "missing edge type"))?;
            let props = expr::props_with_budget(&rel.props, row, self.params, self.budget)?;
            let id = graph.insert_edge_id(label, from, to, props)?;
            let edge = &graph.edges[&id];
            self.budget.charge(value_cost(edge))?;
            if let Some(name) = &rel.var {
                row.insert(name.clone(), edge.clone());
            }
            if pattern.var.is_some() {
                let dest = &graph.nodes[&target];
                self.budget.charge(value_cost(dest))?;
                nodes.push(dest.clone());
                edges.push(edge.clone());
            }
            current = target;
        }
        if let Some(name) = &pattern.var {
            let path = json!({"_nodes":nodes, "_rels":edges});
            self.budget.charge(value_cost(&path))?;
            row.insert(name.clone(), path);
        }
        Ok(())
    }

    fn create_node(&self, graph: &mut Graph, row: &mut Row, node: &NodePattern) -> Result<u64> {
        self.budget.tick(1)?;
        let props = expr::props_with_budget(&node.props, row, self.params, self.budget)?;
        if let Some(value) = node.var.as_ref().and_then(|name| row.get(name)) {
            let id = identity(value)?;
            if graph.nodes.get(&id) != Some(value) || !compatible(value, &node.label, &props) {
                return Err(Error::new(
                    "constraint",
                    "bound node does not satisfy write pattern",
                ));
            }
            return Ok(id);
        }
        let label = node
            .label
            .as_deref()
            .ok_or_else(|| Error::new("bind", "missing node label"))?;
        let id = graph.insert_node_id(label, props)?;
        let value = &graph.nodes[&id];
        self.budget.charge(value_cost(value))?;
        if let Some(name) = &node.var {
            row.insert(name.clone(), value.clone());
        }
        Ok(id)
    }

    pub(super) fn delete(
        &self,
        graph: &mut Graph,
        rows: &[Row],
        detach: bool,
        vars: &[String],
    ) -> Result<()> {
        let mut nodes = BTreeSet::new();
        let mut edges = BTreeSet::new();
        for row in rows {
            for name in vars {
                self.budget.tick(1)?;
                let value = row
                    .get(name)
                    .ok_or_else(|| Error::new("bind", "unknown DELETE variable"))?;
                if value.is_null() {
                    continue;
                }
                let id = identity(value)?;
                if graph.edges.get(&id) == Some(value) {
                    edges.insert(id);
                } else if graph.nodes.get(&id) == Some(value) {
                    nodes.insert(id);
                } else {
                    return Err(Error::new("execute", "entity no longer exists"));
                }
            }
        }
        // Delete every requested edge first, even if it appears after its node.
        for id in edges {
            self.budget.tick(1)?;
            graph.delete(id, false)?;
        }
        for id in nodes {
            self.budget.tick(1)?;
            if detach {
                for _ in graph.neighbors(id, Direction::Both) {
                    self.budget.tick(1)?;
                }
            }
            graph.delete(id, detach)?;
        }
        Ok(())
    }
}
