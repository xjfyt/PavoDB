//! Shared values, syntax, resource budgets and graph invariants for the M1 prototype.
#![forbid(unsafe_code)]

#[cfg(feature = "temporal")]
mod clock;
mod graph;
mod json_input;
mod properties;
mod syntax;
#[cfg(feature = "temporal")]
pub use clock::TemporalClock;
pub use graph::{Graph, Records};
#[doc(hidden)]
pub use json_input::{unique_json, unique_object};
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

/// Optional per-operation accounting. A measurement observes successful debits
/// through the measured handle and its descendants, never unrelated callers
/// spending the same quota in parallel.
#[derive(Default, Debug)]
#[doc(hidden)]
pub struct BudgetUsage {
    parent: Option<Arc<BudgetUsage>>,
    steps: AtomicUsize,
    bytes: AtomicUsize,
}

impl BudgetUsage {
    // Keep the parent walk off the hot path of unmetered operations.
    #[inline(never)]
    fn add_steps(&self, n: usize) {
        let mut meter = Some(self);
        while let Some(usage) = meter {
            usage.steps.fetch_add(n, Ordering::Relaxed);
            meter = usage.parent.as_deref();
        }
    }

    #[inline(never)]
    fn add_bytes(&self, n: usize) {
        let mut meter = Some(self);
        while let Some(usage) = meter {
            usage.bytes.fetch_add(n, Ordering::Relaxed);
            meter = usage.parent.as_deref();
        }
    }

    pub fn used(&self) -> (usize, usize) {
        (
            self.steps.load(Ordering::Relaxed),
            self.bytes.load(Ordering::Relaxed),
        )
    }
}

/// One query's shared counters. Clones are cancellation handles, not fresh quotas.
#[derive(Clone, Debug)]
pub struct Budget {
    limits: Arc<Limits>,
    usage: Option<Arc<BudgetUsage>>,
    #[cfg(feature = "temporal")]
    times: clock::Times,
}
impl Default for Budget {
    fn default() -> Self {
        Self::new(2_000_000, 128 * 1024 * 1024)
    }
}
impl Budget {
    pub fn new(steps: usize, bytes: usize) -> Self {
        Self {
            limits: Arc::new(Limits {
                steps: steps.into(),
                bytes: bytes.into(),
                cancelled: false.into(),
            }),
            usage: None,
            #[cfg(feature = "temporal")]
            times: clock::Times::start(None),
        }
    }
    /// Start a local measurement without resetting or copying quota.
    #[doc(hidden)]
    pub fn metered(&self) -> (Self, Arc<BudgetUsage>) {
        let usage = Arc::new(BudgetUsage {
            parent: self.usage.clone(),
            ..BudgetUsage::default()
        });
        let measured = Self {
            usage: Some(usage.clone()),
            ..self.clone()
        };
        (measured, usage)
    }

    pub fn cancel(&self) {
        self.limits.cancelled.store(true, Ordering::Release)
    }
    #[cold]
    #[inline(never)]
    fn cancelled_error() -> Error {
        Error::new("cancelled", "query cancelled")
    }

    #[cold]
    #[inline(never)]
    fn limit_error(kind: &str) -> Error {
        Error::new("budget", format!("{kind} limit exceeded"))
    }

    #[inline]
    pub fn check(&self) -> Result<()> {
        if self.limits.cancelled.load(Ordering::Acquire) {
            Err(Self::cancelled_error())
        } else {
            Ok(())
        }
    }
    #[inline]
    fn consume(&self, counter: &AtomicUsize, n: usize, kind: &str) -> Result<()> {
        self.check()?;
        counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(n)
            })
            .map(|_| ())
            .map_err(|_| Self::limit_error(kind))
    }
    #[inline]
    pub fn tick(&self, n: usize) -> Result<()> {
        self.consume(&self.limits.steps, n, "work")?;
        if let Some(usage) = self.usage.as_deref() {
            usage.add_steps(n);
        }
        Ok(())
    }
    #[inline]
    pub fn charge(&self, n: usize) -> Result<()> {
        self.consume(&self.limits.bytes, n, "materialization")?;
        if let Some(usage) = self.usage.as_deref() {
            usage.add_bytes(n);
        }
        Ok(())
    }
}

#[test]
fn metering_is_local_but_cancellation_and_limits_are_shared() -> Result<()> {
    let parent = Budget::new(9, 18);
    parent.tick(2)?;
    let (first, a) = parent.metered();
    let (second, b) = parent.metered();
    let (inner, c) = first.metered();
    inner.tick(3)?;
    inner.clone().charge(7)?;
    first.tick(1)?;
    first.clone().charge(1)?;
    assert_eq!(c.used(), (3, 7));
    second.tick(1)?;
    second.charge(7)?;
    assert_eq!(first.charge(4).unwrap_err().stage, "budget");
    assert_eq!(second.tick(3).unwrap_err().stage, "budget");
    parent.charge(3)?;
    parent.tick(2)?;
    assert_eq!(a.used(), (4, 8));
    assert_eq!(b.used(), (1, 7));
    first.cancel();
    assert_eq!(second.tick(0).unwrap_err().stage, "cancelled");
    assert_eq!(parent.check().unwrap_err().stage, "cancelled");
    Ok(())
}

#[test]
fn concurrent_charges_are_attributed_to_their_branch() -> Result<()> {
    let root = Budget::new(4096, 8192);
    let (group, total) = root.metered();
    let (left, a) = group.metered();
    let (right, b) = group.metered();
    std::thread::scope(|scope| {
        for budget in [&root, &group, &left, &right] {
            scope.spawn(move || {
                for _ in 0..1024 {
                    budget.tick(1).unwrap();
                    budget.charge(2).unwrap();
                }
            });
        }
    });
    assert_eq!(left.tick(1).unwrap_err().stage, "budget");
    assert_eq!(right.charge(1).unwrap_err().stage, "budget");
    assert_eq!(total.used(), (3072, 6144));
    assert_eq!(a.used(), (1024, 2048));
    assert_eq!(b.used(), (1024, 2048));
    group.check()
}

#[test]
fn full_width_quota_is_counted_only_once() -> Result<()> {
    let root = Budget::new(usize::MAX, usize::MAX);
    let (op, meter) = root.metered();
    op.tick(usize::MAX)?;
    op.charge(usize::MAX)?;
    op.tick(0)?;
    root.charge(0)?;
    assert_eq!(root.tick(1).unwrap_err().stage, "budget");
    assert_eq!(op.charge(1).unwrap_err().stage, "budget");
    op.cancel();
    assert_eq!(op.charge(0).unwrap_err().stage, "cancelled");
    assert_eq!(meter.used(), (usize::MAX, usize::MAX));
    Ok(())
}
