//! A strict, offline subset of SHACL Core for a single RDF data graph.
use crate::inference::{SUB_CLASS, TYPE};
use crate::*;
use oxrdf::Term;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
mod compile;
mod graph;
mod incremental;
mod pairs;
mod paths;
mod pattern;
mod qualified;
pub use incremental::{CheckScope, ValidatedGraph};
mod types;
use graph::Graph;
use pairs::Pair;
use paths::ReportPath;
pub use paths::ShapePath;
use qualified::Qualified;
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
pub struct Violation<P = PropertyPath> {
    pub focus_node: String,
    pub result_path: Option<P>,
    pub source_constraint_component: String,
    pub value: Option<String>,
    pub result_severity: String,
    pub source_shape: String,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ValidationReport<P = PropertyPath> {
    pub conforms: bool,
    pub results: Vec<Violation<P>>,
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
    Pattern(pattern::Pattern),
    Pair(Pair, String),
    Closed(BTreeSet<String>),
    Reference(Vec<String>),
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
    property: Option<ShapePath>,
    qualified: Option<Qualified>,
    severity: String,
    constraints: Vec<Constraint>,
}
#[derive(Debug, Clone)]
pub struct Shapes {
    items: BTreeMap<String, Shape>,
    nested: bool,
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
            Test::Pattern(compiled) => compiled.matches(&value, b)?,
            Test::Bound(bound) => {
                // Re-reading a long fractional component for every focus
                // has a cost even though we already own the parsed term.
                if let Term::Literal(l) = bound {
                    b.tick(l.value().len() / 64)?;
                }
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
    fn inspect<P: ReportPath>(
        &self,
        shapes: &Shapes,
        focus: &str,
        data: &Graph<'_>,
        mut results: Option<&mut Vec<Violation<P>>>,
        b: &Budget,
    ) -> Result<bool> {
        b.tick(1)?;
        if self.disabled {
            return Ok(true);
        }
        let mut conforms = true;
        b.charge(96)?;
        let values = if let Some(p) = &self.property {
            p.values(focus, data, b)?
        } else {
            BTreeSet::from([focus])
        };
        // Both bounds use the same set of distinct qualifying value nodes.
        let qualified = match &self.qualified {
            Some(q) => q.count(shapes, &values, data, b)?,
            None => 0,
        };
        for c in &self.constraints {
            b.tick(1)?;
            let mut emit = |value: Option<&str>, unexpected: Option<&str>| -> Result<()> {
                b.charge(
                    400 + self.id.len()
                        + self.severity.len()
                        + c.component.len()
                        + unexpected.map_or(0, str::len)
                        + focus.len()
                        + value.map_or(0, str::len),
                )?;
                // Conformance checks discard the inner report. Keep its
                // full quota cost (also during replay) without cloning it.
                if unexpected.is_none()
                    && let Some(path) = &self.property
                {
                    path.charge_copy(b)?;
                }
                conforms = false;
                let Some(results) = results.as_deref_mut() else {
                    return Ok(());
                };
                let result_path = if let Some(predicate) = unexpected {
                    Some(P::from(PropertyPath {
                        predicate: predicate.into(),
                        inverse: false,
                    }))
                } else if let Some(path) = &self.property {
                    Some(P::project(path)?)
                } else {
                    None
                };
                results.push(Violation {
                    focus_node: focus.into(),
                    source_shape: self.id.clone(),
                    result_path,
                    source_constraint_component: c.component.clone(),
                    value: value.map(String::from),
                    result_severity: self.severity.clone(),
                });
                Ok(())
            };
            if let Test::Closed(allowed) = &c.test {
                // Only node shapes can use this profile. Each unexpected
                // outgoing triple carries its own forward result path.
                if let Some(edges) = data.out.get(focus) {
                    for (&predicate, targets) in edges {
                        b.tick(1)?;
                        if !allowed.contains(predicate) {
                            for &object in targets {
                                b.tick(1)?;
                                emit(Some(object), Some(predicate))?;
                            }
                        }
                    }
                }
                continue;
            }
            let mut issue = |value: Option<&str>| emit(value, None);
            match &c.test {
                Test::Reference(children) => {
                    for &value in &values {
                        b.tick(1)?;
                        let mut passing = 0;
                        // Check all branches: a failure (including a budget
                        // error) must never count as an ordinary violation.
                        for id in children {
                            if shapes.items[id].conforms(shapes, value, data, b)? {
                                passing += 1;
                            }
                        }
                        let valid = match c.field.as_str() {
                            "node" | "and" => passing == children.len(),
                            "not" => passing == 0,
                            "or" => passing != 0,
                            "xone" => passing == 1,
                            _ => return Err(invalid("unknown SHACL shape constraint")),
                        };
                        if !valid {
                            issue(Some(value))?;
                        }
                    }
                }
                Test::Pair(kind, predicate) => {
                    let other = data
                        .out
                        .get(focus)
                        .and_then(|row| row.get(predicate.as_str()));
                    kind.check(&values, other, b, |value| issue(Some(value)))?;
                }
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
                Test::Count(n) if c.field == "qualifiedMinCount" => {
                    if qualified < *n {
                        issue(None)?;
                    }
                }
                Test::Count(n) if c.field == "qualifiedMaxCount" => {
                    if qualified > *n {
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
        // sh:property contributes the child's own reports for each
        // path to a focus, unlike the conformance tests above.
        for id in &self.links {
            b.tick(1)?;
            for &value in &values {
                // A later child can fail even after an ordinary violation.
                conforms &=
                    shapes.items[id].inspect(shapes, value, data, results.as_deref_mut(), b)?;
            }
        }
        Ok(conforms)
    }

    fn conforms(&self, shapes: &Shapes, focus: &str, data: &Graph<'_>, b: &Budget) -> Result<bool> {
        self.inspect::<ShapePath>(shapes, focus, data, None, b)
    }
}
impl Shapes {
    /// Validate once offline with compound paths and shape declarations
    /// inherited via rdfs:subClassOf in the shapes graph. This profile
    /// cannot produce a journal policy or an incremental snapshot.
    pub fn validate_with_paths<'s, 'd>(
        shapes: impl IntoIterator<Item = &'s Fact>,
        data: impl IntoIterator<Item = &'d Fact>,
        budget: &Budget,
    ) -> Result<ValidationReport<ShapePath>> {
        let program = Self::compile_profile(shapes, true, budget)?;
        let g = Graph::new(data, budget)?;
        program.evaluate(&g, None, budget)
    }

    pub fn validate<'a>(
        &self,
        facts: impl IntoIterator<Item = &'a Fact>,
        budget: &Budget,
    ) -> Result<ValidationReport> {
        let g = Graph::new(facts, budget)?;
        self.evaluate(&g, None, budget)
    }
    fn evaluate<P: ReportPath>(
        &self,
        g: &Graph<'_>,
        only: Option<&BTreeSet<&str>>,
        budget: &Budget,
    ) -> Result<ValidationReport<P>> {
        let mut results = vec![];
        for shape in self.items.values().filter(|s| !s.disabled) {
            for focus in g.targets(&shape.targets, budget)? {
                if only.is_some_and(|subset| !subset.contains(focus)) {
                    continue;
                }
                shape.inspect(self, focus, g, Some(&mut results), budget)?;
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
