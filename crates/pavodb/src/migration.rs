//! Copy-only schema changes. The original database never becomes a staging area.
use super::*;
use pavodb_contracts::{Records, Schema};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum ColumnSource {
    /// Name in the old table. Conversion must be lossless on each row.
    Field(String),
    /// A typed default, including an explicit NULL for a nullable column.
    Constant(Value),
}

#[derive(Debug, Clone)]
pub struct TableChange {
    pub source: String,
    /// Complete replacement CREATE TABLE. Endpoint names refer to the new catalogue.
    pub ddl: String,
    /// Target column to source. Absent keys copy the column with the same name.
    pub columns: BTreeMap<String, ColumnSource>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TableImpact {
    pub source: String,
    pub target: String,
    pub rows: usize,
    pub dropped: Vec<String>,
    pub primary_key_changed: bool,
    pub constraints_changed: bool,
    pub endpoints_changed: bool,
    pub converted: Vec<(String, String)>,
}

#[cfg(test)]
mod crash;
mod indexes;
pub use indexes::{PropertyIndexAction, PropertyIndexImpact};

/// Pins both source and validated candidate. A changed source invalidates publication.
pub struct MigrationPlan {
    source: Arc<Graph>,
    candidate: Arc<Graph>,
    impact: Vec<TableImpact>,
    invalid_queries: Vec<usize>,
    indexes: Vec<PropertyIndexImpact>,
}

fn invalid(reason: impl Into<String>) -> Error {
    Error::new("migration", reason)
}
fn io(e: std::io::Error) -> Error {
    Error::new("storage", e.to_string())
}

impl Database {
    /// Rebuild the proposed graph in memory without opening an output file.
    /// Query probes are parsed and bound only. Report indices start at zero.
    pub fn plan_migration(
        &self,
        changes: &[TableChange],
        probes: &[(&str, Params)],
        budget: &Budget,
    ) -> Result<MigrationPlan> {
        budget.check()?;
        let source = self.0.snapshot()?;
        let mut replacements = BTreeMap::new();
        for change in changes {
            budget.tick(1)?;
            budget.charge(change.ddl.len())?;
            let Statement::CreateTable {
                schema,
                if_not_exists: false,
            } = pavodb_language::parse(&change.ddl)?
            else {
                return Err(invalid("expected unconditional CREATE TABLE"));
            };
            let old = source
                .tables
                .get(&change.source)
                .ok_or_else(|| invalid("unknown source table"))?;
            if old.is_node() != schema.is_node()
                || replacements
                    .insert(change.source.as_str(), (schema, &change.columns))
                    .is_some()
            {
                return Err(invalid("duplicate source or change of entity kind"));
            }
        }
        let mut catalog = BTreeMap::new();
        let mut mapping = BTreeMap::new();
        let mut impact = BTreeMap::new();
        for old in source.tables.values() {
            budget.tick(1)?;
            let mut schema = old.clone();
            let mut fields = BTreeMap::new();
            if let Some((new, column_sources)) = replacements.get(old.name.as_str()) {
                schema = new.clone();
                fields = (*column_sources).clone();
            } else {
                // Relationships whose endpoints were renamed follow the same entities.
                for (a, b) in &mut schema.endpoints {
                    for name in [a, b] {
                        if let Some((new, _)) = replacements.get(name.as_str()) {
                            name.clone_from(&new.name);
                        }
                    }
                }
            }
            if catalog.contains_key(&schema.name) {
                return Err(invalid("destination table name collision"));
            }
            if &schema != old || !fields.is_empty() {
                let summary = describe(old, &schema, &fields)?;
                impact.insert(old.name.clone(), summary);
                mapping.insert(old.name.as_str(), (schema.name.clone(), fields));
            }
            catalog.insert(schema.name.clone(), schema);
        }
        // Check definitions even for empty input tables before transforming records.
        Graph::from_records(
            source.epoch,
            source.next_id(),
            catalog.clone(),
            Records::default(),
            Records::default(),
        )?;
        let mut transform = |records: &Records| {
            Records::try_from_ordered(records.iter().map(|(&id, row)| {
                let name = row["_label"]
                    .as_str()
                    .ok_or_else(|| invalid("missing label"))?;
                let props = row.as_object().ok_or_else(|| invalid("missing record"))?;
                budget.tick(1 + props.len())?;
                budget.charge(160 + props.len() * 96)?;
                for (key, v) in props {
                    budget.charge(key.len() + v.as_str().map_or(0, str::len))?;
                }
                let Some((target, columns)) = mapping.get(name) else {
                    return Ok((id, row.clone()));
                };
                let schema = &catalog[target];
                impact.get_mut(name).expect("changed table").rows += 1;
                let mut out = Params::new();
                for key in ["_id", "_src", "_dst"] {
                    if let Some(v) = row.get(key) {
                        out.insert(key.into(), v.clone());
                    }
                }
                budget.charge(target.len())?;
                out.insert("_label".into(), json!(target));
                for field in &schema.fields {
                    budget.tick(1)?;
                    let value = match columns.get(&field.name) {
                        None => &row[&field.name],
                        Some(ColumnSource::Field(from)) => &row[from],
                        Some(ColumnSource::Constant(value)) => value,
                    };
                    budget.charge(96 + field.name.len() + value.as_str().map_or(0, str::len))?;
                    let v = convert(value, &field.ty).ok_or_else(|| {
                        invalid(format!(
                            "lossy conversion at {name} row {id} field {}",
                            field.name
                        ))
                    })?;
                    out.insert(field.name.clone(), v);
                }
                Ok((id, Value::Object(out)))
            }))
        };
        let nodes = transform(&source.nodes)?;
        let edges = transform(&source.edges)?;
        let candidate = Arc::new(Graph::from_records(
            source.epoch,
            source.next_id(),
            catalog,
            nodes,
            edges,
        )?);
        let mut indexes = Vec::new();
        for (table, field) in self.0.active_property_indexes()? {
            budget.tick(1)?;
            let (label, columns) = match mapping.get(table.as_str()) {
                Some((name, columns)) => (name, Some(columns)),
                None => (&table, None),
            };
            let schema = candidate
                .tables
                .get(label)
                .ok_or_else(|| invalid("index has no matching source snapshot"))?;
            let action = indexes::resolve(&field, schema, columns, budget)?;
            indexes.push(PropertyIndexImpact {
                table,
                field,
                action,
            });
        }
        let mut session = self.session();
        session.txn = Some(Transaction::Read(candidate.clone()));
        let mut invalid_queries = Vec::new();
        for (i, (text, params)) in probes.iter().enumerate() {
            budget.tick(1)?;
            budget.charge(text.len())?;
            if session
                .prepare(text)
                .and_then(|p| session.explain(&p, params.clone()))
                .is_err()
            {
                invalid_queries.push(i);
            }
        }
        budget.check()?;
        Ok(MigrationPlan {
            source,
            candidate,
            impact: impact.into_values().collect(),
            invalid_queries,
            indexes,
        })
    }
}

fn describe(
    old: &Schema,
    new: &Schema,
    columns: &BTreeMap<String, ColumnSource>,
) -> Result<TableImpact> {
    let mut remaining = old
        .fields
        .iter()
        .map(|f| f.name.clone())
        .collect::<BTreeSet<_>>();
    let mut converted = Vec::new();
    if columns
        .keys()
        .any(|k| !new.fields.iter().any(|f| &f.name == k))
    {
        return Err(invalid("mapping for unknown destination field"));
    }
    for field in &new.fields {
        let from = match columns.get(&field.name) {
            None => &field.name,
            Some(ColumnSource::Field(name)) => name,
            Some(ColumnSource::Constant(value)) => {
                if convert(value, &field.ty).is_none()
                    || (value.is_null()
                        && (new.constraints.required.contains(&field.name)
                            || new.primary_key.as_ref() == Some(&field.name)))
                {
                    return Err(invalid("invalid migration constant"));
                }
                continue;
            }
        };
        let prior = old
            .fields
            .iter()
            .find(|f| &f.name == from)
            .ok_or_else(|| invalid(format!("missing source column {from}")))?;
        if prior.ty != field.ty && prior.ty != "STRING" && field.ty != "STRING" {
            return Err(invalid(format!(
                "unsupported conversion of {from} to {}",
                field.ty
            )));
        }
        remaining.remove(from);
        if prior != field {
            converted.push((from.clone(), field.name.clone()));
        }
    }
    Ok(TableImpact {
        source: old.name.clone(),
        target: new.name.clone(),
        rows: 0,
        dropped: remaining.into_iter().collect(),
        converted,
        primary_key_changed: old.primary_key != new.primary_key
            || new.primary_key.as_ref().is_some_and(|name| {
                columns.get(name).is_some_and(
                    |source| !matches!(source, ColumnSource::Field(previous) if previous == name),
                ) || old.fields.iter().find(|field| &field.name == name)
                    != new.fields.iter().find(|field| &field.name == name)
            }),
        constraints_changed: old.constraints != new.constraints,
        endpoints_changed: old.endpoints != new.endpoints,
    })
}

fn convert(value: &Value, to: &str) -> Option<Value> {
    match (value, to) {
        (Value::Null, _) | (Value::String(_), "STRING") | (Value::Bool(_), "BOOLEAN") => {
            Some(value.clone())
        }
        (Value::Number(n), "INT64") if n.is_i64() => Some(value.clone()),
        (Value::Number(n), "DOUBLE") if n.is_f64() => Some(value.clone()),
        (Value::Number(_) | Value::Bool(_), "STRING") => Some(json!(value.to_string())),
        (Value::String(s), "INT64") => s
            .parse::<i64>()
            .ok()
            .filter(|n| n.to_string() == *s)
            .map(Value::from),
        (Value::String(s), "BOOLEAN") => s.parse::<bool>().ok().map(Value::from),
        (Value::String(s), "DOUBLE") => s
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(Value::from)
            .filter(|v| format!("{v}") == *s),
        _ => None,
    }
}

impl MigrationPlan {
    pub fn impact(&self) -> &[TableImpact] {
        &self.impact
    }
    pub fn invalid_queries(&self) -> &[usize] {
        &self.invalid_queries
    }

    /// Emit graph.pavo into a fresh directory. No automatic switch, no overwrite.
    /// A failed or interrupted trial can leave a private candidate file.
    pub fn publish_copy(
        &self,
        db: &Database,
        directory: impl AsRef<Path>,
        accept_loss: bool,
        budget: &Budget,
    ) -> Result<PathBuf> {
        budget.check()?;
        if !self.invalid_queries.is_empty() {
            return Err(invalid("query probes need repair"));
        }
        if !accept_loss && self.impact.iter().any(|i| !i.dropped.is_empty()) {
            return Err(invalid("unacknowledged dropped fields"));
        }
        if !accept_loss
            && self
                .indexes
                .iter()
                .any(|i| i.action == PropertyIndexAction::Unmapped)
        {
            return Err(invalid("unacknowledged loss of an optional property index"));
        }
        if let Some(max) = db.options().max_open_records()
            && (self.candidate.nodes.len() as u64).saturating_add(self.candidate.edges.len() as u64)
                > max
        {
            return Err(Error::new("budget", "candidate exceeds max_open_records"));
        }
        let _lease = if db.is_read_only() {
            None
        } else {
            Some(db.0.begin()?)
        };
        if !Arc::ptr_eq(&db.0.snapshot()?, &self.source) {
            return Err(invalid("stale migration plan"));
        }
        let directory = directory.as_ref();
        std::fs::create_dir(directory).map_err(io)?;
        let stage = directory.join("candidate.tmp");
        let final_path = directory.join("graph.pavo");
        {
            let copy = Database::create_new_with_options(&stage, db.options())?;
            let mut writer = copy.0.begin()?;
            *writer.graph() = (*self.candidate).clone();
            budget.check()?;
            writer.commit()?;
        }
        {
            let copy = Database::open_read_only_with_options(&stage, db.options())?;
            if copy.0.snapshot()? != self.candidate {
                return Err(invalid("reopened candidate differs"));
            }
        }
        self.rebuild_indexes(&stage, db.options(), budget)?;
        budget.check()?;
        // Use no-replace semantics even if a directory entry appeared after create_dir.
        #[cfg(test)]
        crash::boundary(false);
        std::fs::hard_link(&stage, &final_path).map_err(io)?;
        #[cfg(test)]
        crash::boundary(true);
        let _ = std::fs::remove_file(&stage);
        Ok(final_path)
    }
}
