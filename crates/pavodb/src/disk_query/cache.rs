//! Reuse parsed disk MATCH statements. The only lookup key is the original
//! text. Both a hit and a miss still bind to this call's graph and parameters.
use pavodb_contracts::{Clause, Expr, NodePattern, Statement, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

/// An opt-in, least-recently-used cache. Own one per session. Query text
/// (including literals) is retained until eviction or drop. No snapshots,
/// results, plans or parameter values are stored. Use parameters for data.
pub struct DiskStatementCache {
    state: Mutex<State>,
    max_entries: usize,
    max_bytes: usize,
}

/// Cumulative lookup counters and current occupancy. Bytes include keys,
/// entries, syntax and nested allocation capacities. They exclude allocator
/// overhead, unused queue slots and temporary references held by active calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskCacheStats {
    pub max_entries: usize,
    pub max_bytes: usize,
    pub entries: usize,
    pub bytes: usize,
    pub hits: usize,
    pub misses: usize,
    pub evictions: usize,
    /// Successful misses bypassed due to size, shape or a zero capacity.
    pub skipped: usize,
}

struct Entry {
    text: Box<str>,
    syntax: Arc<Statement>,
    bytes: usize,
}

#[derive(Default)]
struct State {
    entries: VecDeque<Entry>,
    bytes: usize,
    hits: usize,
    misses: usize,
    evictions: usize,
    skipped: usize,
}

impl Default for DiskStatementCache {
    fn default() -> Self {
        Self::new(16, 1024 * 1024)
    }
}

impl DiskStatementCache {
    /// Either limit may be zero to disable insertion. No space is preallocated.
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            state: Mutex::default(),
            max_entries,
            max_bytes,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn stats(&self) -> DiskCacheStats {
        let state = self.lock();
        DiskCacheStats {
            max_entries: self.max_entries,
            max_bytes: self.max_bytes,
            entries: state.entries.len(),
            bytes: state.bytes,
            hits: state.hits,
            misses: state.misses,
            evictions: state.evictions,
            skipped: state.skipped,
        }
    }

    pub(super) fn lookup(&self, text: &str) -> Option<Arc<Statement>> {
        let mut state = self.lock();
        let Some(i) = state.entries.iter().position(|e| &*e.text == text) else {
            state.misses = state.misses.saturating_add(1);
            return None;
        };
        state.hits = state.hits.saturating_add(1);
        if i != 0 {
            let entry = state.entries.remove(i).expect("located entry");
            state.entries.push_front(entry);
        }
        Some(Arc::clone(&state.entries[0].syntax))
    }

    pub(super) fn remember(&self, text: &str, stmt: Statement) {
        let bytes = retained(text, &stmt, self.max_bytes);
        let Some(bytes) = bytes.filter(|_| self.max_entries != 0) else {
            let mut state = self.lock();
            state.skipped = state.skipped.saturating_add(1);
            return;
        };
        let entry = Entry {
            text: text.into(),
            syntax: Arc::new(stmt),
            bytes,
        };
        let mut state = self.lock();
        // Another thread or a nested callback may already have inserted it.
        if state.entries.iter().any(|e| &*e.text == text) {
            return;
        }
        while state.entries.len() >= self.max_entries || state.bytes > self.max_bytes - bytes {
            let old = state.entries.pop_back().expect("full cache");
            state.bytes -= old.bytes;
            state.evictions = state.evictions.saturating_add(1);
        }
        state.bytes += bytes;
        state.entries.push_front(entry);
    }
}

// Charge owned heap allocations once, outside the lock. The enclosing value
// already covers inline fields. Unaccounted shapes bypass the cache.
struct Remaining(usize);

impl Remaining {
    fn charge(&mut self, bytes: usize) -> Option<()> {
        self.0 = self.0.checked_sub(bytes)?;
        Some(())
    }

    fn vector<T>(&mut self, items: &Vec<T>) -> Option<()> {
        self.charge(size_of::<T>().checked_mul(items.capacity())?)
    }

    fn name(&mut self, value: &Option<String>) -> Option<()> {
        self.charge(value.as_ref().map_or(0, String::capacity))
    }

    fn node(&mut self, node: &NodePattern) -> Option<()> {
        self.name(&node.var)?;
        self.name(&node.label)?;
        self.props(&node.props)
    }

    fn props(&mut self, props: &Vec<(String, Expr)>) -> Option<()> {
        self.vector(props)?;
        for (key, value) in props {
            self.charge(key.capacity())?;
            self.expr(value)?;
        }
        Some(())
    }

    fn expr(&mut self, expr: &Expr) -> Option<()> {
        match expr {
            Expr::Literal(Value::String(s)) | Expr::Param(s) | Expr::Var(s) => {
                self.charge(s.capacity())
            }
            Expr::Literal(Value::Null | Value::Number(_) | Value::Bool(_)) | Expr::Star => Some(()),
            Expr::Property(a, b) => {
                self.charge(a.capacity())?;
                self.charge(b.capacity())
            }
            Expr::Call(name, args) => {
                self.charge(name.capacity())?;
                self.vector(args)?;
                args.iter().try_for_each(|e| self.expr(e))
            }
            Expr::Binary(a, op, b) => {
                self.charge(op.capacity())?;
                self.charge(2 * size_of::<Expr>())?;
                self.expr(a)?;
                self.expr(b)
            }
            Expr::Unary(op, inner) => {
                self.charge(op.capacity())?;
                self.charge(size_of::<Expr>())?;
                self.expr(inner)
            }
            _ => None,
        }
    }
}

fn retained(text: &str, stmt: &Statement, limit: usize) -> Option<usize> {
    let Statement::Query(clauses) = stmt else {
        return None;
    };
    let [
        Clause::Match {
            patterns, filter, ..
        },
        Clause::Return(proj),
    ] = clauses.as_slice()
    else {
        return None;
    };
    let mut left = Remaining(limit);
    left.charge(size_of::<Entry>() + size_of::<Statement>() + 2 * size_of::<usize>())?;
    left.charge(text.len())?;
    left.vector(clauses)?;
    left.vector(patterns)?;
    for pat in patterns {
        left.name(&pat.var)?;
        left.node(&pat.start)?;
        left.vector(&pat.hops)?;
        for (rel, node) in &pat.hops {
            left.name(&rel.var)?;
            left.name(&rel.label)?;
            left.props(&rel.props)?;
            left.node(node)?;
        }
    }
    left.vector(&proj.items)?;
    for (e, name) in &proj.items {
        left.expr(e)?;
        left.charge(name.capacity())?;
    }
    left.vector(&proj.order)?;
    for (e, _) in &proj.order {
        left.expr(e)?;
    }
    for e in [filter, &proj.filter, &proj.skip, &proj.limit]
        .into_iter()
        .flatten()
    {
        left.expr(e)?;
    }
    Some(limit - left.0)
}
