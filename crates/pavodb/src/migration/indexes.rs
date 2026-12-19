//! Carry only indexes whose target can be identified without guessing.
use super::*;

#[derive(Debug, PartialEq, Eq)]
pub struct PropertyIndexImpact {
    pub table: String,
    pub field: String,
    pub action: PropertyIndexAction,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PropertyIndexAction {
    /// Rebuild the optional equality index on this destination column.
    Rebuild { table: String, field: String },
    /// Covered by the destination primary key.
    PrimaryKey { table: String, field: String },
    /// The candidate has no unique compatible destination. Requires explicit approval.
    Unmapped,
}

pub(super) fn resolve(
    field: &str,
    schema: &Schema,
    columns: Option<&BTreeMap<String, ColumnSource>>,
    budget: &Budget,
) -> Result<PropertyIndexAction> {
    let mut target = None;
    let mut ambiguous = false;
    for f in &schema.fields {
        budget.tick(1)?;
        let source = match columns.and_then(|c| c.get(&f.name)) {
            None => &f.name,
            Some(ColumnSource::Field(old)) => old,
            Some(ColumnSource::Constant(_)) => continue,
        };
        // Apply the storage name limit before resolving aliases. The primary
        // key has its own index and is not subject to the optional slot limit.
        if source != field
            || !matches!(f.ty.as_str(), "STRING" | "INT64" | "BOOLEAN")
            || (schema.primary_key.as_ref() != Some(&f.name)
                && schema.name.len().max(f.name.len()) > 1024)
        {
            continue;
        }
        // Prefer the original spelling only when it still refers to this field.
        if f.name == field {
            target = Some(&f.name);
            ambiguous = false;
            break;
        }
        ambiguous |= target.replace(&f.name).is_some();
    }
    let Some(target) = target.filter(|_| !ambiguous) else {
        return Ok(PropertyIndexAction::Unmapped);
    };
    budget.charge(192 + schema.name.len() + target.len())?;
    let table = schema.name.clone();
    let field = target.clone();
    if schema.primary_key.as_ref() == Some(&field) {
        Ok(PropertyIndexAction::PrimaryKey { table, field })
    } else {
        Ok(PropertyIndexAction::Rebuild { table, field })
    }
}

impl MigrationPlan {
    /// One entry per active optional property index on the source. Primary
    /// keys and adjacency indexes are always rebuilt from candidate records.
    pub fn index_impact(&self) -> &[PropertyIndexImpact] {
        &self.indexes
    }

    pub(super) fn rebuild_indexes(
        &self,
        path: &Path,
        options: StoreOptions,
        budget: &Budget,
    ) -> Result<()> {
        let target: Vec<_> = self
            .indexes
            .iter()
            .filter_map(|i| match &i.action {
                PropertyIndexAction::Rebuild { table, field } => {
                    Some((table.as_str(), field.as_str()))
                }
                _ => None,
            })
            .collect();
        if !target.is_empty() {
            RecordReader::replace_property_indexes(path, options, &target, budget)?;
        }
        let reader = RecordReader::open_with_options(path, options)?;
        if !reader
            .property_indexes()
            .map(|(a, b, _, _)| (a, b))
            .eq(target)
        {
            return Err(invalid("migrated property index definitions differ"));
        }
        reader.verify_indexes(budget)
    }
}
