//! Optional v2 indexes are accelerators only. Resolve every hit through the
//! same table, record and endpoint checks as a direct identity lookup.
use super::{Anchor, RecordKind, RecordReader, inconsistent};
use crate::{index, records, storage};
use pavodb_contracts::{Budget, Direction, Result, Value};
use redb::{ReadOnlyTable, ReadableTable};

type Neighbors<'a> = Box<dyn Iterator<Item = Result<(Value, Value)>> + 'a>;

impl RecordReader {
    /// Match a node's typed primary key, as in Graph::lookup. A missing table
    /// or mismatched key type returns None. Older snapshots scan node records.
    pub fn get_by_primary_key(
        &self,
        label: &str,
        key: &Value,
        budget: &Budget,
    ) -> Result<Option<Value>> {
        budget.tick(1)?;
        let Some(schema) = self.catalogue.tables.get(label) else {
            return Ok(None);
        };
        let Some(pk) = schema.primary_key.as_deref() else {
            return Ok(None);
        };
        let field = schema
            .fields
            .iter()
            .find(|f| f.name == pk)
            .ok_or_else(inconsistent)?;
        let valid = match (field.ty.as_str(), key) {
            ("INT64", _) => key.is_i64(),
            // An oversized query key can never occur in a valid entity.
            ("STRING", Value::String(text)) => text.len() <= records::MAX_RECORD,
            _ => false,
        };
        if !valid {
            return Ok(None);
        }
        let matches = |node: &Value| node["_label"] == label && node[pk] == *key;
        if let Some(tables) = &self.indexes {
            let bytes = index::primary_key(label, key, budget)?;
            let Some(hit) = tables.primary.get(bytes.as_slice()).map_err(storage)? else {
                return Ok(None);
            };
            let node = self
                .get(RecordKind::Node, hit.value(), budget)?
                .filter(matches)
                .ok_or_else(inconsistent)?;
            return Ok(Some(node));
        }
        for row in self.scan(RecordKind::Node, 0, budget)? {
            let node = row?;
            if matches(&node) {
                return Ok(Some(node));
            }
        }
        Ok(None)
    }

    /// Stream incident edges in strictly increasing edge identity order,
    /// resuming after a previous edge's _id (zero starts a new scan). Both
    /// merges incoming and outgoing ranges and emits a self-loop only once.
    /// Older snapshots scan and filter edges. Discard partial output on error.
    pub fn adjacent_edges<'a>(
        &'a self,
        node: u64,
        direction: Direction,
        after: u64,
        budget: &'a Budget,
    ) -> Result<Box<dyn Iterator<Item = Result<Value>> + 'a>> {
        let rows = self.checked_neighbors(node, direction, after, budget)?;
        Ok(Box::new(rows.map(|row| row.map(|(edge, _)| edge))))
    }

    /// Return each edge and the checked node on its other end. Ordering,
    /// continuation and self-loop semantics are identical to adjacent_edges.
    pub fn checked_neighbors<'a>(
        &'a self,
        node: u64,
        direction: Direction,
        after: u64,
        budget: &'a Budget,
    ) -> Result<Neighbors<'a>> {
        budget.tick(1)?;
        if after == u64::MAX {
            return Ok(Box::new(std::iter::empty()));
        }
        let outbound = direction != Direction::In;
        let inbound = direction != Direction::Out;
        let mut anchor = Anchor {
            id: node,
            label: None,
        };
        let Some(tables) = &self.indexes else {
            let rows = self.scan_records(RecordKind::Edge, after, budget, Some(anchor))?;
            return Ok(Box::new(rows.filter_map(move |row| match row {
                Ok((edge, other))
                    if (outbound && edge["_src"] == node) || (inbound && edge["_dst"] == node) =>
                {
                    Some(other.map(|n| (edge, n)).ok_or_else(inconsistent))
                }
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })));
        };

        let mut out = edge_ids(&tables.outgoing, outbound, node, after)?.peekable();
        let mut inc = edge_ids(&tables.incoming, inbound, node, after)?.peekable();
        let mut done = false;
        Ok(Box::new(std::iter::from_fn(move || {
            if done {
                return None;
            }
            let next = (|| {
                budget.check()?;
                let left = out.peek().cloned().transpose()?;
                let right = inc.peek().cloned().transpose()?;
                let Some(id) = left.into_iter().chain(right).min() else {
                    return Ok(None);
                };
                let from = left == Some(id);
                let to = right == Some(id);
                if from {
                    out.next();
                }
                if to {
                    inc.next();
                }
                let (edge, other) = self
                    .fetch(RecordKind::Edge, id, budget, Some(&mut anchor))?
                    .ok_or_else(inconsistent)?;
                if (outbound && edge["_src"] == node) != from
                    || (inbound && edge["_dst"] == node) != to
                {
                    return Err(inconsistent());
                }
                Ok(Some((edge, other.ok_or_else(inconsistent)?)))
            })();
            done = !matches!(next, Ok(Some(_)));
            next.transpose()
        })))
    }
}

fn edge_ids(
    table: &ReadOnlyTable<(u64, u64), ()>,
    enabled: bool,
    node: u64,
    after: u64,
) -> Result<impl Iterator<Item = Result<u64>> + '_> {
    let range = enabled
        .then(|| table.range((node, after + 1)..=(node, u64::MAX)))
        .transpose()
        .map_err(storage)?;
    Ok(range.into_iter().flatten().map(|entry| {
        let (key, _) = entry.map_err(storage)?;
        Ok(key.value().1)
    }))
}
