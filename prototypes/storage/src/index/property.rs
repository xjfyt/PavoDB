//! Opt-in equality indexes over non-null scalar node properties. Slot numbers
//! are internal to a single committed index definition, never stable IDs.
use super::*;
use redb::TableHandle;
use std::borrow::Cow;

const MAX_FIELDS: usize = 16;
const MAX_NAME_BYTES: usize = 1024;
type Key = (u8, &'static [u8], u64);
const ROWS: TableDefinition<Key, ()> = TableDefinition::new("ixp1_rows");
// Key zero in ix1_stamp holds the canonical snapshot fingerprint.
const CONFIG: u8 = 1;

#[derive(Default, PartialEq)]
pub(crate) struct Counts {
    non_null: u64,
    distinct: u64,
}

struct Column {
    label: String,
    field: String,
    ty: String,
    counts: Counts,
}

impl Column {
    fn key<'a>(&self, value: &'a Value) -> Result<Cow<'a, [u8]>> {
        Ok(match (self.ty.as_str(), value) {
            ("STRING", Value::String(v)) => Cow::Borrowed(v.as_bytes()),
            ("INT64", _) if value.is_i64() => {
                Cow::Owned(value.as_i64().unwrap().to_be_bytes().to_vec())
            }
            ("BOOLEAN", Value::Bool(v)) => Cow::Owned(vec![u8::from(*v)]),
            _ => {
                return Err(pavodb_contracts::Error::new(
                    "bind",
                    "expected a non-null property index key of the configured type",
                ));
            }
        })
    }
}

type Definition = (String, String, u64, u64);

fn columns(graph: &Graph, defs: Vec<Definition>) -> Result<Vec<Column>> {
    if defs.len() > MAX_FIELDS {
        return Err(storage("at most 16 node property indexes"));
    }
    let mut out = Vec::new();
    for (label, field, non_null, distinct) in defs {
        if label.len().max(field.len()) > MAX_NAME_BYTES
            || out
                .iter()
                .any(|c: &Column| c.label == label && c.field == field)
        {
            return Err(storage("duplicate or oversized property index name"));
        }
        let ty = graph
            .tables
            .get(&label)
            .filter(|s| s.is_node() && s.primary_key.as_ref() != Some(&field))
            .and_then(|s| s.fields.iter().find(|f| f.name == field))
            .map(|f| f.ty.as_str())
            .filter(|ty| matches!(*ty, "STRING" | "INT64" | "BOOLEAN"))
            .ok_or_else(|| storage("expected a non-key STRING, INT64 or BOOLEAN node property"))?;
        out.push(Column {
            label,
            field,
            ty: ty.into(),
            counts: Counts { non_null, distinct },
        });
    }
    Ok(out)
}

fn config(seal: &impl ReadableTable<u8, &'static [u8]>, graph: &Graph) -> Result<Vec<Column>> {
    let raw = seal
        .get(CONFIG)
        .map_err(storage)?
        .ok_or_else(inconsistent)?;
    // Even with JSON escapes, all 16 pairs of 1024-byte identifiers fit.
    if raw.value().is_empty() || raw.value().len() > 256 * 1024 {
        return Err(inconsistent());
    }
    let defs: Vec<Definition> = serde_json::from_slice(raw.value()).map_err(storage)?;
    if defs.is_empty() {
        return Err(inconsistent());
    }
    columns(graph, defs)
}

fn validate(fields: &[Column], nodes: u64, len: u64) -> Result<()> {
    let mut total = 0_u64;
    for column in fields {
        let Counts { non_null, distinct } = column.counts;
        if non_null > nodes || distinct > non_null || (distinct == 0) != (non_null == 0) {
            return Err(inconsistent());
        }
        total = total.checked_add(non_null).ok_or_else(inconsistent)?;
    }
    if total != len {
        return Err(inconsistent());
    }
    Ok(())
}

fn first_id(table: &impl ReadableTable<Key, ()>, slot: u8, key: &[u8]) -> Result<Option<u64>> {
    Ok(table
        .range((slot, key, 0)..=(slot, key, u64::MAX))
        .map_err(storage)?
        .next()
        .transpose()
        .map_err(storage)?
        .map(|(k, _)| k.value().2))
}

pub(crate) struct Reader {
    fields: Vec<Column>,
    rows: ReadOnlyTable<Key, ()>,
}

impl Reader {
    pub(super) fn open(
        tx: &ReadTransaction,
        seal: &ReadOnlyTable<u8, &'static [u8]>,
        graph: &Graph,
        nodes: u64,
    ) -> Result<Self> {
        let fields = config(seal, graph)?;
        let rows = tx.open_table(ROWS).map_err(storage)?;
        validate(&fields, nodes, rows.len().map_err(storage)?)?;
        Ok(Self { fields, rows })
    }

    pub(crate) fn statistics(&self) -> impl Iterator<Item = (&str, &str, u64, u64)> {
        self.fields.iter().map(|c| {
            (
                c.label.as_str(),
                c.field.as_str(),
                c.counts.non_null,
                c.counts.distinct,
            )
        })
    }

    pub(crate) fn seek<'a>(
        &'a self,
        label: &str,
        field: &str,
        value: &Value,
        after: u64,
        budget: &'a Budget,
    ) -> Result<impl Iterator<Item = Result<u64>> + 'a> {
        budget.tick(1)?;
        let (slot, col) = self
            .fields
            .iter()
            .enumerate()
            .find(|(_, c)| c.label == label && c.field == field)
            .ok_or_else(|| storage("no property index on this column"))?;
        let key = col.key(value)?;
        budget.charge(key.len().saturating_add(9))?;
        // An oversized query literal cannot occur in a valid v2 record.
        let range = (after != u64::MAX && key.len() <= records::MAX_RECORD)
            .then(|| {
                self.rows.range(
                    (slot as u8, key.as_ref(), after + 1)..=(slot as u8, key.as_ref(), u64::MAX),
                )
            })
            .transpose()
            .map_err(storage)?;
        Ok(range.into_iter().flatten().map(|item| {
            budget.tick(1)?;
            Ok(item.map_err(storage)?.0.value().2)
        }))
    }

    pub(crate) fn counters(&self) -> Vec<Counts> {
        self.fields.iter().map(|_| Counts::default()).collect()
    }

    pub(crate) fn check(
        &self,
        counts: &mut [Counts],
        row: &Value,
        id: u64,
        budget: &Budget,
    ) -> Result<()> {
        for (slot, col) in self.fields.iter().enumerate() {
            if row["_label"] != col.label || row[&col.field].is_null() {
                continue;
            }
            let key = col.key(&row[&col.field])?;
            budget.tick(1)?;
            budget.charge(key.len().saturating_add(9))?;
            if self
                .rows
                .get((slot as u8, key.as_ref(), id))
                .map_err(storage)?
                .is_none()
            {
                return Err(storage(format!("property index disagrees with node {id}")));
            }
            counts[slot].non_null += 1;
            if first_id(&self.rows, slot as u8, &key)? == Some(id) {
                counts[slot].distinct += 1;
            }
        }
        Ok(())
    }

    pub(crate) fn check_counts(&self, counts: &[Counts]) -> Result<()> {
        if !self.fields.iter().map(|c| &c.counts).eq(counts) {
            return Err(storage("property index statistics disagree with nodes"));
        }
        Ok(())
    }
}

pub(super) struct Writer<'tx> {
    fields: Vec<Column>,
    rows: Table<'tx, Key, ()>,
}

impl<'tx> Writer<'tx> {
    pub(super) fn open(
        tx: &'tx WriteTransaction,
        seal: &Table<'_, u8, &'static [u8]>,
        graph: &Graph,
    ) -> Result<Self> {
        let fields = config(seal, graph)?;
        if !tx
            .list_tables()
            .map_err(storage)?
            .any(|t| t.name() == ROWS.name())
        {
            return Err(inconsistent());
        }
        let rows = tx.open_table(ROWS).map_err(storage)?;
        validate(
            &fields,
            graph.nodes.len() as u64,
            rows.len().map_err(storage)?,
        )?;
        Ok(Self { fields, rows })
    }

    pub(super) fn replace(
        tx: &'tx WriteTransaction,
        graph: &Graph,
        active: bool,
        requested: Option<&[(&str, &str)]>,
    ) -> Result<Option<Self>> {
        let fields = match requested {
            Some(fields) => {
                if fields.len() > MAX_FIELDS
                    || fields
                        .iter()
                        .any(|(l, f)| l.len().max(f.len()) > MAX_NAME_BYTES)
                {
                    return Err(storage("too many or oversized property index definitions"));
                }
                columns(
                    graph,
                    fields
                        .iter()
                        .map(|(l, f)| (l.to_string(), f.to_string(), 0, 0))
                        .collect(),
                )?
            }
            None if active => {
                let mut fields = config(&tx.open_table(STAMP).map_err(storage)?, graph)?;
                for col in &mut fields {
                    col.counts = Counts::default();
                }
                fields
            }
            None => return Ok(None),
        };
        tx.delete_table(tx.open_table(ROWS).map_err(storage)?)
            .map_err(storage)?;
        if fields.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            fields,
            rows: tx.open_table(ROWS).map_err(storage)?,
        }))
    }

    pub(super) fn update(&mut self, old: Option<&Value>, new: Option<&Value>) -> Result<()> {
        let row = old.or(new).ok_or_else(inconsistent)?;
        let id = row["_id"].as_u64().ok_or_else(inconsistent)?;
        for (slot, col) in self.fields.iter_mut().enumerate() {
            if row["_label"] != col.label {
                continue;
            }
            let before = old.map(|r| &r[&col.field]).filter(|v| !v.is_null());
            let after = new.map(|r| &r[&col.field]).filter(|v| !v.is_null());
            if before == after {
                continue;
            }
            let slot = slot as u8;
            if let Some(value) = before {
                let key = col.key(value)?;
                if self
                    .rows
                    .remove((slot, key.as_ref(), id))
                    .map_err(storage)?
                    .is_none()
                {
                    return Err(inconsistent());
                }
                col.counts.non_null = col
                    .counts
                    .non_null
                    .checked_sub(1)
                    .ok_or_else(inconsistent)?;
                if first_id(&self.rows, slot, &key)?.is_none() {
                    col.counts.distinct = col
                        .counts
                        .distinct
                        .checked_sub(1)
                        .ok_or_else(inconsistent)?;
                }
            }
            if let Some(value) = after {
                let key = col.key(value)?;
                if first_id(&self.rows, slot, &key)?.is_none() {
                    col.counts.distinct += 1;
                }
                if self
                    .rows
                    .insert((slot, key.as_ref(), id), ())
                    .map_err(storage)?
                    .is_some()
                {
                    return Err(inconsistent());
                }
                col.counts.non_null += 1;
            }
        }
        Ok(())
    }

    pub(super) fn seal(self, seal: &mut Table<'_, u8, &'static [u8]>, nodes: u64) -> Result<()> {
        validate(&self.fields, nodes, self.rows.len().map_err(storage)?)?;
        let fields: Vec<_> = self
            .fields
            .iter()
            .map(|c| (&c.label, &c.field, c.counts.non_null, c.counts.distinct))
            .collect();
        let bytes = serde_json::to_vec(&fields).map_err(storage)?;
        seal.insert(CONFIG, bytes.as_slice()).map_err(storage)?;
        Ok(())
    }
}
