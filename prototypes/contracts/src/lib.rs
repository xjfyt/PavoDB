//! Shared values, syntax, resource budgets and graph invariants for the M1 prototype.
#![forbid(unsafe_code)]

#[cfg(feature = "temporal")]
mod clock;
mod graph;
mod properties;
mod syntax;
#[cfg(feature = "temporal")]
pub use clock::TemporalClock;
pub use graph::{Graph, Records};
pub use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
pub use syntax::*;

pub type Props = serde_json::Map<String, Value>;
pub type Params = Props;
pub type Row = Props;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub stage: String,
    pub message: String,
}
impl Error {
    pub fn new(stage: &str, message: impl Into<String>) -> Self {
        Self {
            stage: stage.to_owned(),
            message: message.into(),
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.stage, self.message)
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Output {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Debug)]
struct Limits {
    steps: AtomicUsize,
    bytes: AtomicUsize,
    cancelled: AtomicBool,
}

/// One query's shared counters. Clones are cancellation handles, not fresh quotas.
#[derive(Clone, Debug)]
pub struct Budget(Arc<Limits>, #[cfg(feature = "temporal")] clock::Times);
impl Default for Budget {
    fn default() -> Self {
        Self::new(2_000_000, 128 * 1024 * 1024)
    }
}
impl Budget {
    pub fn new(steps: usize, bytes: usize) -> Self {
        Self(
            Arc::new(Limits {
                steps: steps.into(),
                bytes: bytes.into(),
                cancelled: false.into(),
            }),
            #[cfg(feature = "temporal")]
            clock::Times::start(None),
        )
    }
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Release)
    }
    pub fn check(&self) -> Result<()> {
        if self.0.cancelled.load(Ordering::Acquire) {
            Err(Error::new("cancelled", "query cancelled"))
        } else {
            Ok(())
        }
    }
    fn consume(&self, counter: &AtomicUsize, n: usize, kind: &str) -> Result<()> {
        self.check()?;
        counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(n)
            })
            .map(|_| ())
            .map_err(|_| Error::new("budget", format!("{kind} limit exceeded")))
    }
    pub fn tick(&self, n: usize) -> Result<()> {
        self.consume(&self.0.steps, n, "work")
    }
    pub fn charge(&self, n: usize) -> Result<()> {
        self.consume(&self.0.bytes, n, "materialization")
    }
}
