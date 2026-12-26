//! Demand-driven rebuild from visible statements. Proofs form a DAG because
//! a conclusion can only reference nodes already present in the agenda.
use crate::*;
mod refresh;
#[cfg(test)]
mod tests;
pub use refresh::ProofRefresh;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const TYPE: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>";
pub(crate) const SUB_CLASS: &str = "<http://www.w3.org/2000/01/rdf-schema#subClassOf>";
const SUB_PROPERTY: &str = "<http://www.w3.org/2000/01/rdf-schema#subPropertyOf>";
const DOMAIN: &str = "<http://www.w3.org/2000/01/rdf-schema#domain>";
const RANGE: &str = "<http://www.w3.org/2000/01/rdf-schema#range>";
const BROADER: &str = "<http://www.w3.org/2004/02/skos/core#broader>";
const NARROWER: &str = "<http://www.w3.org/2004/02/skos/core#narrower>";
const ANCESTOR: &str = "<http://www.w3.org/2004/02/skos/core#broaderTransitive>";
const DESCENDANT: &str = "<http://www.w3.org/2004/02/skos/core#narrowerTransitive>";
const INVERSE: &str = "<http://www.w3.org/2002/07/owl#inverseOf>";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Rule {
    SubClass,
    SubProperty,
    Domain,
    Range,
    InverseOf,
    SkosBroader,
}

impl Rule {
    // Every binary rule requires this predicate on its right operand.
    // The unary SKOS conversion is handled separately, before pairing.
    fn right_predicate(self) -> &'static str {
        match self {
            Self::SubClass => SUB_CLASS,
            Self::SubProperty => SUB_PROPERTY,
            Self::Domain => DOMAIN,
            Self::Range => RANGE,
            Self::InverseOf => INVERSE,
            Self::SkosBroader => ANCESTOR,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuleSet {
    /// Algorithm version. Enabled rules are part of the same cache key.
    pub version: u32,
    pub enabled: BTreeSet<Rule>,
}
impl RuleSet {
    pub fn rdfs() -> Self {
        use Rule::*;
        Self {
            version: 1,
            enabled: BTreeSet::from([SubClass, SubProperty, Domain, Range]),
        }
    }
    pub(crate) fn check(&self) -> Result<()> {
        if self.version != 1 {
            return Err(invalid("unknown rule version"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Cause {
    Asserted { evidence: usize },
    Derived { rule: Rule, parents: Vec<usize> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proof {
    pub fact: Fact,
    /// Indices in the evidence array. No member is inferred.
    pub support: BTreeSet<usize>,
    pub cause: Cause,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Conclusion {
    pub fact: Fact,
    /// All inclusion-minimal supports, one witness per support.
    pub proofs: Vec<usize>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Inference {
    pub checkpoint: Checkpoint,
    pub view: View,
    pub rules: RuleSet,
    pub evidence: Vec<Evidence>,
    pub proofs: Vec<Proof>,
    pub conclusions: Vec<Conclusion>,
}
impl Inference {
    pub fn find(&self, fact: &Fact) -> Option<&Conclusion> {
        let i = self
            .conclusions
            .binary_search_by(|c| c.fact.cmp(fact))
            .ok()?;
        self.conclusions.get(i)
    }
}
impl Knowledge {
    pub fn infer(&self, view: &View, rules: &RuleSet, budget: &Budget) -> Result<Inference> {
        self.infer_graphs(view, rules, None, budget)
            .map(|(out, _)| out)
    }
}

struct Engine<'a> {
    budget: &'a Budget,
    proofs: Vec<Proof>,
    roots: BTreeMap<Fact, Vec<usize>>,
}
impl Engine<'_> {
    fn insert(&mut self, fact: Fact, cause: Cause) -> Result<()> {
        self.budget.tick(1)?;
        self.budget.charge(256 + fact.size() * 2)?;
        let mut support = BTreeSet::new();
        match &cause {
            Cause::Asserted { evidence } => {
                support.insert(*evidence);
            }
            Cause::Derived { parents, .. } => {
                for &p in parents {
                    let source = &self.proofs[p].support;
                    self.budget.tick(source.len())?;
                    self.budget.charge(source.len().saturating_mul(48))?;
                    support.extend(source);
                }
            }
        }
        let existing = self.roots.entry(fact.clone()).or_default();
        // Subset dominance is monotone under the union used by every rule.
        // A self-supporting cycle can never add a smaller support for its root.
        self.budget
            .tick(existing.len().saturating_mul(1 + support.len()))?;
        for &p in existing.iter() {
            if self.proofs[p].support.is_subset(&support) {
                return Ok(());
            }
        }
        existing.retain(|&p| !support.is_subset(&self.proofs[p].support));
        existing.push(self.proofs.len());
        self.proofs.push(Proof {
            fact,
            support,
            cause,
        });
        Ok(())
    }
    fn expand(&mut self, i: usize, j: usize, rules: &RuleSet) -> Result<()> {
        self.budget.tick(1 + rules.enabled.len())?;
        // These two rules can fire on the same pair when the predicate
        // subPropertyOf itself is the subject of a schema declaration.
        let a = &self.proofs[i].fact;
        let b = &self.proofs[j].fact;
        if rules.enabled.contains(&Rule::SubProperty)
            && a.predicate == SUB_PROPERTY
            && b.predicate == SUB_PROPERTY
            && a.object == b.subject
            && a.subject.starts_with('<')
            && b.subject.starts_with('<')
            && b.object.starts_with('<')
        {
            let fact = Fact {
                object: b.object.clone(),
                ..a.clone()
            };
            self.insert(
                fact,
                Cause::Derived {
                    rule: Rule::SubProperty,
                    parents: vec![i, j],
                },
            )?;
        }
        for &rule in &rules.enabled {
            let a = &self.proofs[i].fact;
            let b = &self.proofs[j].fact;
            if let Some((s, p, o)) = join(a, b, rule) {
                let fact = Fact {
                    subject: s.into(),
                    predicate: p.into(),
                    object: o.into(),
                    graph: a.graph.clone(),
                };
                self.insert(
                    fact,
                    Cause::Derived {
                        rule,
                        parents: vec![i, j],
                    },
                )?;
            }
        }
        Ok(())
    }
    fn active(&self, i: usize) -> bool {
        self.roots[&self.proofs[i].fact].binary_search(&i).is_ok()
    }
}

pub(crate) fn derive(
    facts: impl IntoIterator<Item = Fact>,
    rules: &RuleSet,
    budget: &Budget,
) -> Result<(Vec<Proof>, Vec<Conclusion>)> {
    derive_indexed(facts.into_iter().enumerate(), rules, budget)
}

fn derive_indexed(
    facts: impl IntoIterator<Item = (usize, Fact)>,
    rules: &RuleSet,
    budget: &Budget,
) -> Result<(Vec<Proof>, Vec<Conclusion>)> {
    derive_candidates(facts, rules, budget, |fact| {
        rules
            .enabled
            .iter()
            .any(|rule| rule.right_predicate() == fact.predicate)
    })
}

#[derive(Default)]
struct Seen {
    all: Vec<usize>,
    right: Vec<usize>,
}

fn derive_candidates(
    facts: impl IntoIterator<Item = (usize, Fact)>,
    rules: &RuleSet,
    budget: &Budget,
    may_be_right: impl Fn(&Fact) -> bool,
) -> Result<(Vec<Proof>, Vec<Conclusion>)> {
    rules.check()?;
    let mut engine = Engine {
        budget,
        proofs: vec![],
        roots: BTreeMap::new(),
    };
    for (evidence, fact) in facts {
        engine.insert(fact, Cause::Asserted { evidence })?;
    }
    let mut groups = BTreeMap::<Option<String>, Seen>::new();
    let mut i = 0;
    while !rules.enabled.is_empty() && i < engine.proofs.len() {
        budget.tick(1)?;
        let item = i;
        i += 1;
        if !engine.active(item) {
            continue;
        }
        let fact = &engine.proofs[item].fact;
        let group = groups.entry(fact.graph.clone()).or_default();
        let right = may_be_right(fact);
        if rules.enabled.contains(&Rule::SkosBroader)
            && !fact.object.starts_with('"')
            && matches!(fact.predicate.as_str(), BROADER | NARROWER | DESCENDANT)
        {
            let mut derived = fact.clone();
            if derived.predicate != BROADER {
                std::mem::swap(&mut derived.subject, &mut derived.object);
            }
            derived.predicate = ANCESTOR.into();
            engine.insert(
                derived,
                Cause::Derived {
                    rule: Rule::SkosBroader,
                    parents: vec![item],
                },
            )?;
        }
        // A later declaration can apply to any earlier fact. Otherwise only
        // previous right operands are useful. Both lists preserve proof order,
        // including alternative supports and facts generated by another rule.
        let candidates = if right { &group.all } else { &group.right };
        for &other in candidates {
            budget.tick(1)?;
            if engine.active(other) {
                engine.expand(item, other, rules)?;
                if right {
                    engine.expand(other, item, rules)?;
                }
            }
        }
        if right {
            engine.expand(item, item, rules)?;
            group.right.push(item);
        }
        group.all.push(item);
    }
    budget.check()?;
    Ok((
        engine.proofs,
        engine
            .roots
            .into_iter()
            .map(|(fact, proofs)| Conclusion { fact, proofs })
            .collect(),
    ))
}

/// Both statements are in the same graph. Never construct a literal subject or
/// a non-IRI predicate. Invalid schema objects do not generate new statements.
fn join<'a>(a: &'a Fact, b: &'a Fact, rule: Rule) -> Option<(&'a str, &'a str, &'a str)> {
    let (s, p, o) = (a.subject.as_str(), a.predicate.as_str(), a.object.as_str());
    let (x, r, y) = (b.subject.as_str(), b.predicate.as_str(), b.object.as_str());
    if r != rule.right_predicate() || y.starts_with('"') {
        return None;
    }
    match rule {
        Rule::SubClass if o == x && matches!(p, TYPE | SUB_CLASS) => Some((s, p, y)),
        Rule::SubProperty if p == x && y.starts_with('<') => Some((s, y, o)),
        Rule::Domain if p == x => Some((s, TYPE, y)),
        Rule::Range if p == x && !o.starts_with('"') => Some((o, TYPE, y)),
        Rule::InverseOf if !o.starts_with('"') && x.starts_with('<') && y.starts_with('<') => {
            if p == x {
                Some((o, y, s))
            } else if p == y {
                Some((o, x, s))
            } else {
                None
            }
        }
        Rule::SkosBroader if p == ANCESTOR && o == x => Some((s, p, y)),
        _ => None,
    }
}
