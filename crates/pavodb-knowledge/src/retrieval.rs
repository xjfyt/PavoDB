//! Atomic publication of a visible-only materialization. An index without its
//! current owner and the matching authenticated view cannot answer a query.
use crate::*;
use pavodb::{BulkNode, Database, Params, SearchIndex, Value, json};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
mod communities;
mod refresh;
mod saved;
#[cfg(test)]
mod tests;
pub use communities::Community;
pub use refresh::{RefreshIndex, RefreshPhase, RefreshStatus, RefreshTiming, SearchScope};
const FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Coverage {
    pub format: u32,
    pub checkpoint: Checkpoint,
    pub view: View,
    pub rules: RuleSet,
    pub lexical: u64,
    pub vector: u64,
    pub reasoning: u64,
    pub communities: u64,
    pub dimension: Option<usize>,
    pub documents: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Search {
    pub query: Option<String>,
    pub vector: Option<Vec<f64>>,
    pub top_k: usize,
    #[serde(default)]
    pub ef: Option<usize>,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub origin: Origin,
    pub revision: u64,
    pub score: f64,
    pub bm25: Option<f64>,
    pub cosine: Option<f64>,
}

struct Projection {
    db: Database,
    documents: BTreeMap<u64, (Origin, u64)>,
    dimension: Option<usize>,
}

pub struct KnowledgeIndex {
    coverage: Coverage,
    projection: Projection,
    search: SearchIndex,
    inference: Inference,
    communities: Vec<Community>,
}

fn stale() -> Error {
    Error::new(
        "stale",
        "snapshot coverage does not match the current stream, principal, times or rules",
    )
}

impl Search {
    fn params(&self, dim: Option<usize>, indexed: bool) -> Result<Params> {
        if !(1..=1000).contains(&self.top_k) {
            return Err(invalid("topK must be 1..1000"));
        }
        let mut args = Params::from_iter([("topK".into(), json!(self.top_k))]);
        if let Some(query) = &self.query {
            if query.trim().is_empty() || query.len() > 16384 {
                return Err(invalid("invalid text query"));
            }
            args.insert("query".into(), json!(query));
        }
        if let Some(q) = &self.vector {
            if q.is_empty()
                || q.len() > 4096
                || dim.is_some_and(|d| d != q.len())
                || q.iter().any(|v| !v.is_finite())
                || q.iter().all(|v| *v == 0.0)
            {
                return Err(invalid(
                    "nonzero finite vector of the indexed dimension required",
                ));
            }
            args.insert("vector".into(), json!(q));
        }
        if let Some(ef) = self.ef {
            if !indexed || self.vector.is_none() {
                return Err(invalid("ef requires indexed vector search"));
            }
            args.insert("ef".into(), json!(ef));
        }
        if !indexed {
            args.insert("fields".into(), json!(["text"]));
        }
        Ok(args)
    }
}

// Only document-local blank terms change when scoped to a revision.
fn projection_fact<'a>(fact: &'a Fact, origin: &Origin, revision: u64) -> Cow<'a, Fact> {
    if fact.subject.starts_with("_:")
        || fact.object.starts_with("_:")
        || fact.graph.as_ref().is_some_and(|g| g.starts_with("_:"))
    {
        Cow::Owned(fact.scoped(origin, revision))
    } else {
        Cow::Borrowed(fact)
    }
}

impl Projection {
    fn new(owner: &Knowledge, view: &View, b: &Budget) -> Result<Self> {
        b.check()?;
        owner.check_view(view, b)?;
        let db = Database::memory();
        let mut session = db.session();
        session.execute(
            "CREATE NODE TABLE Visible(doc INT64 PRIMARY KEY, text STRING, embedding STRING)",
            Params::new(),
        )?;
        let mut documents = vec![];
        let mut nodes = vec![];
        let mut dimension = None;
        for (_, rev, doc) in owner.visible(view) {
            b.tick(1 + doc.assertions.len() + doc.vector.len())?;
            let complete = doc
                .assertions
                .iter()
                .all(|a| a.valid.contains(view.valid_at));
            // Free text and the embedding represent the whole document. A
            // partial-time view can only use the remaining statement terms.
            let mut text = String::new();
            if complete {
                b.charge(doc.text.len())?;
                text.push_str(&doc.text);
            }
            for a in &doc.assertions {
                if !complete && !a.valid.contains(view.valid_at) {
                    continue;
                }
                b.charge(256 + a.fact.size())?;
                text.push('\n');
                projection_fact(&a.fact, &rev.origin, rev.revision).append_nquad(&mut text);
            }
            let embedding = if complete && !doc.vector.is_empty() {
                if dimension.is_some_and(|d| d != doc.vector.len()) {
                    return Err(invalid("mixed dimensions in visible documents"));
                }
                dimension = Some(doc.vector.len());
                b.charge(48 * doc.vector.len())?;
                Value::String(
                    serde_json::to_string(&doc.vector).map_err(|_| invalid("invalid embedding"))?,
                )
            } else {
                Value::Null
            };
            if text.is_empty() && embedding.is_null() {
                continue;
            }
            b.charge(
                640 + rev.origin.dataset.len()
                    + rev.origin.system.len()
                    + rev.origin.document.len(),
            )?;
            documents.push((rev.origin.clone(), rev.revision));
            nodes.push(BulkNode {
                label: "Visible",
                properties: Params::from_iter([
                    ("doc".into(), json!(documents.len())),
                    ("text".into(), Value::String(text)),
                    ("embedding".into(), embedding),
                ]),
            });
        }
        let ids = if nodes.is_empty() {
            vec![]
        } else {
            session.bulk_insert(nodes, [], b)?.nodes
        };
        if ids.len() != documents.len() {
            return Err(invalid("incomplete visible projection"));
        }
        let documents = ids.into_iter().zip(documents).collect();
        b.check()?;
        Ok(Self {
            db,
            documents,
            dimension,
        })
    }
    fn rank(
        &self,
        index: Option<&SearchIndex>,
        request: &Search,
        b: &Budget,
    ) -> Result<Vec<SearchHit>> {
        b.check()?;
        let opts = request.params(self.dimension, index.is_some())?;
        let mut s = self.db.session();
        let answer = if let Some(index) = index {
            s.search_index(index, opts, b)?
        } else {
            let statement = s.prepare("CALL rag.search($options) RETURN *")?;
            s.run_with_budget(
                &statement,
                Params::from_iter([("options".into(), Value::Object(opts))]),
                b,
            )?
        };
        let field = |name: &str| {
            answer
                .columns
                .iter()
                .position(|c| c == name)
                .ok_or_else(|| invalid("search schema changed"))
        };
        let (id, score, lexical, cosine) = (
            field("nodeId")?,
            field("score")?,
            field("bm25")?,
            field("cosine")?,
        );
        let mut hits = vec![];
        for row in answer.rows {
            b.tick(1)?;
            let (origin, revision) = row[id]
                .as_u64()
                .and_then(|key| self.documents.get(&key))
                .ok_or_else(|| invalid("search returned foreign identity"))?;
            b.charge(224 + origin.dataset.len() + origin.system.len() + origin.document.len())?;
            hits.push(SearchHit {
                origin: origin.clone(),
                revision: *revision,
                score: row[score]
                    .as_f64()
                    .ok_or_else(|| invalid("invalid score"))?,
                bm25: row[lexical].as_f64(),
                cosine: row[cosine].as_f64(),
            });
        }
        b.check()?;
        Ok(hits)
    }
}

impl Coverage {
    fn complete(owner: &Knowledge, view: &View, rules: &RuleSet, projection: &Projection) -> Self {
        let seq = owner.head().seq;
        Self {
            format: FORMAT,
            view: view.clone(),
            checkpoint: owner.head().clone(),
            rules: rules.clone(),
            lexical: seq,
            vector: seq,
            reasoning: seq,
            communities: seq,
            dimension: projection.dimension,
            documents: projection.documents.len(),
        }
    }
}

impl Knowledge {
    /// Exact, current-scope fallback. No HNSW, rule or community materialization.
    pub fn search_exact(
        &self,
        view: &View,
        request: &Search,
        b: &Budget,
    ) -> Result<Vec<SearchHit>> {
        Projection::new(self, view, b)?.rank(None, request, b)
    }
    pub fn build_index(&self, view: &View, rules: &RuleSet, b: &Budget) -> Result<KnowledgeIndex> {
        self.materialize(view, rules, None, None, b)
            .map(|(index, _)| index)
    }
    pub fn open_index(
        &self,
        view: &View,
        rules: &RuleSet,
        dir: impl AsRef<Path>,
        b: &Budget,
    ) -> Result<KnowledgeIndex> {
        self.materialize(view, rules, Some(dir.as_ref()), None, b)
            .map(|(index, _)| index)
    }
    fn materialize(
        &self,
        view: &View,
        rules: &RuleSet,
        path: Option<&Path>,
        previous: Option<&Inference>,
        b: &Budget,
    ) -> Result<(KnowledgeIndex, ProofRefresh)> {
        rules.check()?;
        let projection = Projection::new(self, view, b)?;
        let coverage = Coverage::complete(self, view, rules, &projection);
        let s = projection.db.session();
        let search = match path {
            Some(dir) => saved::open(dir, &s, &coverage, b)?,
            None => s.build_search_index("Visible", &["text"], Some("embedding"), b)?,
        };
        let (inference, proof_refresh) = self.infer_graphs(view, rules, previous, b)?;
        let communities = communities::partition(&inference, b)?;
        b.check()?;
        Ok((
            KnowledgeIndex {
                coverage,
                projection,
                search,
                inference,
                communities,
            },
            proof_refresh,
        ))
    }

    /// Verify a separately obtained authoritative high-water mark before
    /// serving a replica. Missing or divergent commits require synchronization.
    pub fn require_head(&self, required: &Checkpoint) -> Result<()> {
        if self.checked_head()? != required {
            return Err(stale());
        }
        Ok(())
    }
    /// The replica's durable head is the last consumed cursor. Each event
    /// commits separately. A retry after a crash starts after that head.
    pub fn catch_up(&mut self, source: &Knowledge, limit: usize, b: &Budget) -> Result<usize> {
        b.check()?;
        let page = source.changes(self.checked_head()?, limit)?;
        for event in page {
            self.replay(event, b)?;
        }
        Ok(page.len())
    }
}

impl KnowledgeIndex {
    pub fn coverage(&self) -> &Coverage {
        &self.coverage
    }
    fn check(&self, owner: &Knowledge, view: &View, rules: &RuleSet) -> Result<()> {
        if owner.checked_head()? != &self.coverage.checkpoint
            || view != &self.coverage.view
            || rules != &self.coverage.rules
        {
            return Err(stale());
        }
        Ok(())
    }
    pub fn search_exact(
        &self,
        owner: &Knowledge,
        view: &View,
        rules: &RuleSet,
        request: &Search,
        b: &Budget,
    ) -> Result<Vec<SearchHit>> {
        self.check(owner, view, rules)?;
        self.projection.rank(None, request, b)
    }
    pub fn search(
        &self,
        owner: &Knowledge,
        view: &View,
        rules: &RuleSet,
        request: &Search,
        b: &Budget,
    ) -> Result<Vec<SearchHit>> {
        self.check(owner, view, rules)?;
        self.projection.rank(Some(&self.search), request, b)
    }
    pub fn inference<'a>(
        &'a self,
        owner: &'a Knowledge,
        view: &View,
        rules: &RuleSet,
    ) -> Result<&'a Inference> {
        self.check(owner, view, rules)?;
        Ok(&self.inference)
    }
    pub fn communities<'a>(
        &'a self,
        owner: &'a Knowledge,
        view: &View,
        rules: &RuleSet,
    ) -> Result<&'a [Community]> {
        self.check(owner, view, rules)?;
        Ok(&self.communities)
    }
    pub fn refresh(
        &mut self,
        owner: &Knowledge,
        view: &View,
        rules: &RuleSet,
        b: &Budget,
    ) -> Result<bool> {
        self.refresh_with_report(owner, view, rules, b)
            .map(|r| r.is_some())
    }

    /// As in [Self::refresh], with proof work for nonempty graphs of the
    /// current view. None means this snapshot was already up to date.
    pub fn refresh_with_report(
        &mut self,
        owner: &Knowledge,
        view: &View,
        rules: &RuleSet,
        b: &Budget,
    ) -> Result<Option<ProofRefresh>> {
        b.check()?;
        if self.check(owner, view, rules).is_ok() {
            return Ok(None);
        }
        let (next, report) = owner.materialize(view, rules, None, Some(&self.inference), b)?;
        *self = next;
        Ok(Some(report))
    }
}
