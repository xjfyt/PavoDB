//! Embedded PavoDB development preview. The on-disk format is experimental.
//!
//! ```
//! use pavodb::{Database, Params, json};
//! let db = Database::memory();
//! let mut session = db.session();
//! let result = session.execute("RETURN $n AS n", Params::from_iter([("n".into(),json!(42))]))?;
//! assert_eq!(result.rows, vec![vec![json!(42)]]);
//! # Ok::<(),pavodb::Error>(())
//! ```
#![forbid(unsafe_code)]

#[cfg(feature = "analytics")]
mod index;
#[cfg(feature = "analytics")]
pub use index::{IndexBuildTiming, SearchIndex};
mod bulk;
mod import;
mod json_input;
#[cfg(feature = "analytics")]
#[doc(hidden)]
pub use bulk::louvain_by_key;
pub use bulk::{BulkEdge, BulkIds, BulkNode};
pub use import::{
    DiskImport, ImportBatch, ImportBatchPreview, ImportMode, ImportRejection, ImportReport,
    ImportStatus,
};
#[doc(hidden)]
pub use json_input::check_json_integers;
#[doc(hidden)]
pub use pavodb_contracts::{unique_json, unique_object};
mod disk_query;
pub use disk_query::{
    DiskCacheStats, DiskOperator, DiskProfile, DiskQuery, DiskReads, DiskStatementCache,
    DiskTiming, SnapshotQuery,
};
mod explain;
mod migration;
pub use migration::{
    ColumnSource, MigrationPlan, PropertyIndexAction, PropertyIndexImpact, TableChange, TableImpact,
};
mod parameters;
mod procedures;
mod projection;
pub use projection::ProjectedTable;
mod unions;
pub use pavodb_contracts::{Budget, Direction, Error, Output, Params, Result, Value, json};
use pavodb_contracts::{Expr, Graph, Statement};
use pavodb_language::Parsed;
pub use pavodb_storage::StoreOptions;
pub use pavodb_storage::{
    IndexAudit, PointSnapshot, PointWriter, RecordInfo, RecordKind, RecordReader,
};
use pavodb_storage::{Store, WriteTxn};
use std::path::Path;
use std::sync::Arc;

/// Clone to create sessions sharing a single file owner.
#[derive(Clone)]
pub struct Database(Store);

impl Database {
    pub fn memory() -> Self {
        Self(Store::memory())
    }
    /// Open or create an experimental database. Existing foreign files are refused.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self(Store::open(path.as_ref())?))
    }
    /// Create a new file exclusively. Refuses any existing path.
    pub fn create_new(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self(Store::create_new(path.as_ref())?))
    }
    /// Open without creating a missing file. Legacy snapshots remain read-only.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self(Store::open_existing(path.as_ref())?))
    }
    pub fn is_read_only(&self) -> bool {
        self.0.is_read_only()
    }
    /// Opens a closed, consistent file without creating or repairing it.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self(Store::open_read_only(path.as_ref())?))
    }

    /// Open or create a file with an explicit v2 logical size limit.
    pub fn open_with_options(path: impl AsRef<Path>, options: StoreOptions) -> Result<Self> {
        Ok(Self(Store::open_with_options(path.as_ref(), options)?))
    }
    /// Create exclusively, applying the limit to each commit.
    pub fn create_new_with_options(path: impl AsRef<Path>, options: StoreOptions) -> Result<Self> {
        Ok(Self(Store::create_new_with_options(
            path.as_ref(),
            options,
        )?))
    }
    /// Refuse missing paths and v2 files exceeding the supplied limit.
    pub fn open_existing_with_options(
        path: impl AsRef<Path>,
        options: StoreOptions,
    ) -> Result<Self> {
        Ok(Self(Store::open_existing_with_options(
            path.as_ref(),
            options,
        )?))
    }
    /// Read an existing file with an explicit v2 logical size limit.
    pub fn open_read_only_with_options(
        path: impl AsRef<Path>,
        options: StoreOptions,
    ) -> Result<Self> {
        Ok(Self(Store::open_read_only_with_options(
            path.as_ref(),
            options,
        )?))
    }

    /// Current v2 options, also used when copying a snapshot to a new file.
    pub fn options(&self) -> StoreOptions {
        self.0.options()
    }

    /// Copy a committed snapshot into a new private directory on a volume
    /// supporting hard links. Only publish graph.pavo after checking the
    /// reopened graph and indexes. Never use a leftover candidate.tmp.
    pub fn copy_to(&self, directory: impl AsRef<Path>) -> Result<std::path::PathBuf> {
        let directory = directory.as_ref();
        let snapshot = self.0.snapshot()?;
        // The source may have grown past the optional open policy since it
        // was loaded. Do not create a copy that this handle cannot verify.
        if let Some(max) = self.options().max_open_records()
            && (snapshot.nodes.len() as u64).saturating_add(snapshot.edges.len() as u64) > max
        {
            return Err(Error::new("budget", "copy exceeds max_open_records"));
        }
        std::fs::create_dir(directory).map_err(|e| Error::new("storage", e.to_string()))?;
        let stage = directory.join("candidate.tmp");
        {
            let dest = Self::create_new_with_options(&stage, self.options())?;
            let mut tx = dest.0.begin()?;
            *tx.graph() = (*snapshot).clone();
            tx.commit()?;
        }
        if Self::open_read_only_with_options(&stage, self.options())?
            .0
            .snapshot()?
            != snapshot
        {
            return Err(Error::new("storage", "copied snapshot failed verification"));
        }
        RecordReader::open_with_options(&stage, self.options())?
            .verify_indexes(&Budget::new(usize::MAX, usize::MAX))?;
        migration::publish_verified(&stage)
    }
    pub fn session(&self) -> Session {
        Session {
            store: self.0.clone(),
            txn: None,
            #[cfg(feature = "temporal")]
            transaction_start: None,
            failed: false,
            missing_as_null: false,
        }
    }
}

/// Parsed syntax only. Every call binds against its own snapshot and parameters.
#[derive(Debug, Clone)]
pub struct Prepared {
    parsed: Parsed,
    names: Vec<String>,
    bytes: usize,
}
impl Prepared {
    pub fn is_write(&self) -> bool {
        self.parsed.is_write()
    }
}
enum Transaction {
    Read(Arc<Graph>),
    Write(WriteTxn),
}
fn transaction(reason: &str) -> Error {
    Error::new("transaction", reason)
}

/// A serial execution context. Dropping a session rolls back any outstanding writes.
pub struct Session {
    store: Store,
    txn: Option<Transaction>,
    #[cfg(feature = "temporal")]
    transaction_start: Option<std::time::SystemTime>,
    failed: bool,
    missing_as_null: bool,
}
impl Session {
    /// Call a registered read-only procedure without interpolating query text.
    pub fn call(&mut self, name: &str, options: Params) -> Result<Output> {
        let plan = Prepared {
            parsed: Parsed::Single(Statement::Call {
                name: name.into(),
                args: vec![Expr::Param("options".into())],
            }),
            names: vec![],
            bytes: 0,
        };
        self.run(
            &plan,
            Params::from_iter([("options".into(), Value::Object(options))]),
        )
    }
    pub fn prepare(&self, query: &str) -> Result<Prepared> {
        let (parsed, names) = pavodb_language::parse_with_parameters(query)?;
        Ok(Prepared {
            parsed,
            names,
            bytes: query.len(),
        })
    }
    /// Opt in to replacing expressions containing omitted parameters with NULL, including writes.
    /// Applies at execution time even to existing prepared plans. Strict by default.
    pub fn set_missing_parameters_as_null(&mut self, enabled: bool) -> Result<()> {
        if self.in_transaction() {
            return Err(transaction(
                "cannot change parameter policy within a transaction",
            ));
        }
        self.missing_as_null = enabled;
        Ok(())
    }
    pub fn in_transaction(&self) -> bool {
        self.failed || self.txn.is_some()
    }
    /// Discard an active transaction's resources immediately, leaving the session
    /// unusable for execution until rollback. Useful when a host cannot encode
    /// a result before commit. Idempotent, and a no-op outside transactions.
    pub fn mark_rollback_only(&mut self) {
        if self.txn.take().is_some() {
            #[cfg(feature = "temporal")]
            {
                self.transaction_start = None;
            }
            self.failed = true;
        }
    }
    /// A read transaction pins a snapshot. A second writer fails immediately.
    pub fn begin(&mut self, read_only: bool) -> Result<()> {
        if self.in_transaction() {
            return Err(transaction("transaction already active"));
        }
        self.txn = Some(if read_only {
            Transaction::Read(self.store.snapshot()?)
        } else {
            Transaction::Write(self.store.begin()?)
        });
        #[cfg(feature = "temporal")]
        {
            self.transaction_start = Some(std::time::SystemTime::now());
        }
        Ok(())
    }
    pub fn commit(&mut self) -> Result<()> {
        if self.failed {
            return Err(transaction("rollback required"));
        }
        #[cfg(feature = "temporal")]
        {
            self.transaction_start = None;
        }
        match self
            .txn
            .take()
            .ok_or_else(|| transaction("no active transaction"))?
        {
            Transaction::Read(_) => Ok(()),
            Transaction::Write(tx) => import::user_commit(&self.store, tx),
        }
    }
    pub fn rollback(&mut self) -> Result<()> {
        if !self.in_transaction() {
            return Err(transaction("no active transaction"));
        }
        self.txn = None;
        #[cfg(feature = "temporal")]
        {
            self.transaction_start = None;
        }
        self.failed = false;
        Ok(())
    }
    pub fn execute(&mut self, query: &str, params: Params) -> Result<Output> {
        if self.failed {
            return Err(transaction("rollback required"));
        }
        let stmt = self
            .prepare(query)
            .inspect_err(|_| self.mark_rollback_only())?;
        self.run(&stmt, params)
    }
    pub fn run(&mut self, stmt: &Prepared, params: Params) -> Result<Output> {
        self.run_with_budget(stmt, params, &Budget::default())
    }
    /// Cancellation is cooperative, through a shared Budget. Commit cannot be interrupted.
    pub fn run_with_budget(
        &mut self,
        stmt: &Prepared,
        params: Params,
        budget: &Budget,
    ) -> Result<Output> {
        if self.failed {
            return Err(transaction("rollback required"));
        }
        let result =
            if self.missing_as_null && stmt.names.iter().any(|key| !params.contains_key(key)) {
                parameters::substitute(stmt, &params, budget)
                    .and_then(|plan| self.dispatch(&plan, &params, budget))
            } else {
                self.dispatch(&stmt.parsed, &params, budget)
            };
        if result.is_err() {
            self.mark_rollback_only();
        }
        result
    }
    fn dispatch(&mut self, stmt: &Parsed, params: &Params, budget: &Budget) -> Result<Output> {
        budget.check()?;
        #[cfg(feature = "temporal")]
        let budget = &budget.for_statement(self.transaction_start);
        let read = |graph: &Graph| -> Result<Output> {
            let stmt = match stmt {
                Parsed::Single(stmt) => stmt,
                Parsed::Union { branches, mode } => {
                    return unions::read(branches, *mode, graph, params, budget);
                }
            };
            if let Statement::Call { name, args } = stmt
                && name.contains('.')
            {
                return procedures::run(name, args, params, graph, budget);
            }
            let plan = pavodb_binder::plan_with_budget(stmt, graph, params, budget)?;
            let stmt = plan.as_ref();
            let output = match stmt {
                Statement::Call { name, args } => metadata(graph, name, args, params)?,
                _ => pavodb_execution::read(stmt, graph, params, budget)?,
            };
            budget.check()?;
            Ok(output)
        };
        let write = |writer: &mut WriteTxn| -> Result<Output> {
            let Parsed::Single(stmt) = stmt else {
                return Err(Error::new("unsupported", "updating UNION branches"));
            };
            let plan = pavodb_binder::plan_with_budget(stmt, writer.view(), params, budget)?;
            let stmt = plan.as_ref();
            let output = match stmt {
                Statement::CreateTable {
                    schema,
                    if_not_exists,
                } => {
                    writer
                        .graph()
                        .create_table(schema.clone(), *if_not_exists)?;
                    Output::default()
                }
                _ => pavodb_execution::execute(stmt, writer.graph(), params, budget)?,
            };
            budget.check()?;
            Ok(output)
        };
        match (&mut self.txn, stmt.is_write()) {
            (Some(Transaction::Read(_)), true) => Err(transaction("read-only transaction")),
            (Some(Transaction::Read(snapshot)), false) => read(snapshot),
            (Some(Transaction::Write(tx)), true) => write(tx),
            (Some(Transaction::Write(tx)), false) => read(tx.view()),
            (None, false) => read(self.store.snapshot()?.as_ref()),
            (None, true) => {
                let mut tx = self.store.begin()?;
                let output = write(&mut tx)?;
                import::user_commit(&self.store, tx)?;
                Ok(output)
            }
        }
    }
}

fn metadata(graph: &Graph, name: &str, args: &[Expr], params: &Params) -> Result<Output> {
    let table = |cols: &[&str], rows| Output {
        columns: cols.iter().map(|s| s.to_string()).collect(),
        rows,
    };
    if name.eq_ignore_ascii_case("show_tables") {
        return Ok(table(
            &["id", "name", "type", "comment"],
            graph
                .tables
                .values()
                .enumerate()
                .map(|(i, s)| {
                    vec![
                        json!(i),
                        json!(s.name),
                        json!(if s.is_node() { "NODE" } else { "REL" }),
                        json!(if s.constraints.is_empty() {
                            ""
                        } else {
                            "pavodb:constraints-v1"
                        }),
                    ]
                })
                .collect(),
        ));
    }
    let arg = pavodb_execution::expr::eval(&args[0], &Params::new(), params)?;
    let schema = arg
        .as_str()
        .and_then(|s| graph.tables.get(s))
        .ok_or_else(|| Error::new("bind", "unknown table"))?;
    if name.eq_ignore_ascii_case("show_constraints") {
        let mut rows = Vec::new();
        if let Some(key) = &schema.primary_key {
            rows.push(vec![json!("PRIMARY KEY"), json!([key])]);
        }
        for field in &schema.constraints.required {
            rows.push(vec![json!("NOT NULL"), json!([field])]);
        }
        for key in &schema.constraints.unique {
            rows.push(vec![json!("UNIQUE"), json!(key)]);
        }
        return Ok(table(&["constraint", "fields"], rows));
    }
    if name.eq_ignore_ascii_case("show_connection") {
        return Ok(table(
            &["source table name", "destination table name"],
            schema
                .endpoints
                .iter()
                .map(|(a, b)| vec![json!(a), json!(b)])
                .collect(),
        ));
    }
    let mut columns = vec!["property id", "name", "type", "default expression"];
    if schema.is_node() {
        columns.push("primary key")
    }
    let rows = schema
        .fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let mut row = vec![
                json!(i),
                json!(f.name),
                json!(if f.ty == "BOOLEAN" { "BOOL" } else { &f.ty }),
                json!("NULL"),
            ];
            if let Some(pk) = &schema.primary_key {
                row.push(json!(*pk == f.name))
            }
            row
        })
        .collect();
    Ok(table(&columns, rows))
}
