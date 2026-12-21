//! Stage validation before the storage transaction. The last accepted cache is
//! immutable and is only replaced when both the data and the policy commit.
use super::*;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Checked {
    pub scope: CheckScope,
    pub report: ValidationReport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub base: Checkpoint,
    pub changed: bool,
    pub accepted: bool,
    pub validation: Option<Checked>,
}

impl State {
    pub(super) fn accepted(&self) -> bool {
        !self.enforce || self.checked.as_ref().is_some_and(|g| g.report().conforms)
    }
    pub(super) fn outcome(&self, b: &Budget) -> Result<Option<Checked>> {
        let Some(checked) = &self.checked else {
            return Ok(None);
        };
        for v in &checked.report().results {
            b.tick(1)?;
            b.charge(v.size())?;
        }
        Ok(Some(Checked {
            scope: checked.scope(),
            report: checked.report().clone(),
        }))
    }
}

impl Knowledge {
    /// Full policy and raw validation results are trusted-writer capabilities.
    pub fn validation_policy(&self) -> Option<&ValidationPolicy> {
        self.checked_head().ok()?;
        self.commits
            .get(self.state.policy?)?
            .batch
            .validation
            .as_ref()
    }
    pub fn last_validation(&self) -> Option<&ValidationReport> {
        self.checked_head().ok()?;
        Some(self.state.checked.as_ref()?.report())
    }
    /// Advisory preview at one head. append always validates again.
    pub fn preview(&self, batch: &Batch, budget: &Budget) -> Result<Preview> {
        budget.check()?;
        self.checked_head()?;
        if batch.id.starts_with(import::PREFIX) && !self.positions.contains_key(&batch.id) {
            return Err(invalid("reserved import event ID"));
        }
        let text = body(batch)?;
        budget.charge(text.len())?;
        let state = if let Some(&i) = self.positions.get(&batch.id) {
            if body(&self.commits[i].batch)? != text {
                return Err(invalid("event id reused with different content"));
            }
            None
        } else {
            self.prepare(batch, budget)?
        };
        let changed = state.is_some();
        let state = state.as_ref().unwrap_or(&self.state);
        Ok(Preview {
            base: self.head().clone(),
            changed,
            accepted: state.accepted(),
            validation: state.outcome(budget)?,
        })
    }

    pub(super) fn validate_stage(
        &self,
        batch: &Batch,
        mut state: State,
        mut changed: bool,
        b: &Budget,
    ) -> Result<Option<State>> {
        let prior_policy = state.policy;
        let old = prior_policy.and_then(|index| self.commits[index].batch.validation.as_ref());
        let mut policy = old;
        if let Some(update) = &batch.validation
            && Some(update) != old
        {
            if old.map_or(Some(1), |v| v.revision.checked_add(1)) != Some(update.revision) {
                return Err(invalid("validation policy revision conflict"));
            }
            state.policy = Some(self.commits.len());
            policy = Some(update);
            changed = true;
        }
        if !changed {
            return Ok(None);
        }
        let Some(profile) = policy.and_then(|p| p.profile.as_ref()) else {
            state.checked = None;
            state.enforce = false;
            return Ok(Some(state));
        };
        if let Some(g) = &profile.graph
            && !model::term(g, false)?.is_named_node()
        {
            return Err(invalid("validation graph must be an IRI"));
        }
        let mut facts = BTreeSet::new();
        for positions in state.history.values() {
            b.tick(1)?;
            let &(n, j) = positions.last().ok_or_else(data_error)?;
            let source = if n == self.commits.len() {
                batch
            } else {
                &self.commits[n].batch
            };
            let rev = &source.revisions[j];
            let Some(doc) = &rev.body else {
                continue;
            };
            for a in &doc.assertions {
                b.tick(1)?;
                if a.fact.graph != profile.graph || !a.valid.contains(batch.recorded_at) {
                    continue;
                }
                b.charge(384 + a.fact.size())?;
                let mut scoped = a.fact.scoped(&rev.origin, rev.revision);
                scoped.graph = None;
                facts.insert(scoped);
            }
        }
        if let Some(rules) = &profile.rules {
            let (_, closure) = inference::derive(facts, rules, b)?;
            facts = closure.into_iter().map(|c| c.fact).collect();
        }
        let result = if state.policy == prior_policy {
            state
                .checked
                .as_ref()
                .ok_or_else(data_error)?
                .refresh(facts, b)?
        } else {
            Shapes::compile(&profile.shapes, b)?.baseline(facts, b)?
        };
        state.checked = Some(Arc::new(result));
        state.enforce = profile.mode == ValidationMode::Enforce;
        b.check()?;
        Ok(Some(state))
    }
}
