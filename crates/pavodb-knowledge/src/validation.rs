//! A strict, offline subset of SHACL Core for a single RDF data graph.
use crate::inference::{SUB_CLASS, TYPE};
use crate::*;
use oxrdf::Term;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
mod compile;
mod graph;
mod incremental;
pub use incremental::{CheckScope, ValidatedGraph};
mod types;
use graph::Graph;
const SH: &str = "<http://www.w3.org/ns/shacl#";
fn short(v: &str) -> Option<&str> {
    v.strip_prefix(SH)?.strip_suffix('>')
}
fn sh(term: &str) -> String {
    format!("{SH}{term}>")
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct PropertyPath {
    pub predicate: String,
    pub inverse: bool,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub struct Violation {
    pub focus_node: String,
    pub result_path: Option<PropertyPath>,
    pub source_constraint_component: String,
    pub value: Option<String>,
    pub result_severity: String,
    pub source_shape: String,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ValidationReport {
    pub conforms: bool,
    pub results: Vec<Violation>,
}

#[derive(Debug, Clone, Default)]
struct Targets {
    nodes: BTreeSet<String>,
    classes: BTreeSet<String>,
    subjects: BTreeSet<String>,
    objects: BTreeSet<String>,
}
#[derive(Debug, Clone)]
enum Test {
    Count(usize),
    Class(String),
    Datatype(String),
    Kind(String),
    Contains(String),
    UniqueLang(bool),
    In(BTreeSet<String>),
    Language(BTreeSet<String>),
    Bound(Term),
}
#[derive(Debug, Clone)]
struct Constraint {
    field: String,
    component: String,
    test: Test,
}
#[derive(Debug, Clone)]
struct Shape {
    id: String,
    targets: Targets,
    links: Vec<String>,
    disabled: bool,
    property: Option<PropertyPath>,
    severity: String,
    constraints: Vec<Constraint>,
}
#[derive(Debug, Clone)]
pub struct Shapes {
    items: BTreeMap<String, Shape>,
}

impl Constraint {
    fn valid(&self, raw: &str, g: &Graph<'_>, b: &Budget) -> Result<bool> {
        b.tick(1)?;
        b.charge(80 + raw.len())?;
        let value = model::term(raw, true)?;
        Ok(match &self.test {
            Test::Class(class) => g.instance(raw, class, b)?,
            Test::Datatype(iri) => types::matches_type(&value, iri),
            Test::Kind(name) => types::kind(&value, name),
            Test::In(set) => set.contains(raw),
            Test::Language(tags) => {
                b.tick(tags.len())?;
                if let Term::Literal(l) = &value
                    && let Some(tag) = l.language()
                {
                    let tag = tag.to_ascii_lowercase();
                    tags.iter().any(|prefix| {
                        prefix == "*"
                            || prefix == &tag
                            || tag.strip_prefix(prefix).is_some_and(|s| s.starts_with('-'))
                    })
                } else {
                    false
                }
            }
            Test::Count(n) => types::length(&value).is_some_and(|size| {
                if self.field == "minLength" {
                    size >= *n
                } else {
                    size <= *n
                }
            }),
            Test::Bound(bound) => {
                types::compare(&value, bound).is_some_and(|cmp| match self.field.as_str() {
                    "minInclusive" => cmp.is_ge(),
                    "minExclusive" => cmp.is_gt(),
                    "maxInclusive" => cmp.is_le(),
                    _ => cmp.is_lt(),
                })
            }
            _ => return Err(invalid("unsupported per-value constraint")),
        })
    }
}

impl Shape {
    fn inspect(
        &self,
        focus: &str,
        data: &Graph<'_>,
        results: &mut Vec<Violation>,
        b: &Budget,
    ) -> Result<()> {
        let mut values = BTreeSet::new();
        if let Some(p) = &self.property {
            for item in data.values(focus, &p.predicate, p.inverse) {
                b.tick(1)?;
                b.charge(64)?;
                values.insert(item);
            }
        } else {
            values.insert(focus);
        }
        for c in &self.constraints {
            b.tick(1)?;
            let mut issue = |value: Option<&str>| -> Result<()> {
                b.charge(
                    400 + self.id.len()
                        + self.severity.len()
                        + self.property.as_ref().map_or(0, |p| p.predicate.len())
                        + focus.len()
                        + value.map_or(0, str::len),
                )?;
                results.push(Violation {
                    focus_node: focus.into(),
                    source_shape: self.id.clone(),
                    result_path: self.property.clone(),
                    source_constraint_component: c.component.clone(),
                    value: value.map(String::from),
                    result_severity: self.severity.clone(),
                });
                Ok(())
            };
            match &c.test {
                Test::Count(n) if c.field == "minCount" => {
                    if values.len() < *n {
                        issue(None)?;
                    }
                }
                Test::Count(n) if c.field == "maxCount" => {
                    if values.len() > *n {
                        issue(None)?;
                    }
                }
                Test::Contains(value) => {
                    if !values.contains(value.as_str()) {
                        issue(None)?;
                    }
                }
                Test::UniqueLang(enforce) => {
                    if !enforce {
                        continue;
                    }
                    let mut counts = BTreeMap::<String, u32>::new();
                    for raw in &values {
                        b.tick(1)?;
                        if let Term::Literal(l) = model::term(raw, true)?
                            && let Some(tag) = l.language()
                        {
                            b.charge(80 + tag.len())?;
                            let n = counts.entry(tag.to_ascii_lowercase()).or_default();
                            *n += 1;
                            if *n == 2 {
                                issue(None)?;
                            }
                        }
                    }
                }
                _ => {
                    for raw in &values {
                        if !c.valid(raw, data, b)? {
                            issue(Some(raw))?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
impl Shapes {
    pub fn validate<'a>(
        &self,
        facts: impl IntoIterator<Item = &'a Fact>,
        budget: &Budget,
    ) -> Result<ValidationReport> {
        let g = Graph::new(facts, budget)?;
        self.evaluate(&g, None, budget)
    }
    fn evaluate(
        &self,
        g: &Graph<'_>,
        only: Option<&BTreeSet<&str>>,
        budget: &Budget,
    ) -> Result<ValidationReport> {
        let mut results = vec![];
        let mut todo = BTreeSet::new();
        for shape in self.items.values().filter(|s| !s.disabled) {
            for focus in g.targets(&shape.targets, budget)? {
                if only.is_some_and(|subset| !subset.contains(focus)) {
                    continue;
                }
                for id in std::iter::once(&shape.id).chain(&shape.links) {
                    budget.tick(1)?;
                    budget.charge(96)?;
                    if !self.items[id].disabled && todo.insert((id, focus)) {
                        self.items[id].inspect(focus, g, &mut results, budget)?;
                    }
                }
            }
        }
        results.sort_unstable();
        budget.check()?;
        Ok(ValidationReport {
            conforms: results.is_empty(),
            results,
        })
    }
}
