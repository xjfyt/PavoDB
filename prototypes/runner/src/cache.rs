//! Each connection caches parsed text only. Parameter binding, graph lookup,
//! transaction checks and result budgets always run in the current session.

use super::{Page, Prepared, Result, Session};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

pub(super) const MAX_ENTRIES: usize = 64;
pub(super) const MAX_TEXT: usize = 16 * 1024;
pub(super) const MAX_BYTES: usize = 256 * 1024;

struct Entry {
    used: u64,
    plan: Arc<Prepared>,
}

#[derive(Default)]
pub(super) struct Cache {
    enabled: bool,
    entries: HashMap<Box<str>, Entry>,
    bytes: usize,
    hits: u64,
    misses: u64,
    bypasses: u64,
    evictions: u64,
}

impl Cache {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    pub(super) fn plan(&mut self, session: &Session, text: String) -> Result<Arc<Prepared>> {
        if !self.enabled || text.len() > MAX_TEXT {
            self.bypasses = self.bypasses.saturating_add(1);
            return session.prepare(&text).map(Arc::new);
        }
        let used = self.hits.saturating_add(self.misses);
        if let Some(entry) = self.entries.get_mut(text.as_str()) {
            self.hits = self.hits.saturating_add(1);
            entry.used = used;
            return Ok(Arc::clone(&entry.plan));
        }

        // Parse first: a malformed request cannot evict a working query.
        self.misses = self.misses.saturating_add(1);
        let plan = Arc::new(session.prepare(&text)?);
        while self.entries.len() >= MAX_ENTRIES || self.bytes + text.len() > MAX_BYTES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
                .expect("a single cacheable text always fits");
            self.entries.remove(&oldest);
            self.bytes -= oldest.len();
            self.evictions = self.evictions.saturating_add(1);
        }
        self.bytes += text.len();
        self.entries.insert(
            text.into_boxed_str(),
            Entry {
                used,
                plan: Arc::clone(&plan),
            },
        );
        Ok(plan)
    }

    pub(super) fn stats(&self, handles: usize, prepared_bytes: usize) -> Page {
        Page {
            columns: [
                "enabled",
                "entries",
                "sourceBytes",
                "hits",
                "misses",
                "bypasses",
                "evictions",
                "preparedHandles",
                "preparedBytes",
            ]
            .map(String::from)
            .into(),
            rows: vec![vec![
                json!(self.enabled),
                json!(self.entries.len()),
                json!(self.bytes),
                json!(self.hits),
                json!(self.misses),
                json!(self.bypasses),
                json!(self.evictions),
                json!(handles),
                json!(prepared_bytes),
            ]],
            ..Page::default()
        }
    }
}
