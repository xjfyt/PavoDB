use super::*;
use std::sync::Arc;

/// Immutable baseline: a failed refresh cannot change the last good report.
/// Build a fresh baseline when shape definitions or the view policy change.
#[derive(Debug, Clone)]
pub struct ValidatedGraph {
    shapes: Arc<Shapes>,
    facts: BTreeSet<Fact>,
    report: ValidationReport,
    scope: CheckScope,
}

#[derive(Debug, Copy, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "method", rename_all = "camelCase")]
pub enum CheckScope {
    Full,
    Endpoints { candidates: usize },
}
impl Shapes {
    pub fn baseline(self, facts: BTreeSet<Fact>, budget: &Budget) -> Result<ValidatedGraph> {
        let report = self.validate(&facts, budget)?;
        Ok(ValidatedGraph {
            shapes: Arc::new(self),
            facts,
            report,
            scope: CheckScope::Full,
        })
    }
}

impl ValidatedGraph {
    pub fn report(&self) -> &ValidationReport {
        &self.report
    }
    pub fn scope(&self) -> CheckScope {
        self.scope
    }
    pub fn refresh(&self, next: BTreeSet<Fact>, budget: &Budget) -> Result<Self> {
        budget.tick(next.len() + self.facts.len())?;
        let mut endpoints = BTreeSet::new();
        let mut full = false;
        for f in self.facts.symmetric_difference(&next) {
            budget.tick(1)?;
            // A change to a distant value can invalidate an upstream focus.
            if self.shapes.nested || matches!(f.predicate.as_str(), TYPE | SUB_CLASS) {
                full = true;
                break;
            }
            // Direct and inverse property paths and predicate-based targets
            // can only change at the two endpoints. Class changes above may
            // invalidate an unbounded set of targets or value class checks.
            budget.charge(128)?;
            endpoints.insert(f.subject.as_str());
            endpoints.insert(f.object.as_str());
        }
        let (report, scope) = if full {
            (self.shapes.validate(&next, budget)?, CheckScope::Full)
        } else {
            let g = Graph::new(&next, budget)?;
            let mut partial = self.shapes.evaluate(&g, Some(&endpoints), budget)?;
            for v in &self.report.results {
                budget.tick(1)?;
                if !endpoints.contains(v.focus_node.as_str()) {
                    budget.charge(v.size())?;
                    partial.results.push(v.clone());
                }
            }
            partial.results.sort_unstable();
            partial.conforms = partial.results.is_empty();
            (
                partial,
                CheckScope::Endpoints {
                    candidates: endpoints.len(),
                },
            )
        };
        budget.check()?;
        Ok(Self {
            shapes: Arc::clone(&self.shapes),
            facts: next,
            report,
            scope,
        })
    }
}
impl Violation {
    pub(crate) fn size(&self) -> usize {
        400 + self.source_shape.len()
            + self.focus_node.len()
            + self.source_constraint_component.len()
            + self.value.as_ref().map_or(0, String::len)
            + self.result_severity.len()
            + self.result_path.as_ref().map_or(0, |p| p.predicate.len())
    }
}
