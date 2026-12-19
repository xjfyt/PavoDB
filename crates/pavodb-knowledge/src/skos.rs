//! Exact SKOS labels and graph-local hierarchy. No entity merging.
use crate::*;
use oxrdf::Term;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const PREFIX: &str = "<http://www.w3.org/2004/02/skos/core#";
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Concept {
    pub schemes: BTreeSet<String>,
    pub preferred: BTreeMap<String, BTreeSet<String>>,
    pub alternative: BTreeMap<String, BTreeSet<String>>,
    pub broader: BTreeSet<String>,
    pub broader_transitive: BTreeSet<String>,
    pub close_matches: BTreeSet<String>,
}
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Vocabulary {
    pub graph: Option<String>,
    pub concepts: BTreeMap<String, Concept>,
    pub schemes: BTreeSet<String>,
    /// Report every conflicting preferred form instead of selecting one.
    pub conflicts: Vec<LabelConflict>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LabelConflict {
    pub concept: String,
    pub language: String,
    pub labels: BTreeSet<String>,
}

impl Knowledge {
    pub fn vocabulary(
        &self,
        view: &View,
        graph: Option<&str>,
        budget: &Budget,
    ) -> Result<Vocabulary> {
        let rdf = self.rdf_export(view, budget)?;
        Vocabulary::from_facts(rdf.facts(), graph, budget)
    }
}
impl Vocabulary {
    pub fn from_facts(
        facts: &BTreeSet<Fact>,
        graph: Option<&str>,
        budget: &Budget,
    ) -> Result<Self> {
        budget.check()?;
        if let Some(g) = graph {
            model::term(g, false)?;
        }
        let mut out = Self {
            graph: graph.map(String::from),
            ..Self::default()
        };
        for f in facts {
            budget.tick(1)?;
            f.check()?;
            if f.graph.as_deref() != graph {
                continue;
            }
            if f.predicate == "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>" {
                budget.charge(512 + f.size())?;
                if f.object == "<http://www.w3.org/2004/02/skos/core#Concept>" {
                    out.concepts.entry(f.subject.clone()).or_default();
                } else if f.object == "<http://www.w3.org/2004/02/skos/core#ConceptScheme>" {
                    out.schemes.insert(f.subject.clone());
                }
                continue;
            }
            let Some(p) = f
                .predicate
                .strip_prefix(PREFIX)
                .and_then(|p| p.strip_suffix('>'))
            else {
                continue;
            };
            budget.charge(512 + f.size() * 3)?;
            match p {
                "prefLabel" | "altLabel" => {
                    let Term::Literal(lit) = model::term(&f.object, true)? else {
                        return Err(invalid("SKOS label must be a literal"));
                    };
                    if lit.language().is_none()
                        && lit.datatype().as_str() != "http://www.w3.org/2001/XMLSchema#string"
                    {
                        return Err(invalid("SKOS label requires a string or language string"));
                    }
                    let c = out.concepts.entry(f.subject.clone()).or_default();
                    let labels = if p == "prefLabel" {
                        &mut c.preferred
                    } else {
                        &mut c.alternative
                    };
                    labels
                        .entry(lit.language().unwrap_or_default().to_ascii_lowercase())
                        .or_default()
                        .insert(lit.value().to_owned());
                }
                "inScheme" | "broader" | "narrower" | "broaderTransitive"
                | "narrowerTransitive" | "closeMatch" => {
                    model::term(&f.object, false)?;
                    let (src, dst) = if matches!(p, "narrower" | "narrowerTransitive") {
                        (&f.object, &f.subject)
                    } else {
                        (&f.subject, &f.object)
                    };
                    let c = out.concepts.entry(src.clone()).or_default();
                    match p {
                        "inScheme" => {
                            c.schemes.insert(dst.clone());
                            out.schemes.insert(dst.clone());
                        }
                        "broaderTransitive" | "narrowerTransitive" => {
                            c.broader_transitive.insert(dst.clone());
                            out.concepts.entry(dst.clone()).or_default();
                        }
                        "closeMatch" => {
                            c.close_matches.insert(dst.clone());
                            out.concepts
                                .entry(dst.clone())
                                .or_default()
                                .close_matches
                                .insert(src.clone());
                        }
                        _ => {
                            c.broader.insert(dst.clone());
                            out.concepts.entry(dst.clone()).or_default();
                        }
                    }
                }
                _ => {}
            }
        }
        for (id, c) in &out.concepts {
            for (language, labels) in &c.preferred {
                budget.tick(1)?;
                if labels.len() > 1 {
                    out.conflicts.push(LabelConflict {
                        concept: id.clone(),
                        language: language.clone(),
                        labels: labels.clone(),
                    });
                }
            }
        }
        Ok(out)
    }
    pub fn lookup(&self, language: &str, label: &str) -> Vec<&str> {
        let lang = language.to_ascii_lowercase();
        self.concepts
            .iter()
            .filter_map(|(key, c)| {
                [&c.preferred, &c.alternative]
                    .into_iter()
                    .any(|labels| labels.get(&lang).is_some_and(|v| v.contains(label)))
                    .then_some(key.as_str())
            })
            .collect()
    }
    /// Non-empty paths only. A cycle may put the start in the returned set.
    pub fn ancestors(&self, start: &str, budget: &Budget) -> Result<BTreeSet<String>> {
        budget.check()?;
        let mut seen = BTreeSet::new();
        let mut todo = vec![start.to_owned()];
        while let Some(node) = todo.pop() {
            budget.tick(1)?;
            if let Some(c) = self.concepts.get(&node) {
                for dest in c.broader.iter().chain(&c.broader_transitive) {
                    budget.tick(1)?;
                    if !seen.contains(dest) {
                        budget.charge(96 + 2 * dest.len())?;
                        seen.insert(dest.clone());
                        todo.push(dest.clone());
                    }
                }
            }
        }
        Ok(seen)
    }
}
