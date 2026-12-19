//! Assignment order is input row order, then textual assignment order.
//! Scope metadata keeps user-supplied JSON maps out of identity refreshes.
use super::*;

impl Context<'_> {
    pub(super) fn assign(
        &self,
        graph: &mut Graph,
        rows: &mut [Row],
        assignments: &[Assignment],
        references: &[String],
    ) -> Result<()> {
        for row in rows {
            for Assignment { var, change } in assignments {
                self.budget.tick(1)?;
                // A previous assignment or input row may have changed an alias.
                self.refresh(graph, row, references)?;
                let target = row
                    .get(var)
                    .ok_or_else(|| Error::new("bind", "missing assignment variable"))?;
                if target.is_null() {
                    continue; // OPTIONAL MATCH with no result
                }
                let id = identity(target)?;
                let mut write = |key: &str, value: &Value| -> Result<()> {
                    self.budget.tick(1)?;
                    self.budget.charge(value_cost(value))?;
                    graph.update(id, key, value.clone())
                };
                match change {
                    PropertyChange::Field(key, value) => {
                        let v = expr::operand(value, row, self.params, self.budget)?;
                        write(key, &v)?;
                    }
                    PropertyChange::Fields(items) => {
                        // No row refresh inside a patch. All fields see the same
                        // input values, including fields exchanged via an alias.
                        for (key, value) in items {
                            let v = expr::operand(value, row, self.params, self.budget)?;
                            write(key, &v)?;
                        }
                    }
                    PropertyChange::Patch(expr) => {
                        let value = expr::operand(expr, row, self.params, self.budget)?;
                        let fields = value
                            .as_object()
                            .ok_or_else(|| Error::new("execute", "SET += expects an object"))?;
                        for (key, value) in fields {
                            write(key, value)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn refresh_all(
        &self,
        graph: &Graph,
        rows: &mut [Row],
        references: &[String],
    ) -> Result<()> {
        if references.is_empty() {
            return Ok(());
        }
        for row in rows {
            self.refresh(graph, row, references)?;
        }
        Ok(())
    }

    pub(super) fn refresh(
        &self,
        graph: &Graph,
        row: &mut Row,
        references: &[String],
    ) -> Result<()> {
        for name in references {
            self.budget.tick(1)?;
            let Some(value) = row.get_mut(name) else {
                // A MERGE branch can introduce new bindings after matching.
                continue;
            };
            // Only the binder can annotate a list of graph references.
            // Never walk arbitrary arrays supplied through parameters.
            let values = match value {
                Value::Array(items) => {
                    self.budget.tick(items.len())?;
                    items.as_mut_slice()
                }
                v => std::slice::from_mut(v),
            };
            for item in values {
                if item.is_null() {
                    continue;
                }
                if item.get("_nodes").is_some() {
                    for key in ["_nodes", "_rels"] {
                        let entities = item[key]
                            .as_array_mut()
                            .ok_or_else(|| Error::new("execute", "invalid path"))?;
                        for entity in entities {
                            self.budget.tick(1)?;
                            self.refresh_entity(graph, entity)?;
                        }
                    }
                } else {
                    self.refresh_entity(graph, item)?;
                }
            }
        }
        Ok(())
    }

    fn refresh_entity(&self, graph: &Graph, value: &mut Value) -> Result<()> {
        let id = identity(value)?;
        if let Some(current) = graph.nodes.get(&id).or_else(|| graph.edges.get(&id))
            && !Graph::same_entity(current, value)
        {
            self.budget.charge(value_cost(current))?;
            value.clone_from(current);
        }
        Ok(())
    }
}
