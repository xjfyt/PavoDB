//! Offline RDF 1.1 adapters. Blank terms are first numbered by encounter
//! within one parse, then scoped by the source and revision at read time.
use crate::*;
use oxrdf::{GraphName, Quad};
use oxttl::{NQuadsParser, NTriplesParser, TurtleParser, TurtleSyntaxError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    #[serde(rename = "nt")]
    NTriples,
    #[serde(rename = "nq")]
    NQuads,
    #[serde(rename = "ttl")]
    Turtle,
}

impl Document {
    /// Parse one UTF-8 source in isolation. No URI is dereferenced.
    pub fn parse_rdf(
        format: Format,
        input: &[u8],
        base: Option<&str>,
        budget: &Budget,
    ) -> Result<Self> {
        budget.check()?;
        if input.len() > 4 * 1024 * 1024 {
            return Err(invalid("RDF input exceeds 4 MiB"));
        }
        budget.charge(input.len())?;
        if format != Format::Turtle && base.is_some() {
            return Err(invalid("only Turtle accepts a base IRI"));
        }
        let mut blanks = BTreeMap::new();
        let mut rename = |raw: String| -> String {
            if !raw.starts_with("_:") {
                return raw;
            }
            let n = blanks.len();
            blanks
                .entry(raw)
                .or_insert_with(|| format!("_:b{n}"))
                .clone()
        };
        let mut unique = BTreeSet::new();
        let mut receive = |result: std::result::Result<Quad, TurtleSyntaxError>| -> Result<()> {
            budget.tick(1)?;
            let q = result.map_err(|e| Error::new("rdf", e.to_string()))?;
            let record = Fact {
                subject: rename(q.subject.to_string()),
                predicate: q.predicate.to_string(),
                object: rename(q.object.to_string()),
                graph: match q.graph_name {
                    GraphName::DefaultGraph => None,
                    g => Some(rename(g.to_string())),
                },
            };
            budget.charge(record.size() + 256)?;
            unique.insert(record);
            if unique.len() > 50_000 {
                return Err(invalid("RDF document exceeds 50000 facts"));
            }
            Ok(())
        };
        match format {
            Format::NTriples => {
                for item in NTriplesParser::new().for_slice(input) {
                    receive(item.map(|t| t.in_graph(GraphName::DefaultGraph)))?;
                }
            }
            Format::NQuads => {
                for item in NQuadsParser::new().for_slice(input) {
                    receive(item)?;
                }
            }
            Format::Turtle => {
                let mut parser = TurtleParser::new();
                if let Some(base) = base {
                    parser = parser
                        .with_base_iri(base)
                        .map_err(|_| invalid("invalid Turtle base IRI"))?;
                }
                for item in parser.for_slice(input) {
                    receive(item.map(|t| t.in_graph(GraphName::DefaultGraph)))?;
                }
            }
        }
        let assertions = unique
            .into_iter()
            .enumerate()
            .map(|(i, fact)| Assertion {
                id: format!("q{i}"),
                fact,
                locator: format!("sorted-quad:{i}"),
                qualifiers: BTreeMap::new(),
                valid: Interval::default(),
            })
            .collect();
        budget.check()?;
        Ok(Self {
            assertions,
            ..Self::default()
        })
    }
}

impl Fact {
    pub(crate) fn size(&self) -> usize {
        144 + self.subject.len()
            + self.predicate.len()
            + self.object.len()
            + self.graph.as_ref().map_or(0, String::len)
    }
    /// Produce the N-Quads spelling, using one separating space and trailing dot.
    pub fn nquad(&self) -> String {
        let mut out = String::new();
        self.append_nquad(&mut out);
        out
    }

    pub(crate) fn append_nquad(&self, out: &mut String) {
        out.reserve(
            self.subject.len()
                + self.predicate.len()
                + self.object.len()
                + self.graph.as_ref().map_or(0, |g| g.len() + 1)
                + 5,
        );
        out.push_str(&self.subject);
        out.push(' ');
        out.push_str(&self.predicate);
        out.push(' ');
        out.push_str(&self.object);
        if let Some(g) = &self.graph {
            out.push(' ');
            out.push_str(g);
        }
        out.push_str(" .\n");
    }
}

impl Evidence {
    pub fn scoped_fact(&self) -> Fact {
        self.assertion.fact.scoped(&self.origin, self.revision)
    }
}
impl Fact {
    pub(crate) fn scoped(&self, origin: &Origin, revision: u64) -> Fact {
        let mut f = self.clone();
        let mut prefix = None;
        for term in [&mut f.subject, &mut f.object]
            .into_iter()
            .chain(f.graph.iter_mut())
        {
            if let Some(id) = term.strip_prefix("_:") {
                let prefix = prefix.get_or_insert_with(|| {
                    let mut h = Sha256::new();
                    for name in [&origin.dataset, &origin.system, &origin.document] {
                        h.update((name.len() as u64).to_be_bytes());
                        h.update(name.as_bytes());
                    }
                    h.update(revision.to_be_bytes());
                    format!("_:p{:x}_", h.finalize())
                });
                *term = format!("{prefix}{id}");
            }
        }
        f
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReport {
    pub statements: usize,
    pub unique_quads: usize,
    pub collapsed_parallel: usize,
    pub named_graphs: usize,
    pub sources: usize,
    pub qualified_or_temporal: usize,
    pub documents_with_text_or_vectors: usize,
}

/// RDF set semantics cannot encode a journal's ACLs, versions or evidence multiplicity.
pub struct RdfExport {
    facts: BTreeSet<Fact>,
    report: ExportReport,
}
impl RdfExport {
    pub fn report(&self) -> &ExportReport {
        &self.report
    }
    pub fn facts(&self) -> &BTreeSet<Fact> {
        &self.facts
    }
    /// Turtle output uses its N-Triples subset. Named graphs can never be
    /// implicitly flattened. Persist changes() to retain the complete journal.
    pub fn render(
        &self,
        format: Format,
        accept_projection: bool,
        budget: &Budget,
    ) -> Result<String> {
        budget.check()?;
        if self.report.named_graphs > 0 && format != Format::NQuads {
            return Err(invalid("named graph requires N-Quads"));
        }
        if self.report.sources != 0 && !accept_projection {
            return Err(invalid("review RDF projection report before export"));
        }
        let mut out = String::new();
        for f in &self.facts {
            budget.tick(1)?;
            budget.charge(f.size())?;
            out.push_str(&f.nquad());
        }
        budget.check()?;
        Ok(out)
    }
}
impl Knowledge {
    pub fn rdf_export(&self, view: &View, budget: &Budget) -> Result<RdfExport> {
        let evidence = self.evidence(view, budget)?;
        let mut graphs = BTreeSet::new();
        let mut facts = BTreeSet::new();
        let mut qualified = 0;
        let mut documents = 0;
        let mut extra = 0;
        for (_, _, doc) in self.visible(view) {
            documents += 1;
            if !doc.text.is_empty() || !doc.vector.is_empty() {
                extra += 1;
            }
        }
        for row in &evidence {
            budget.tick(1)?;
            budget.charge(320 + row.assertion.fact.size())?;
            if row.assertion.valid != Interval::default() || !row.assertion.qualifiers.is_empty() {
                qualified += 1;
            }
            let f = row.scoped_fact();
            if let Some(g) = &f.graph {
                graphs.insert(g.clone());
            }
            facts.insert(f);
        }
        let report = ExportReport {
            statements: evidence.len(),
            unique_quads: facts.len(),
            collapsed_parallel: evidence.len() - facts.len(),
            named_graphs: graphs.len(),
            sources: documents,
            qualified_or_temporal: qualified,
            documents_with_text_or_vectors: extra,
        };
        Ok(RdfExport { facts, report })
    }
}
