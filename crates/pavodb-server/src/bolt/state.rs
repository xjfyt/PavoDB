//! One serial state machine per connection. All statements, including
//! auto-commit RUNs, use an explicit PavoDB transaction until fully consumed.
use super::{
    pack,
    policy::{Grant, Policy},
};
use pavodb::{Budget, Database, Params, Session, Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
mod message;
use Fault::*;
use message::{Fault, Request, Result, success};

pub(super) struct Host {
    pub db: Database,
    pub policy: Policy,
    pub path: PathBuf,
    /// Even a change to a non-output field may withdraw row access. Discard
    /// every scoped cursor and snapshot across a committed write.
    /// Readers share the fence so their non-blocking writes never displace
    /// one another. Only a publication requires exclusive access.
    pub generation: Arc<RwLock<u64>>,
    /// Wake idle and busy readers. The lock above remains the publication
    /// fence for responses, including writes already queued by the runtime.
    pub published: tokio::sync::watch::Sender<()>,
}

impl Host {
    fn current(&self) -> Result<()> {
        if self.policy.current(&self.path) {
            Ok(())
        } else {
            Err(Revoked)
        }
    }
    fn generation(&self) -> Result<u64> {
        self.generation.read().map(|g| *g).map_err(|_| Storage)
    }
}

#[derive(Clone)]
pub(super) struct Limit {
    pub budget: Budget,
    pub deadline: Instant,
}

impl Limit {
    fn check(&self) -> Result<()> {
        if Instant::now() >= self.deadline {
            self.budget.cancel();
        }
        self.budget.check().map_err(|_| Timeout)
    }
}

struct Cursor {
    write: bool,
    frames: VecDeque<Vec<u8>>,
}

struct Tx {
    session: Session,
    explicit: bool,
    writable: bool,
    dirty: bool,
    limit: Limit,
    output_left: usize,
    statements: usize,
    last: i64,
    cursors: BTreeMap<i64, Cursor>,
    generation: Option<u64>,
}

impl Tx {
    fn begin(
        host: &Host,
        grant: &Grant,
        extra: &Params,
        limit: Limit,
        explicit: bool,
        write: bool,
    ) -> Result<Self> {
        let mut writable = grant.write && (explicit || write);
        for (key, value) in extra {
            match key.as_str() {
                "db" if value == &host.policy.database => (),
                "db" | "imp_user" => return Err(Forbidden),
                "mode" if value == "r" => writable = false,
                "mode" if value == "w" => (),
                "tx_metadata" if value.is_object() => (),
                "tx_timeout" if value.as_i64().is_some_and(|v| v >= 0) => (),
                "bookmarks" if value.as_array().is_some_and(Vec::is_empty) => (),
                "bookmarks" => return Err(Bookmark),
                _ => return Err(Invalid),
            }
        }
        let mut session = host.db.session();
        let generation = if let Some(tables) = &grant.scope {
            let generation = host.generation()?;
            session.begin_projected(tables, &limit.budget)?;
            Some(generation)
        } else {
            session.begin(!writable)?;
            None
        };
        Ok(Self {
            session,
            explicit,
            writable,
            dirty: false,
            limit,
            generation,
            output_left: grant.output,
            statements: 0,
            last: -1,
            cursors: BTreeMap::new(),
        })
    }

    fn check(&self, host: &Host) -> Result<()> {
        if let Some(generation) = self.generation
            && host.generation()? != generation
        {
            return Err(Revoked);
        }
        self.limit.check()
    }

    fn run(
        &mut self,
        grant: &Grant,
        plan: &pavodb::Prepared,
        params: Params,
        next_qid: &mut i64,
    ) -> Result<Vec<u8>> {
        if self.statements >= 128 {
            return Err(BudgetExceeded);
        }
        if (plan.is_write() && !self.writable)
            || plan
                .procedures()
                .any(|p| !grant.procedures.contains(&p.to_ascii_lowercase()))
        {
            return Err(Forbidden);
        }
        // Even a DDL statement with neither an input scan nor output rows
        // consumes work. Use the same counter as all other RUNs in the tx.
        self.limit.budget.tick(1)?;
        let mut output = self
            .session
            .run_with_budget(plan, params, &self.limit.budget)?;
        if plan.is_write() {
            self.limit.check()?;
            crate::catalog::ordinary(&mut self.session)?;
        }
        if plan
            .procedures()
            .any(|name| name.eq_ignore_ascii_case("pavo.procedures"))
        {
            output.rows.retain(|row| {
                row.first()
                    .and_then(Value::as_str)
                    .is_some_and(|p| grant.procedures.contains(p))
            });
        }
        self.statements += 1;
        self.dirty |= plan.is_write();
        let mut meta = json!({"fields":output.columns});
        if self.explicit {
            // Never recycle an explicit cursor after RESET, LOGOFF, or a new
            // transaction on this pooled connection.
            self.last = *next_qid;
            *next_qid = next_qid.checked_add(1).ok_or(BudgetExceeded)?;
            meta["qid"] = json!(self.last);
        }
        let header = pack::frame(0x70, Some(&meta), self.output_left)?;
        self.output_left -= header.len();
        let mut frames = VecDeque::new();
        for row in output.rows {
            self.limit.budget.tick(1)?;
            let bytes = pack::frame(0x71, Some(&Value::Array(row)), self.output_left)?;
            self.output_left -= bytes.len();
            self.limit.budget.charge(bytes.len() + 32)?;
            frames.push_back(bytes);
        }
        self.cursors.insert(
            self.last,
            Cursor {
                write: plan.is_write(),
                frames,
            },
        );
        Ok(header)
    }

    fn fetch(&mut self, extra: &Params, discard: bool, database: &str) -> Result<Vec<u8>> {
        let n = extra.get("n").and_then(Value::as_i64).ok_or(Invalid)?;
        let qid = match extra.get("qid") {
            None => self.last,
            Some(v) if self.explicit => match v.as_i64().ok_or(Invalid)? {
                -1 => self.last,
                i => i,
            },
            _ => return Err(Invalid),
        };
        if !(n == -1 || n > 0) || extra.keys().any(|k| k != "n" && k != "qid") {
            return Err(Invalid);
        }
        let cursor = self.cursors.get_mut(&qid).ok_or(Invalid)?;
        let mut page = Vec::new();
        let count = cursor
            .frames
            .len()
            .min(usize::try_from(n).unwrap_or(usize::MAX));
        for bytes in cursor.frames.drain(..count) {
            self.limit.check()?;
            if !discard {
                page.extend_from_slice(&bytes);
            }
        }
        let summary = if cursor.frames.is_empty() {
            let kind = if cursor.write { "w" } else { "r" };
            self.cursors.remove(&qid);
            json!({"type":kind,"db":database})
        } else {
            json!({"has_more":true})
        };
        page.extend_from_slice(&success(summary)?);
        Ok(page)
    }

    fn commit(mut self, host: &Host) -> Result<()> {
        if !self.cursors.is_empty() {
            return Err(Invalid);
        }
        self.check(host)?;
        // No other scoped response may cross the publication point. Invalidate
        // conservatively even when a storage failure leaves the outcome unknown.
        if self.dirty {
            let mut generation = host.generation.write().map_err(|_| Storage)?;
            host.current()?;
            self.limit.check()?;
            *generation = generation.checked_add(1).ok_or(Storage)?;
            host.published.send_replace(());
            self.session.commit()?;
        } else {
            self.session.commit()?;
        }
        Ok(())
    }
}

pub(super) struct Connection {
    host: Arc<Host>,
    id: u64,
    next_qid: i64,
    hello: bool,
    grant: Option<Arc<Grant>>,
    tx: Option<Tx>,
    failed: bool,
    expired: Option<Fault>,
}

pub(super) struct Reply {
    pub bytes: Vec<u8>,
    pub close: bool,
    pub generation: Option<u64>,
}

impl Connection {
    pub fn new(host: Arc<Host>, id: u64) -> Self {
        Self {
            host,
            id,
            next_qid: 0,
            hello: false,
            grant: None,
            tx: None,
            failed: false,
            expired: None,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.tx.as_ref().map(|tx| tx.limit.deadline)
    }

    pub fn expire(&mut self) {
        self.tx = None;
        self.expired = Some(Timeout);
    }

    pub fn projected(&self) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.generation.is_some())
    }

    pub fn projected_operation(&self, req: &Result<Request>) -> bool {
        self.grant.as_ref().is_some_and(|g| g.scope.is_some())
            && matches!(
                req,
                Ok(Request::Run(..)
                    | Request::Begin(_)
                    | Request::Fetch(..)
                    | Request::Finish(true))
            )
    }

    pub fn withdraw(&mut self) {
        // Retain only the terminal reason. A dormant driver may wait a long
        // time before issuing its next PULL or DISCARD.
        self.tx = None;
        self.expired = Some(Revoked);
    }

    pub fn revoked_reply(&mut self) -> Reply {
        self.withdraw();
        Reply {
            bytes: Revoked.frame(),
            close: true,
            generation: None,
        }
    }

    pub fn prepare(&self, raw: &[u8]) -> (Result<Request>, Limit) {
        let start = Instant::now();
        let request = message::decode(raw);
        let limit = if let Some(tx) = &self.tx {
            tx.limit.clone()
        } else if let Some(grant) = &self.grant {
            let hint = match &request {
                Ok(Request::Run(_, _, opts) | Request::Begin(opts)) => opts.get("tx_timeout"),
                _ => None,
            };
            let timeout = hint
                .and_then(Value::as_u64)
                .filter(|n| *n > 0)
                .map(Duration::from_millis)
                .unwrap_or(grant.timeout)
                .min(grant.timeout);
            Limit {
                budget: grant.budget(),
                deadline: start + timeout,
            }
        } else {
            Limit {
                budget: Budget::default(),
                deadline: start + Duration::from_secs(5),
            }
        };
        (request, limit)
    }

    pub fn process(&mut self, request: Result<Request>, limit: Limit, interrupted: bool) -> Reply {
        let mut generation = self.tx.as_ref().and_then(|tx| tx.generation);
        let result = self
            .dispatch(request, limit, interrupted)
            .and_then(|bytes| {
                if let Some(tx) = &self.tx {
                    tx.check(&self.host)?;
                    generation = tx.generation;
                }
                self.host.current()?;
                Ok(bytes)
            });
        match result {
            Ok(bytes) => Reply {
                bytes,
                close: false,
                generation,
            },
            Err(error) => {
                self.tx = None;
                self.failed = true;
                Reply {
                    bytes: error.frame(),
                    close: self.grant.is_none() || matches!(error, Protocol | Goodbye | Revoked),
                    generation: None,
                }
            }
        }
    }

    fn dispatch(
        &mut self,
        request: Result<Request>,
        limit: Limit,
        interrupted: bool,
    ) -> Result<Vec<u8>> {
        use Request::*;
        self.host.current()?;
        if matches!(request, Ok(Quit)) {
            return Err(Goodbye);
        }
        if !self.hello {
            let Hello(data) = request? else {
                return Err(Protocol);
            };
            if !data.get("user_agent").is_some_and(Value::is_string)
                || data.keys().any(|k| k != "user_agent" && k != "bolt_agent")
            {
                return Err(Protocol);
            }
            self.hello = true;
            return success(
                json!({"server":concat!("PavoDB/",env!("CARGO_PKG_VERSION")),
                "connection_id":format!("bolt-{}",self.id),"hints":{"telemetry.enabled":false}}),
            );
        }
        let Some(grant) = &self.grant else {
            let Logon(auth) = request? else {
                return Err(Protocol);
            };
            self.grant = Some(self.host.policy.authenticate(&auth).ok_or(Unauthorized)?);
            return success(json!({}));
        };
        if matches!(request, Ok(Reset)) {
            self.tx = None;
            self.failed = false;
            self.expired = None;
            return success(json!({}));
        }
        // Never let a pipelined RESET skip LOGOFF and carry credentials
        // into the next user's part of a pooled connection.
        if matches!(request, Ok(Logoff)) {
            if self.tx.is_some() || self.failed || self.expired.is_some() {
                return Err(Protocol);
            }
            self.grant = None;
            return success(json!({}));
        }
        if interrupted || self.failed {
            self.tx = None;
            self.failed = true;
            return Ok(pack::frame(0x7e, None, pack::MAX_RESPONSE)?);
        }
        if let Some(reason) = self.expired {
            return Err(reason);
        }
        limit.check()?;
        if let Some(tx) = &self.tx {
            tx.check(&self.host)?;
        }
        match request? {
            Begin(opts) if self.tx.is_none() => {
                self.tx = Some(Tx::begin(&self.host, grant, &opts, limit, true, false)?);
                success(json!({}))
            }
            Run(query, params, opts) => {
                if let Some(tx) = &self.tx
                    && (!tx.explicit || !opts.is_empty())
                {
                    return Err(Protocol);
                }
                let plan = self.host.db.session().prepare(&query)?;
                if self.tx.is_none() {
                    self.tx = Some(Tx::begin(
                        &self.host,
                        grant,
                        &opts,
                        limit,
                        false,
                        plan.is_write(),
                    )?);
                }
                self.tx
                    .as_mut()
                    .ok_or(Invalid)?
                    .run(grant, &plan, params, &mut self.next_qid)
            }
            Fetch(opts, discard) => {
                let tx = self.tx.as_mut().ok_or(Protocol)?;
                let page = tx.fetch(&opts, discard, &self.host.policy.database)?;
                if !tx.explicit && tx.cursors.is_empty() {
                    self.tx.take().ok_or(Protocol)?.commit(&self.host)?;
                }
                Ok(page)
            }
            Finish(commit) => {
                let tx = self.tx.take().filter(|t| t.explicit).ok_or(Protocol)?;
                if commit {
                    tx.commit(&self.host)?;
                }
                success(json!({}))
            }
            _ => Err(Protocol),
        }
    }
}

#[cfg(test)]
mod tests;
