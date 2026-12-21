//! Stage an entire observation against the last published state. Indexes
//! reference immutable journal positions. Reopen uses exactly the same checks.
use super::*;

#[derive(Default, Clone)]
pub(super) struct State {
    entities: BTreeMap<String, (usize, usize)>,
    pub(super) history: BTreeMap<Origin, Vec<(usize, usize)>>,
    // Store grant positions rather than cloning all audience sets per append.
    pub(super) access: BTreeMap<Origin, (usize, usize)>,
    pub(super) policy: Option<usize>,
    pub(super) checked: Option<std::sync::Arc<ValidatedGraph>>,
    pub(super) enforce: bool,
}

impl Assertion {
    pub(crate) fn bytes(&self) -> usize {
        320 + self.id.len()
            + self.locator.len()
            + self.fact.subject.len()
            + self.fact.predicate.len()
            + self.fact.object.len()
            + self.fact.graph.as_ref().map_or(0, String::len)
            + self
                .qualifiers
                .iter()
                .map(|(k, v)| k.len() + v.len() + 80)
                .sum::<usize>()
    }
}

impl Document {
    fn check(&self, budget: &Budget) -> Result<()> {
        if self.vector.len() > 4096 || self.vector.iter().any(|v| !v.is_finite()) {
            return Err(invalid("invalid vector dimension or non-finite element"));
        }
        budget.tick(self.vector.len())?;
        let mut ids = BTreeSet::new();
        for a in &self.assertions {
            budget.tick(1 + a.qualifiers.len())?;
            budget.charge(a.bytes())?;
            name(&a.id)?;
            name(&a.locator)?;
            if !ids.insert(&a.id) {
                return Err(invalid("duplicate assertion id in document"));
            }
            if matches!((a.valid.start,a.valid.end),(Some(start),Some(end)) if start>=end) {
                return Err(invalid("empty or inverted validity interval"));
            }
            for key in a.qualifiers.keys() {
                name(key)?;
            }
            a.fact.check()?;
        }
        Ok(())
    }
}

impl Knowledge {
    pub(super) fn prepare(&self, batch: &Batch, budget: &Budget) -> Result<Option<State>> {
        let previous = &self.state;
        let count = previous.entities.len() + previous.history.len() + previous.access.len();
        budget.tick(count)?;
        budget.charge(count.saturating_mul(176))?;
        for key in previous.entities.keys() {
            budget.charge(key.len())?;
        }
        for (source, versions) in &previous.history {
            budget.charge(source.dataset.len() + source.system.len() + source.document.len())?;
            budget.charge(
                versions
                    .len()
                    .saturating_mul(std::mem::size_of::<(usize, usize)>()),
            )?;
        }
        for source in previous.access.keys() {
            budget.charge(source.dataset.len() + source.system.len() + source.document.len())?;
        }
        self.stage(previous.clone(), batch, budget)
    }

    /// During load the owner has not escaped. Failure discards the entire
    /// candidate, so the private state can be staged in place without a copy.
    pub(super) fn stage(
        &self,
        mut state: State,
        batch: &Batch,
        budget: &Budget,
    ) -> Result<Option<State>> {
        name(&batch.id)?;
        if self
            .commits
            .last()
            .is_some_and(|c| batch.recorded_at < c.batch.recorded_at)
        {
            return Err(invalid("observation time moved backwards"));
        }
        let n = self.commits.len();
        let mut changed = false;
        let mut seen = BTreeSet::new();
        for (i, item) in batch.identities.iter().enumerate() {
            budget.tick(1)?;
            name(&item.id)?;
            if !seen.insert(&item.id) {
                return Err(invalid("multiple updates for one external id"));
            }
            if let Some(&(p, j)) = state.entities.get(&item.id) {
                let old = &self.commits[p].batch.identities[j];
                if old == item {
                    continue;
                }
                if old.aliases.is_empty() || old.revision.checked_add(1) != Some(item.revision) {
                    return Err(invalid("identity retired or mapping revision conflict"));
                }
            } else if item.revision != 1 || item.aliases.is_empty() {
                return Err(invalid("new identity requires aliases and revision 1"));
            }
            for alias in &item.aliases {
                budget.tick(1)?;
                name(&alias.dataset)?;
                name(&alias.system)?;
                name(&alias.kind)?;
                if let Key::Text(text) = &alias.key {
                    name(text)?;
                }
            }
            state.entities.insert(item.id.clone(), (n, i));
            changed = true;
        }
        // Check the final state, allowing atomic transfer of an alias from a
        // retired key to another external identity without ordering the inputs.
        if !batch.identities.is_empty() {
            let mut aliases = BTreeSet::new();
            for &(p, j) in state.entities.values() {
                let owner = if p == n {
                    batch
                } else {
                    &self.commits[p].batch
                };
                for alias in &owner.identities[j].aliases {
                    budget.tick(1)?;
                    budget.charge(48)?;
                    if !aliases.insert(alias) {
                        return Err(invalid("source key assigned to two identities"));
                    }
                }
            }
        }
        let mut docs = BTreeSet::new();
        for (i, rev) in batch.revisions.iter().enumerate() {
            budget.tick(1)?;
            rev.origin.check()?;
            if !docs.insert(&rev.origin) {
                return Err(invalid("multiple revisions of one document in a batch"));
            }
            let positions = state.history.entry(rev.origin.clone()).or_default();
            if let Some(&(p, j)) = positions.last() {
                let old = &self.commits[p].batch.revisions[j];
                if rev == old {
                    continue;
                }
                if old.revision.checked_add(1) != Some(rev.revision) {
                    return Err(invalid("source revision conflict"));
                }
            } else if rev.revision != 1 || rev.body.is_none() {
                return Err(invalid("new source requires a body and revision 1"));
            }
            if let Some(doc) = &rev.body {
                doc.check(budget)?;
            }
            positions.push((n, i));
            changed = true;
        }
        let mut grants = BTreeSet::new();
        for (i, access) in batch.access.iter().enumerate() {
            budget.tick(1)?;
            if !grants.insert(&access.origin) || !state.history.contains_key(&access.origin) {
                return Err(invalid("duplicate or unknown grant target"));
            }
            if let Audience::Only(users) = &access.audience {
                for user in users {
                    budget.tick(1)?;
                    name(user)?;
                }
            }
            if let Some(&(p, j)) = state.access.get(&access.origin) {
                let previous = &self.commits[p].batch.access[j];
                if previous == access {
                    continue;
                }
                if previous.revision.checked_add(1) != Some(access.revision) {
                    return Err(invalid("grant revision conflict"));
                }
            } else if access.revision != 1 {
                return Err(invalid("grant requires revision 1"));
            }
            state.access.insert(access.origin.clone(), (n, i));
            changed = true;
        }
        budget.check()?;
        self.validate_stage(batch, state, changed, budget)
    }
}

impl State {
    pub(super) fn count_import(
        &self,
        batch: &Batch,
        commit: usize,
        report: &mut pavodb::ImportReport,
    ) {
        let mut record = |index: usize, revision: u64| {
            if index != commit {
                report.unchanged += 1;
            } else if revision == 1 {
                report.inserted += 1;
            } else {
                report.updated += 1;
            }
        };
        for i in &batch.identities {
            record(self.entities[&i.id].0, i.revision);
        }
        for r in &batch.revisions {
            record(self.history[&r.origin].last().unwrap().0, r.revision);
        }
        for a in &batch.access {
            record(self.access[&a.origin].0, a.revision);
        }
        if let Some(v) = &batch.validation {
            record(self.policy.unwrap(), v.revision);
        }
    }
}
