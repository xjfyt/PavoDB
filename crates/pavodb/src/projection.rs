//! Build a closed, read-only view before binding or evaluating any client query.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// A positive projection for one table. `equals` is a conjunction of typed,
/// non-null scalar comparisons on the source row, evaluated before redaction.
/// List the primary key explicitly for each node table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectedTable {
    pub fields: BTreeSet<String>,
    pub equals: Params,
}

impl Prepared {
    /// Procedure names as parsed, including metadata calls and all UNION branches.
    pub fn procedures(&self) -> impl Iterator<Item = &str> {
        let statements = match &self.parsed {
            Parsed::Single(s) => std::slice::from_ref(s),
            Parsed::Union { branches, .. } => branches.as_slice(),
        };
        statements.iter().filter_map(|s| match s {
            Statement::Call { name, .. } => Some(name.as_str()),
            _ => None,
        })
    }
}

impl Session {
    /// Begin a read transaction on a new projection of one committed snapshot.
    /// Only listed tables, selected records and fields, and edges with both
    /// endpoints visible are copied. Internal IDs are local to this projection.
    /// The host must check the result before dispatch and discard the session
    /// on error, revocation or transaction end. This is not a permanent ACL.
    pub fn begin_projected(
        &mut self,
        tables: &BTreeMap<String, ProjectedTable>,
        budget: &Budget,
    ) -> Result<()> {
        if self.in_transaction() {
            return Err(transaction("transaction already active"));
        }
        budget.check()?;
        let source = self.store.snapshot()?;
        let mut view = Graph::default();
        // Relationship endpoint validation needs all node schemas first.
        for node in [true, false] {
            for (label, table) in tables {
                budget.tick(1)?;
                let original = source.tables.get(label).ok_or_else(invalid)?;
                if original.is_node() != node {
                    continue;
                }
                if original
                    .primary_key
                    .as_ref()
                    .is_some_and(|k| !table.fields.contains(k))
                {
                    return Err(invalid());
                }
                budget.charge(192 + label.len())?;
                let mut schema = pavodb_contracts::Schema {
                    // Projected snapshots are read-only. Constraints may name hidden fields.
                    constraints: Default::default(),
                    name: label.clone(),
                    primary_key: original.primary_key.clone(),
                    fields: Vec::new(),
                    endpoints: Vec::new(),
                };
                let mut checked = 0;
                for field in &original.fields {
                    budget.tick(1)?;
                    if let Some(value) = table.equals.get(&field.name) {
                        let valid = match field.ty.as_str() {
                            "INT64" => value.is_i64(),
                            "DOUBLE" => value.is_f64(),
                            "STRING" => value.is_string(),
                            "BOOLEAN" => value.is_boolean(),
                            _ => false,
                        };
                        if !valid {
                            return Err(invalid());
                        }
                        checked += 1;
                    }
                    if table.fields.contains(&field.name) {
                        budget.charge(128 + field.name.len())?;
                        schema.fields.push(field.clone());
                    }
                }
                if checked != table.equals.len() || schema.fields.len() != table.fields.len() {
                    return Err(invalid());
                }
                for (a, b) in &original.endpoints {
                    budget.tick(1)?;
                    if tables.contains_key(a) && tables.contains_key(b) {
                        budget.charge(96 + a.len() + b.len())?;
                        schema.endpoints.push((a.clone(), b.clone()));
                    }
                }
                if !node && schema.endpoints.is_empty() {
                    return Err(invalid());
                }
                view.create_table(schema, false)?;
            }
        }
        let mut ids = BTreeMap::new();
        for (&id, record) in source.nodes.iter() {
            if let Some((label, props)) = visible(record, tables, budget)? {
                ids.insert(id, view.insert_node_id(label, props)?);
            }
        }
        for edge in source.edges.values() {
            budget.tick(1)?;
            let (Some(src), Some(dst)) = (edge["_src"].as_u64(), edge["_dst"].as_u64()) else {
                return Err(invalid());
            };
            if let (Some(&src), Some(&dst)) = (ids.get(&src), ids.get(&dst))
                && let Some((label, props)) = visible(edge, tables, budget)?
            {
                view.insert_edge_id(label, src, dst, props)?;
            }
        }
        budget.check()?;
        self.txn = Some(Transaction::Read(Arc::new(view)));
        Ok(())
    }
}

fn invalid() -> Error {
    Error::new("forbidden", "projection does not match the current schema")
}

fn visible<'a>(
    record: &'a Value,
    tables: &BTreeMap<String, ProjectedTable>,
    budget: &Budget,
) -> Result<Option<(&'a str, Params)>> {
    budget.tick(1)?;
    let label = record["_label"].as_str().ok_or_else(invalid)?;
    let Some(table) = tables.get(label) else {
        return Ok(None);
    };
    for (key, value) in &table.equals {
        budget.tick(1)?;
        if record.get(key) != Some(value) {
            return Ok(None);
        }
    }
    budget.charge(640 + label.len())?;
    let mut props = Params::new();
    for key in &table.fields {
        budget.tick(1)?;
        let v = record.get(key).ok_or_else(invalid)?;
        budget.charge(128 + key.len() + v.as_str().map_or(0, str::len).saturating_mul(2))?;
        props.insert(key.clone(), v.clone());
    }
    Ok(Some((label, props)))
}
