//! Optional v2 indexes are accelerators only. Resolve every hit through the
//! same table, record and endpoint checks as a direct identity lookup.
use super::{Anchor, ReadAccess, RecordKind, RecordReader, inconsistent};
use crate::{index, records, storage};
use pavodb_contracts::{Budget, Direction, Result, Value};
use redb::{ReadOnlyTable, ReadableTable};

type Neighbors<'a> = Box<dyn Iterator<Item = Result<(Value, Value)>> + 'a>;

impl RecordReader {
    /// (Node label, property, non-null row count, distinct value count).
    /// Only active optional equality indexes are listed.
    pub fn property_indexes(&self) -> impl Iterator<Item = (&str, &str, u64, u64)> {
        self.indexes
            .as_ref()
            .and_then(|t| t.properties.as_ref())
            .into_iter()
            .flat_map(|p| p.statistics())
    }

    /// Exact, typed, non-null equality lookup on a configured property.
    /// Yields validated nodes in identity order, excluding `after`. A missing
    /// index is an error. Stop and discard partial results on the first error.
    pub fn seek_property<'a>(
        &'a self,
        label: &'a str,
        field: &'a str,
        value: &'a Value,
        after: u64,
        budget: &'a Budget,
    ) -> Result<impl Iterator<Item = Result<Value>> + 'a> {
        self.access(budget, None)
            .seek_property(label, field, value, after)
    }

    /// Match a node's typed primary key, as in Graph::lookup. A missing table
    /// or mismatched key type returns None. Older snapshots scan node records.
    pub fn get_by_primary_key(
        &self,
        label: &str,
        key: &Value,
        budget: &Budget,
    ) -> Result<Option<Value>> {
        self.access(budget, None).get_by_primary_key(label, key)
    }

    /// Intersect the outgoing and incoming index ranges of two known IDs.
    /// Returns full checked edges in identity order, excluding "after".
    /// Requires active v2 indexes. Audit first when a miss must be definitive.
    pub fn edges_between<'a>(
        &'a self,
        source: u64,
        target: u64,
        after: u64,
        budget: &'a Budget,
    ) -> Result<impl Iterator<Item = Result<Value>> + 'a> {
        budget.check()?;
        let tables = self
            .indexes
            .as_ref()
            .ok_or_else(|| storage("v2 indexes unavailable"))?;
        // Both ranges are ordered by the same edge ID. After a mismatch
        // skip directly to the larger ID. Never decode a nonmatching edge
        // or keep a vector proportional to a hub's degree.
        let first = move |table: &ReadOnlyTable<(u64, u64), ()>,
                          node: u64,
                          start: u64|
              -> Result<Option<u64>> {
            budget.tick(1)?;
            let mut range = table
                .range((node, start)..=(node, u64::MAX))
                .map_err(storage)?;
            let item = range.next().transpose().map_err(storage)?;
            Ok(item.map(|(k, _)| k.value().1))
        };
        let mut lower = after.checked_add(1);
        Ok(std::iter::from_fn(move || {
            let mut start = lower.take()?;
            let result = (|| -> Result<Option<Value>> {
                loop {
                    let Some(a) = first(&tables.outgoing, source, start)? else {
                        return Ok(None);
                    };
                    let Some(b) = first(&tables.incoming, target, a)? else {
                        return Ok(None);
                    };
                    if a != b {
                        start = b;
                        continue;
                    }
                    let row = self
                        .get(RecordKind::Edge, a, budget)?
                        .filter(|r| r["_src"] == source && r["_dst"] == target)
                        .ok_or_else(inconsistent)?;
                    lower = a.checked_add(1);
                    return Ok(Some(row));
                }
            })();
            result.transpose()
        }))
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
        self.access(budget, None)
            .checked_neighbors(node, direction, after)
    }
}

impl<'a> ReadAccess<'a> {
    pub fn seek_property(
        self,
        label: &'a str,
        field: &'a str,
        value: &'a Value,
        after: u64,
    ) -> Result<impl Iterator<Item = Result<Value>> + 'a> {
        self.budget.check()?;
        let properties = self
            .reader
            .indexes
            .as_ref()
            .and_then(|t| t.properties.as_ref())
            .ok_or_else(|| storage("no active property indexes"))?;
        let mut ids = properties.seek(label, field, value, after, self.budget)?;
        let mut done = false;
        Ok(std::iter::from_fn(move || {
            if done {
                return None;
            }
            let id = ids.next()?;
            let row = (|| {
                let id = id?;
                self.logical_read();
                self.get(RecordKind::Node, id)?
                    .filter(|n| n["_label"] == label && n[field] == *value)
                    .ok_or_else(inconsistent)
            })();
            done = row.is_err();
            Some(row)
        })
        .fuse())
    }

    pub fn get_by_primary_key(self, label: &str, key: &Value) -> Result<Option<Value>> {
        self.budget.tick(1)?;
        let Some(schema) = self.reader.catalogue.tables.get(label) else {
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
        if let Some(tables) = &self.reader.indexes {
            let bytes = index::primary_key(label, key, self.budget)?;
            self.logical_read();
            let Some(hit) = tables.primary.get(bytes.as_slice()).map_err(storage)? else {
                return Ok(None);
            };
            let node = self
                .get(RecordKind::Node, hit.value())?
                .filter(matches)
                .ok_or_else(inconsistent)?;
            return Ok(Some(node));
        }
        for row in self.scan(RecordKind::Node, 0)? {
            let node = row?;
            if matches(&node) {
                return Ok(Some(node));
            }
        }
        Ok(None)
    }

    pub fn checked_neighbors(
        self,
        node: u64,
        direction: Direction,
        after: u64,
    ) -> Result<Neighbors<'a>> {
        self.budget.tick(1)?;
        if after == u64::MAX {
            return Ok(Box::new(std::iter::empty()));
        }
        let outbound = direction != Direction::In;
        let inbound = direction != Direction::Out;
        let mut anchor = Anchor {
            id: node,
            label: None,
        };
        let Some(tables) = &self.reader.indexes else {
            let rows = self.scan_records(RecordKind::Edge, after, Some(anchor))?;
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
                self.budget.check()?;
                let left = out.peek().cloned().transpose()?;
                let right = inc.peek().cloned().transpose()?;
                let Some(id) = left.into_iter().chain(right).min() else {
                    return Ok(None);
                };
                let from = left == Some(id);
                let to = right == Some(id);
                // Both consumes two stored keys for a self-loop but decodes it once.
                if from {
                    out.next();
                    self.logical_read();
                }
                if to {
                    inc.next();
                    self.logical_read();
                }
                let (edge, other) = self
                    .fetch(RecordKind::Edge, id, Some(&mut anchor))?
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
