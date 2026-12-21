//! Source sequence and event identity travel inside the journaled batch ID.
//! No secondary progress file or opaque changes to the v1 journal.
use super::*;
use pavodb::{ImportMode, ImportReport, ImportStatus};

pub(super) const PREFIX: &str = "pavodb/import/v1/";

fn namespace(source: &str) -> Result<String> {
    name(source)?;
    if source.len() > 1024 {
        return Err(invalid("source exceeds 1024 bytes"));
    }
    Ok(format!("{PREFIX}{}:{source}/", source.len()))
}
fn check_duplicates<'a, K: Ord + 'a>(
    rows: impl Iterator<Item = &'a K>,
    group: &'static str,
    r: &mut ImportReport,
) {
    let mut seen = BTreeSet::new();
    for (i, k) in rows.enumerate() {
        if !seen.insert(k) {
            r.reject(
                group,
                Some(i + 1),
                invalid("duplicate business key in batch"),
            );
        }
    }
}

impl Knowledge {
    /// Highest contiguous imported sequence in this source's namespace.
    /// This is separate from the whole-ledger replication checkpoint.
    pub fn import_position(&self, source: &str) -> Result<u64> {
        self.position(&namespace(source)?, None)
    }
    fn position(&self, prefix: &str, budget: Option<&Budget>) -> Result<u64> {
        self.checked_head()?;
        // BTreeMap order is numeric for the fixed-width, zero-padded sequence.
        // Refuse an ambiguous history even when an older writer created it.
        let mut seq = 0;
        let mut previous = None;
        for (key, &index) in self.positions.range(prefix.to_owned()..) {
            let Some(suffix) = key.strip_prefix(prefix) else {
                break;
            };
            if let Some(b) = budget {
                b.tick(1)?;
            }
            seq += 1;
            let Some(id) = suffix.strip_prefix(&format!("{seq:020}/")) else {
                return Err(invalid("noncontiguous knowledge import history"));
            };
            name(id)?;
            if previous.is_some_and(|p| p >= index) {
                return Err(invalid("out-of-order knowledge import history"));
            }
            previous = Some(index);
        }
        Ok(seq)
    }

    /// Import one complete observation. Source, sequence and original ID are
    /// bound to the same event as all evidence, identity and permission changes.
    /// An unchanged new event is rejected because v1 has no durable no-op events.
    pub fn import_batch(
        &mut self,
        source: &str,
        sequence: u64,
        mut batch: Batch,
        mode: ImportMode,
        budget: &Budget,
    ) -> Result<ImportReport> {
        budget.check()?;
        let prefix = namespace(source)?;
        let position = self.position(&prefix, Some(budget))?;
        let mut report = ImportReport::new(position);
        if sequence == 0 || sequence > position.saturating_add(1) {
            report.reject(
                "batch",
                None,
                invalid("expected a contiguous sequence starting at 1"),
            );
            return Ok(report);
        }
        if let Err(e) = name(&batch.id) {
            report.reject("batch", None, e);
            return Ok(report);
        }
        batch.id = format!("{prefix}{sequence:020}/{}", batch.id);
        let text = match name(&batch.id).and_then(|_| body(&batch)) {
            Ok(t) => t,
            Err(e) => {
                report.reject("batch", None, e);
                return Ok(report);
            }
        };
        budget.charge(text.len())?;
        if sequence <= position {
            if let Some(&i) = self.positions.get(&batch.id)
                && body(&self.commits[i].batch)? == text
            {
                report.status = ImportStatus::Duplicate;
            } else {
                report.reject(
                    "batch",
                    None,
                    invalid("sequence reused with different event or content"),
                );
            }
            return Ok(report);
        }
        let n = batch.identities.len()
            + batch.revisions.len()
            + batch.access.len()
            + usize::from(batch.validation.is_some());
        if !(1..=4096).contains(&n) {
            report.reject("batch", None, invalid("expected 1..4096 source records"));
            return Ok(report);
        }
        budget.tick(n)?;
        budget.charge(n * 64)?;
        check_duplicates(
            batch.identities.iter().map(|i| &i.id),
            "identity",
            &mut report,
        );
        check_duplicates(
            batch.revisions.iter().map(|r| &r.origin),
            "revision",
            &mut report,
        );
        check_duplicates(
            batch.access.iter().map(|a| &a.origin),
            "access",
            &mut report,
        );
        if report.status == ImportStatus::Rejected {
            return Ok(report);
        }
        let state = match self.prepare(&batch, budget) {
            Ok(Some(s)) if s.accepted() => s,
            Ok(Some(_)) => {
                report.reject(
                    "batch",
                    None,
                    Error::new("validation", "batch failed enforced shapes"),
                );
                return Ok(report);
            }
            Ok(None) => {
                report.reject(
                    "batch",
                    None,
                    invalid("no changes to checkpoint; retry the original sequence"),
                );
                return Ok(report);
            }
            Err(e) if matches!(e.stage.as_str(), "storage" | "budget" | "cancelled") => {
                return Err(e);
            }
            Err(e) => {
                report.reject("batch", None, e);
                return Ok(report);
            }
        };
        state.count_import(&batch, self.commits.len(), &mut report);
        budget.check()?;
        if mode == ImportMode::Commit {
            self.publish(batch, text, state, budget)?;
            report.position = sequence;
            report.status = ImportStatus::Committed;
        }
        Ok(report)
    }
}
