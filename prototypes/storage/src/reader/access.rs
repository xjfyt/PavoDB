//! Per-access counters for a single profiled statement. RecordReader remains
//! immutable and shareable. Only the instrumented cursors hold these counters.
use super::{Budget, RecordKind, RecordReader};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Successful entity decodes include endpoint validation and repeated reads.
/// Logical reads count primary probes, property or adjacency entries, or
/// visited records for scan paths. They are not physical I/O measurements.
#[derive(Default, Debug)]
#[doc(hidden)]
pub struct ReadCounts {
    logical: AtomicUsize,
    nodes: AtomicUsize,
    edges: AtomicUsize,
}

impl ReadCounts {
    pub fn totals(&self) -> (usize, usize, usize) {
        (
            self.logical.load(Ordering::Relaxed),
            self.nodes.load(Ordering::Relaxed),
            self.edges.load(Ordering::Relaxed),
        )
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct ReadAccess<'a> {
    pub(super) reader: &'a RecordReader,
    pub(super) budget: &'a Budget,
    counts: Option<&'a ReadCounts>,
}

impl RecordReader {
    #[doc(hidden)]
    pub fn access<'a>(
        &'a self,
        budget: &'a Budget,
        counts: Option<&'a ReadCounts>,
    ) -> ReadAccess<'a> {
        ReadAccess {
            reader: self,
            budget,
            counts,
        }
    }
}

impl ReadAccess<'_> {
    pub(super) fn logical_read(self) {
        if let Some(c) = self.counts {
            c.logical.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn decoded(self, kind: RecordKind) {
        if let Some(c) = self.counts {
            let records = match kind {
                RecordKind::Node => &c.nodes,
                RecordKind::Edge => &c.edges,
            };
            records.fetch_add(1, Ordering::Relaxed);
        }
    }
}
