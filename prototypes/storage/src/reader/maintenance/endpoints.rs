//! A walk checks all nodes before its first edge. Reuse only the label and
//! original byte cost of those nodes, for that walk on that exact snapshot.
use super::{
    Budget, IndexAudit, RecordKind, RecordReader, Result, Schema, Value, inconsistent, records,
};
use std::borrow::Cow;

#[cfg(test)]
#[path = "../../tests/audit_endpoints.rs"]
mod tests;

#[derive(Clone, Copy, Default)]
struct Stamp {
    bytes: u32, // Zero is a hole. No valid entity has an empty encoding.
    label: u32,
}

const LABELS: usize = 1024;
const PAGE_LEN: usize = 4096;
const PAGES: usize = 255;
const _: () = {
    assert!(records::MAX_RECORD <= u32::MAX as usize);
    assert!(
        size_of::<CheckedNodes>()
            + LABELS * size_of::<&str>()
            + PAGES * (size_of::<Vec<Stamp>>() + PAGE_LEN * size_of::<Stamp>())
            <= 8 * 1024 * 1024
    );
};

pub(super) struct CheckedNodes<'r> {
    reader: &'r RecordReader,
    labels: Vec<&'r str>,
    first: Option<u64>,
    pages: Vec<Vec<Stamp>>,
}

impl<'r> CheckedNodes<'r> {
    pub(super) fn new(reader: &'r RecordReader) -> Self {
        let mut labels = Vec::new();
        let mut pages = Vec::new();
        let count = reader.catalogue.tables.len();
        if reader.info.edges != 0
            && count <= LABELS
            && labels.try_reserve_exact(count).is_ok()
            && pages.try_reserve_exact(PAGES).is_ok()
        {
            // Catalogue order is BTreeMap order by exact, validated name.
            labels.extend(
                reader
                    .schemas()
                    .filter(|s| s.is_node())
                    .map(|s| s.name.as_str()),
            );
            pages.resize_with(PAGES, Vec::new);
        }
        Self {
            reader,
            labels,
            first: None,
            pages,
        }
    }

    fn slot(&self, id: u64) -> Option<(usize, usize)> {
        let offset = usize::try_from(id.checked_sub(self.first?)?).ok()?;
        Some((offset / PAGE_LEN, offset % PAGE_LEN))
    }

    pub(super) fn remember(&mut self, id: u64, schema: &Schema, bytes: usize) {
        self.first.get_or_insert(id);
        let Some((page, slot)) = self.slot(id) else {
            return;
        };
        let Some(page) = self.pages.get_mut(page) else {
            return;
        };
        let Ok(label) = self.labels.binary_search(&schema.name.as_str()) else {
            return;
        };
        if page.is_empty() {
            // Never size an allocation from an ID, count or high-water mark.
            if page.try_reserve_exact(PAGE_LEN).is_err() {
                return;
            }
            page.resize(PAGE_LEN, Stamp::default());
        }
        page[slot] = Stamp {
            bytes: bytes as u32,
            label: label as u32,
        };
    }

    fn lookup(&self, id: u64) -> Option<(&'r str, usize)> {
        let (page, slot) = self.slot(id)?;
        let stamp = self.pages.get(page)?.get(slot)?;
        (stamp.bytes != 0).then(|| (self.labels[stamp.label as usize], stamp.bytes as usize))
    }

    fn label(&self, id: u64, budget: &Budget) -> Result<Cow<'r, str>> {
        if let Some((label, bytes)) = self.lookup(id) {
            // Mirror get(Node): tick before fetch, charge before decode, check
            // cancellation again at the end. A hit never discounts the work.
            budget.tick(1)?;
            budget.charge(bytes)?;
            budget.check()?;
            return Ok(Cow::Borrowed(label));
        }
        let mut row = self
            .reader
            .get(RecordKind::Node, id, budget)?
            .ok_or_else(inconsistent)?;
        let Value::String(name) = row["_label"].take() else {
            return Err(inconsistent());
        };
        Ok(Cow::Owned(name))
    }

    pub(super) fn check_edge(
        &self,
        schema: &Schema,
        src: u64,
        dst: u64,
        budget: &Budget,
        report: Option<&mut IndexAudit>,
    ) -> Result<()> {
        // As in decode without an anchor: destination first, self-loop once.
        let to = self.label(dst, budget)?;
        if src == dst {
            RecordReader::check_endpoints(schema, &to, &to)?;
            if let Some(profile) = report {
                profile.endpoint_checks += 1;
                profile.endpoint_hits += u64::from(matches!(to, Cow::Borrowed(_)));
            }
        } else {
            let from = self.label(src, budget)?;
            RecordReader::check_endpoints(schema, &from, &to)?;
            if let Some(profile) = report {
                profile.endpoint_checks += 2;
                profile.endpoint_hits += u64::from(matches!(to, Cow::Borrowed(_)))
                    + u64::from(matches!(from, Cow::Borrowed(_)));
            }
        }
        Ok(())
    }
}
