//! Owner-driven, fail-closed refresh of one isolated cache slot.
use super::*;
use pavodb::IndexBuildTiming;
use std::time::{Duration, Instant};

/// The embedding application supplies the authenticated principal, the two
/// times and the model revision used for this stream. Equal dimensions do
/// not imply that two vector spaces can be searched together.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchScope {
    pub view: View,
    pub rules: RuleSet,
    pub model: String,
}

/// Next unit of work. Only Ready exposes any part of the materialization.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RefreshPhase {
    Unknown,
    Replay,
    Project,
    Search,
    Infer,
    Communities,
    Ready,
}

/// For the trusted owner. Do not expose the stream or replica metadata to
/// end users. Lag counts *commits*, not documents or wall-clock time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshStatus {
    pub phase: RefreshPhase,
    pub ready: bool,
    pub scope: SearchScope,
    pub authoritative: Option<Checkpoint>,
    pub replica: Option<Checkpoint>,
    pub replica_lag: Option<u64>,
    pub projected_documents: Option<usize>,
    pub coverage: Option<Coverage>,
}

/// Wall clock for one successful call. The phase is the work just performed,
/// not the next phase in [RefreshStatus]. Nested times are part of `elapsed`;
/// e.g. `search.hnsw` must not be added to `elapsed` a second time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefreshTiming {
    pub phase: RefreshPhase,
    pub elapsed: Duration,
    /// Present only while building the text and vector index.
    pub search: Option<IndexBuildTiming>,
    /// Both present only for the final partition and atomic publication step.
    pub communities: Option<Duration>,
    pub publish: Option<Duration>,
}

struct Building {
    projection: Projection,
    search: Option<SearchIndex>,
    inference: Option<Inference>,
}

/// Holds one immutable scope. A new authoritative commit evicts the entire
/// slot immediately, even if the next work unit is cancelled or fails.
/// After restart build from a freshly obtained trusted source and the
/// replica's durable cursor. There is no persisted "current" flag.
pub struct RefreshIndex {
    scope: SearchScope,
    observed: Checkpoint,
    building: Option<Building>,
    published: Option<KnowledgeIndex>,
}

impl RefreshIndex {
    pub fn new(source: &Knowledge, scope: SearchScope) -> Result<Self> {
        name(&scope.view.principal)?;
        name(&scope.model)?;
        scope.rules.check()?;
        Ok(Self {
            scope,
            observed: source.checked_head()?.clone(),
            building: None,
            published: None,
        })
    }

    fn observe(&mut self, source: &Knowledge) -> Result<()> {
        if self.observed != *source.checked_head()? {
            // Never move backward or accept a longer, divergent stream.
            source.changes(&self.observed, 1)?;
            self.observed = source.head().clone();
            self.building = None;
            self.published = None;
        }
        Ok(())
    }

    /// Without an authoritative source, even the last published coverage
    /// cannot be presented as current. A replica must match a source prefix.
    pub fn status(
        &mut self,
        source: Option<&Knowledge>,
        replica: Option<&Knowledge>,
    ) -> Result<RefreshStatus> {
        // A sealed replica can fail its health check. Remember a verified
        // advance (including a revocation) even when that check fails.
        if let Some(source) = source {
            self.observe(source)?;
        }
        if let Some(r) = replica {
            r.checked_head()?;
        }
        let phase = if let Some(source) = source {
            if let Some(replica) = replica {
                source.changes(replica.head(), 1)?;
            }
            if replica.is_some_and(|r| r.head() != source.head()) {
                RefreshPhase::Replay
            } else if self.published.is_some() {
                RefreshPhase::Ready
            } else {
                match &self.building {
                    None => RefreshPhase::Project,
                    Some(part) if part.search.is_none() => RefreshPhase::Search,
                    Some(part) if part.inference.is_none() => RefreshPhase::Infer,
                    Some(_) => RefreshPhase::Communities,
                }
            }
        } else {
            RefreshPhase::Unknown
        };
        let ready = phase == RefreshPhase::Ready;
        let coverage = self
            .published
            .as_ref()
            .filter(|_| ready)
            .map(|i| i.coverage.clone());
        let projected_documents = match phase {
            RefreshPhase::Unknown | RefreshPhase::Replay => None,
            RefreshPhase::Ready => coverage.as_ref().map(|c| c.documents),
            _ => self.building.as_ref().map(|p| p.projection.documents.len()),
        };
        Ok(RefreshStatus {
            phase,
            ready,
            scope: self.scope.clone(),
            authoritative: source.map(|s| s.head().clone()),
            replica: replica.map(|r| r.head().clone()),
            replica_lag: source
                .zip(replica)
                .map(|(s, r)| s.head().seq - r.head().seq),
            projected_documents,
            coverage,
        })
    }

    /// Perform one replay page or one budgeted build phase. With no replica,
    /// build directly from the authority. A failed phase can be retried with
    /// a fresh budget. Replay may have durably applied a prefix of the page.
    pub fn advance(
        &mut self,
        source: &Knowledge,
        replica: Option<&mut Knowledge>,
        limit: usize,
        b: &Budget,
    ) -> Result<RefreshStatus> {
        self.advance_one(source, replica, limit, b, None)
    }

    /// Measure the same work as [Self::advance], including cursor and scope
    /// checks. No second execution or partial timing is returned on failure.
    pub fn advance_with_timing(
        &mut self,
        source: &Knowledge,
        replica: Option<&mut Knowledge>,
        limit: usize,
        b: &Budget,
    ) -> Result<(RefreshStatus, RefreshTiming)> {
        let start = Instant::now();
        let mut timing = RefreshTiming {
            phase: RefreshPhase::Unknown,
            elapsed: Duration::ZERO,
            search: None,
            communities: None,
            publish: None,
        };
        let status = self.advance_one(source, replica, limit, b, Some(&mut timing))?;
        timing.elapsed = start.elapsed();
        Ok((status, timing))
    }

    fn advance_one(
        &mut self,
        source: &Knowledge,
        replica: Option<&mut Knowledge>,
        limit: usize,
        b: &Budget,
        mut timing: Option<&mut RefreshTiming>,
    ) -> Result<RefreshStatus> {
        let current = self.status(Some(source), replica.as_deref())?;
        b.check()?;
        if !(1..=4096).contains(&limit) {
            return Err(invalid("change page must be 1..4096"));
        }
        if let Some(t) = timing.as_mut() {
            t.phase = current.phase;
        }
        if current.ready {
            return Ok(current);
        }
        if let Some(replica) = replica {
            if current.phase == RefreshPhase::Replay {
                replica.catch_up(source, limit, b)?;
            } else {
                self.build_one(replica, b, timing)?;
            }
            self.status(Some(source), Some(replica))
        } else {
            self.build_one(source, b, timing)?;
            self.status(Some(source), None)
        }
    }

    fn build_one(
        &mut self,
        owner: &Knowledge,
        b: &Budget,
        timing: Option<&mut RefreshTiming>,
    ) -> Result<()> {
        let SearchScope { view, rules, .. } = &self.scope;
        let Some(part) = &mut self.building else {
            self.building = Some(Building {
                projection: Projection::new(owner, view, b)?,
                search: None,
                inference: None,
            });
            return Ok(());
        };
        if part.search.is_none() {
            let session = part.projection.db.session();
            part.search = Some(if let Some(t) = timing {
                let (index, detail) = session.build_search_index_with_timing(
                    "Visible",
                    &["text"],
                    Some("embedding"),
                    b,
                )?;
                t.search = Some(detail);
                index
            } else {
                session.build_search_index("Visible", &["text"], Some("embedding"), b)?
            });
        } else if let Some(inference) = &part.inference {
            let start = timing.as_ref().map(|_| Instant::now());
            let communities = communities::partition(inference, b)?;
            let partitioned = start.map(|_| Instant::now());
            let coverage = Coverage::complete(owner, view, rules, &part.projection);
            b.check()?;
            let complete = self.building.take().expect("all stages complete");
            self.published = Some(KnowledgeIndex {
                coverage,
                communities,
                projection: complete.projection,
                inference: complete.inference.expect("inference complete"),
                search: complete.search.expect("search complete"),
            });
            if let (Some(t), Some(start), Some(partitioned)) = (timing, start, partitioned) {
                t.communities = Some(partitioned.duration_since(start));
                t.publish = Some(partitioned.elapsed());
            }
        } else {
            part.inference = Some(owner.infer(view, rules, b)?);
        }
        Ok(())
    }

    fn current(&mut self, source: &Knowledge, scope: &SearchScope) -> Result<&KnowledgeIndex> {
        self.observe(source)?;
        if &self.scope != scope {
            return Err(stale());
        }
        self.published.as_ref().ok_or_else(stale)
    }

    /// No unchecked fallback to an old authority, scope or pending index.
    pub fn search(
        &mut self,
        source: &Knowledge,
        scope: &SearchScope,
        request: &Search,
        b: &Budget,
    ) -> Result<Vec<SearchHit>> {
        self.current(source, scope)?
            .search(source, &scope.view, &scope.rules, request, b)
    }

    /// Exact scan of the published, visible-only projection. Reject stale
    /// scopes, in-flight refreshes and indexed-only options such as `ef`.
    pub fn search_exact(
        &mut self,
        source: &Knowledge,
        scope: &SearchScope,
        request: &Search,
        b: &Budget,
    ) -> Result<Vec<SearchHit>> {
        self.current(source, scope)?
            .search_exact(source, &scope.view, &scope.rules, request, b)
    }

    pub fn inference<'a>(
        &'a mut self,
        source: &'a Knowledge,
        scope: &SearchScope,
    ) -> Result<&'a Inference> {
        self.current(source, scope)?
            .inference(source, &scope.view, &scope.rules)
    }

    pub fn communities<'a>(
        &'a mut self,
        source: &'a Knowledge,
        scope: &SearchScope,
    ) -> Result<&'a [Community]> {
        self.current(source, scope)?
            .communities(source, &scope.view, &scope.rules)
    }
}
