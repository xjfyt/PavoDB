//! The journal is a chain of ordinary PavoDB rows. A successful return from
//! append means that the synchronous storage transaction has completed.
use crate::*;
use pavodb::{Database, Params, Session, json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
mod import;
mod validation;
pub use validation::{Checked, Preview};
mod state;
use state::State;

const META: &str = "CREATE NODE TABLE PavoKnowledgeMeta(stream STRING PRIMARY KEY, format INT64 NOT NULL, lastSeq INT64 NOT NULL, digest STRING NOT NULL)";
const LOG: &str = "CREATE NODE TABLE PavoKnowledgeCommit(seq INT64 PRIMARY KEY, event STRING NOT NULL, body STRING NOT NULL, digest STRING NOT NULL, UNIQUE(event))";
const FORMAT: i64 = 1;
const MAX_BODY: usize = 3 * 1024 * 1024;
fn data_error() -> Error {
    Error::new(
        "storage",
        "inconsistent knowledge journal or unsupported format",
    )
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub stream: String,
    pub seq: u64,
    pub digest: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub checkpoint: Checkpoint,
    pub batch: Batch,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub checkpoint: Checkpoint,
    pub written: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation: Option<Checked>,
}

/// An exclusive owner. Never share its journal file or event feed with end users.
pub struct Knowledge {
    db: Database,
    initial: Checkpoint,
    commits: Vec<Commit>,
    positions: BTreeMap<String, usize>,
    state: State,
}

fn genesis(stream: &str) -> Result<Checkpoint> {
    name(stream)?;
    let digest = Sha256::digest(format!("pavodb-knowledge-v1\0{stream}").as_bytes());
    Ok(Checkpoint {
        stream: stream.to_owned(),
        seq: 0,
        digest: format!("{digest:x}"),
    })
}
fn body(batch: &Batch) -> Result<String> {
    let text = serde_json::to_string(batch).map_err(|_| invalid("invalid batch"))?;
    if text.len() > MAX_BODY {
        return Err(invalid("batch exceeds 3 MiB"));
    }
    Ok(text)
}
fn next(prior: &Checkpoint, text: &str) -> Result<Checkpoint> {
    let seq = prior
        .seq
        .checked_add(1)
        .filter(|v| *v <= i64::MAX as u64)
        .ok_or_else(data_error)?;
    let hash = Sha256::new()
        .chain_update(prior.digest.as_bytes())
        .chain_update(seq.to_be_bytes())
        .chain_update(text.as_bytes())
        .finalize();
    Ok(Checkpoint {
        stream: prior.stream.clone(),
        seq,
        digest: format!("{hash:x}"),
    })
}
fn params<const N: usize>(args: [(&str, pavodb::Value); N]) -> Params {
    args.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

impl Knowledge {
    pub fn memory(stream: &str) -> Result<Self> {
        Self::create(Database::memory(), genesis(stream)?)
    }
    pub fn create_new(path: impl AsRef<Path>, stream: &str) -> Result<Self> {
        let start = genesis(stream)?;
        Self::create(Database::create_new(path)?, start)
    }
    fn create(db: Database, start: Checkpoint) -> Result<Self> {
        let mut s = db.session();
        s.begin(false)?;
        s.execute(META, Params::new())?;
        s.execute(LOG, Params::new())?;
        s.execute(
            "CREATE (:PavoKnowledgeMeta {stream:$stream,format:$version,lastSeq:0,digest:$digest})",
            params([
                ("stream", json!(start.stream)),
                ("version", json!(FORMAT)),
                ("digest", json!(start.digest)),
            ]),
        )?;
        s.commit()?;
        Ok(Self::empty(db, start))
    }
    fn empty(db: Database, initial: Checkpoint) -> Self {
        Self {
            db,
            initial,
            commits: Vec::new(),
            positions: BTreeMap::new(),
            state: State::default(),
        }
    }
    pub fn open_existing(path: impl AsRef<Path>, budget: &Budget) -> Result<Self> {
        budget.check()?;
        Self::load(Database::open_existing(path)?, budget)
    }
    /// Open the existing journal with an explicit v2 logical capacity policy.
    pub fn open_existing_with_options(
        path: impl AsRef<Path>,
        options: pavodb::StoreOptions,
        budget: &Budget,
    ) -> Result<Self> {
        budget.check()?;
        Self::load(Database::open_existing_with_options(path, options)?, budget)
    }
    pub fn open_read_only(path: impl AsRef<Path>, budget: &Budget) -> Result<Self> {
        budget.check()?;
        Self::load(Database::open_read_only(path)?, budget)
    }
    fn load(db: Database, budget: &Budget) -> Result<Self> {
        let mut s = db.session();
        s.begin(true)?;
        let result = s.execute("CALL show_tables() RETURN *", Params::new())?;
        let labels: Vec<_> = result
            .rows
            .iter()
            .map(|r| r[1].as_str().unwrap_or_default())
            .collect();
        if labels != ["PavoKnowledgeCommit", "PavoKnowledgeMeta"] {
            return Err(data_error());
        }
        let expected = Database::memory();
        let mut template = expected.session();
        template.execute(META, Params::new())?;
        template.execute(LOG, Params::new())?;
        for label in &labels {
            for inspect in [
                "CALL table_info($name) RETURN *",
                "CALL show_constraints($name) RETURN *",
            ] {
                let args = params([("name", json!(label))]);
                if s.execute(inspect, args.clone())? != template.execute(inspect, args)? {
                    return Err(data_error());
                }
            }
        }
        let meta = s.execute(
            "MATCH (m:PavoKnowledgeMeta) RETURN m.stream,m.format,m.lastSeq,m.digest",
            Params::new(),
        )?;
        let [meta] = meta.rows.as_slice() else {
            return Err(data_error());
        };
        if meta[1] != FORMAT {
            return Err(data_error());
        }
        let mut owner = Self::empty(db, genesis(meta[0].as_str().ok_or_else(data_error)?)?);
        let count = Self::count(&mut s)?;
        let query =
            s.prepare("MATCH (b:PavoKnowledgeCommit {seq:$seq}) RETURN b.event,b.body,b.digest")?;
        for seq in 1..=count {
            budget.tick(1)?;
            let rows = s
                .run_with_budget(&query, params([("seq", json!(seq))]), budget)?
                .rows;
            let [row] = rows.as_slice() else {
                return Err(data_error());
            };
            let text = row[1]
                .as_str()
                .filter(|s| s.len() <= MAX_BODY)
                .ok_or_else(data_error)?;
            budget.charge(text.len())?;
            let batch: Batch = serde_json::from_str(text).map_err(|_| data_error())?;
            let checkpoint = next(owner.head(), text)?;
            if row[0] != batch.id
                || row[2] != checkpoint.digest
                || owner.positions.contains_key(&batch.id)
                || body(&batch)? != text
            {
                return Err(data_error());
            }
            let staging = std::mem::take(&mut owner.state);
            let state = owner
                .stage(staging, &batch, budget)?
                .ok_or_else(data_error)?;
            if !state.accepted() {
                return Err(data_error());
            }
            owner.install(Commit { checkpoint, batch }, state);
        }
        if meta[2] != count || meta[3] != owner.head().digest {
            return Err(data_error());
        }
        s.commit()?;
        budget.check()?;
        Ok(owner)
    }
    fn count(s: &mut Session) -> Result<u64> {
        let count = s.execute(
            "MATCH (b:PavoKnowledgeCommit) RETURN count(*) AS n",
            Params::new(),
        )?;
        count.rows[0][0].as_u64().ok_or_else(data_error)
    }
    fn install(&mut self, commit: Commit, state: State) {
        self.positions
            .insert(commit.batch.id.clone(), self.commits.len());
        self.commits.push(commit);
        self.state = state;
    }
    /// Last acknowledged in-memory position only. To authorize a replica or
    /// read after a write error, use checked_head instead.
    pub fn head(&self) -> &Checkpoint {
        self.commits.last().map_or(&self.initial, |c| &c.checkpoint)
    }
    /// Verify that the storage owner can still pin a committed snapshot.
    /// A failed synchronous commit may already have persisted a revocation.
    /// In that case the store is sealed until a full reopen and journal replay.
    pub fn checked_head(&self) -> Result<&Checkpoint> {
        self.db.session().begin(true)?;
        Ok(self.head())
    }
    pub fn origin_cursor(&self) -> &Checkpoint {
        &self.initial
    }
    fn verify(&self, cursor: &Checkpoint) -> Result<usize> {
        let offset = usize::try_from(cursor.seq).map_err(|_| invalid("bad cursor"))?;
        if offset > self.commits.len()
            || cursor
                != if offset == 0 {
                    &self.initial
                } else {
                    &self.commits[offset - 1].checkpoint
                }
        {
            return Err(Error::new(
                "gap",
                "foreign or stale cursor; rebase from a verified snapshot",
            ));
        }
        Ok(offset)
    }
    /// Trusted replication only. The cursor denotes the last *consumed* commit.
    pub fn changes(&self, after: &Checkpoint, limit: usize) -> Result<&[Commit]> {
        if !(1..=4096).contains(&limit) {
            return Err(invalid("change page must be 1..4096"));
        }
        self.checked_head()?;
        let pos = self.verify(after)?;
        Ok(&self.commits[pos..self.commits.len().min(pos.saturating_add(limit))])
    }
    pub fn replay(&mut self, change: &Commit, budget: &Budget) -> Result<Receipt> {
        budget.check()?;
        if change.checkpoint.seq <= self.checked_head()?.seq {
            let pos = self.verify(&change.checkpoint)?;
            if pos == 0 || body(&self.commits[pos - 1].batch)? != body(&change.batch)? {
                return Err(invalid("conflicting duplicate event"));
            }
            return Ok(Receipt {
                checkpoint: change.checkpoint.clone(),
                written: false,
                validation: None,
            });
        }
        if next(self.head(), &body(&change.batch)?)? != change.checkpoint {
            return Err(Error::new("gap", "missing, reordered or altered change"));
        }
        let receipt = self.append_verified(change.batch.clone(), budget)?;
        if !receipt.written || receipt.checkpoint != change.checkpoint {
            return Err(invalid("replayed event has no effect"));
        }
        Ok(receipt)
    }
    pub fn append(&mut self, batch: Batch, budget: &Budget) -> Result<Receipt> {
        self.checked_head()?;
        if batch.id.starts_with(import::PREFIX) && !self.positions.contains_key(&batch.id) {
            return Err(invalid("reserved import event ID"));
        }
        self.append_verified(batch, budget)
    }
    fn append_verified(&mut self, batch: Batch, budget: &Budget) -> Result<Receipt> {
        budget.check()?;
        let text = body(&batch)?;
        budget.charge(text.len())?;
        if let Some(&i) = self.positions.get(&batch.id) {
            if body(&self.commits[i].batch)? != text {
                return Err(invalid("event id reused with different content"));
            }
            return Ok(Receipt {
                checkpoint: self.commits[i].checkpoint.clone(),
                written: false,
                validation: None,
            });
        }
        let Some(state) = self.prepare(&batch, budget)? else {
            return Ok(Receipt {
                checkpoint: self.head().clone(),
                written: false,
                validation: None,
            });
        };
        if !state.accepted() {
            return Err(Error::new(
                "validation",
                "batch failed enforced shapes; use preview for details",
            ));
        }
        self.publish(batch, text, state, budget)
    }
    fn publish(
        &mut self,
        batch: Batch,
        text: String,
        state: State,
        budget: &Budget,
    ) -> Result<Receipt> {
        let validation = state.outcome(budget)?;
        let checkpoint = next(self.head(), &text)?;
        let mut s = self.db.session();
        s.begin(false)?;
        let insert = s.prepare(
            "CREATE (:PavoKnowledgeCommit {seq:$seq,event:$event,body:$body,digest:$digest})",
        )?;
        s.run_with_budget(
            &insert,
            params([
                ("seq", json!(checkpoint.seq)),
                ("event", json!(batch.id)),
                ("body", json!(text)),
                ("digest", json!(checkpoint.digest)),
            ]),
            budget,
        )?;
        let update=s.prepare("MATCH (m:PavoKnowledgeMeta {stream:$stream}) SET m.lastSeq=$seq, m.digest=$digest RETURN m.lastSeq")?;
        let confirmation = s.run_with_budget(
            &update,
            params([
                ("stream", json!(checkpoint.stream)),
                ("seq", json!(checkpoint.seq)),
                ("digest", json!(checkpoint.digest)),
            ]),
            budget,
        )?;
        if confirmation.rows != [vec![json!(checkpoint.seq)]] {
            return Err(data_error());
        }
        budget.check()?;
        s.commit()?;
        self.install(
            Commit {
                checkpoint: checkpoint.clone(),
                batch,
            },
            state,
        );
        Ok(Receipt {
            checkpoint,
            written: true,
            validation,
        })
    }
    pub fn copy_to(&self, directory: impl AsRef<Path>) -> Result<PathBuf> {
        self.db.copy_to(directory)
    }
    /// Resolve the aliases that were effective at the given observation time.
    pub fn resolve(&self, key: &SourceKey, known_at: i64) -> Option<&Identity> {
        self.checked_head().ok()?;
        let mut seen = BTreeSet::new();
        for c in self
            .commits
            .iter()
            .rev()
            .filter(|c| c.batch.recorded_at <= known_at)
        {
            for e in &c.batch.identities {
                if seen.insert(&e.id) && e.aliases.contains(key) {
                    return Some(e);
                }
            }
        }
        None
    }
    pub(crate) fn visible<'a>(
        &'a self,
        view: &'a View,
    ) -> impl Iterator<Item = (&'a Batch, &'a Revision, &'a Document)> {
        self.state
            .history
            .iter()
            .filter_map(move |(origin, positions)| {
                if !self.state.access.get(origin).is_some_and(|&(p, j)| {
                    self.commits[p].batch.access[j]
                        .audience
                        .allows(&view.principal)
                }) {
                    return None;
                }
                let i = positions
                    .partition_point(|&(n, _)| self.commits[n].batch.recorded_at <= view.known_at);
                let &(n, j) = positions.get(i.checked_sub(1)?)?;
                let batch = &self.commits[n].batch;
                let revision = &batch.revisions[j];
                Some((batch, revision, revision.body.as_ref()?))
            })
    }
    pub(crate) fn check_view(&self, view: &View, budget: &Budget) -> Result<()> {
        self.checked_head()?;
        name(&view.principal)?;
        budget.tick(self.state.history.len())
    }
    pub fn evidence(&self, view: &View, budget: &Budget) -> Result<Vec<Evidence>> {
        self.check_view(view, budget)?;
        let mut rows = Vec::new();
        for (batch, rev, doc) in self.visible(view) {
            for a in &doc.assertions {
                budget.tick(1)?;
                if a.valid.contains(view.valid_at) {
                    budget.charge(
                        256 + batch.id.len()
                            + rev.origin.dataset.len()
                            + rev.origin.system.len()
                            + rev.origin.document.len()
                            + a.bytes(),
                    )?;
                    rows.push(Evidence {
                        origin: rev.origin.clone(),
                        revision: rev.revision,
                        batch: batch.id.clone(),
                        recorded_at: batch.recorded_at,
                        assertion: a.clone(),
                    });
                }
            }
        }
        budget.check()?;
        Ok(rows)
    }
}
