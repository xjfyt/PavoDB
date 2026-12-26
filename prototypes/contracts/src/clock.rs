//! Time samples are per statement, independent from the shared quota.
use super::{Budget, TemporalKind};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug)]
pub enum TemporalClock {
    Statement,
    Transaction,
    Realtime,
}

impl TemporalClock {
    /// Both the binder and evaluator pass normalized lowercase function names.
    /// A one-argument plain constructor is an ISO or field conversion.
    pub fn function(name: &str, arity: usize) -> Option<(TemporalKind, Self)> {
        let (base, clock) = match name.split_once('.') {
            None if arity == 0 => (name, Self::Statement),
            Some((base, "statement")) => (base, Self::Statement),
            Some((base, "transaction")) => (base, Self::Transaction),
            Some((base, "realtime")) => (base, Self::Realtime),
            _ => return None,
        };
        let kind = TemporalKind::from_name(base)?;
        (kind != TemporalKind::Duration).then_some((kind, clock))
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Times {
    statement: SystemTime,
    transaction: SystemTime,
}

impl Times {
    pub(super) fn start(transaction: Option<SystemTime>) -> Self {
        let statement = SystemTime::now();
        Self {
            statement,
            transaction: transaction.unwrap_or(statement),
        }
    }
}

impl Budget {
    /// Start a new statement, retaining the same cancellation and quotas.
    /// Embedded sessions supply their own transaction start at dispatch.
    #[doc(hidden)]
    pub fn for_statement(&self, transaction: Option<SystemTime>) -> Self {
        Self {
            times: Times::start(transaction),
            ..self.clone()
        }
    }

    #[doc(hidden)]
    pub fn time(&self, source: TemporalClock) -> SystemTime {
        match source {
            TemporalClock::Transaction => self.times.transaction,
            TemporalClock::Statement => self.times.statement,
            TemporalClock::Realtime => SystemTime::now(),
        }
    }
}

#[test]
fn attaching_time_does_not_renew_work_or_memory_or_detach_cancellation() {
    let outer = Budget::new(10, 128);
    let transaction = std::time::UNIX_EPOCH;
    let a = outer.for_statement(Some(transaction));
    let b = outer.for_statement(None);
    assert_eq!(a.time(TemporalClock::Transaction), transaction);
    assert_eq!(
        b.time(TemporalClock::Statement),
        b.time(TemporalClock::Transaction)
    );
    a.tick(8).unwrap();
    b.charge(120).unwrap();
    assert_eq!(b.tick(3).unwrap_err().stage, "budget");
    assert_eq!(a.charge(9).unwrap_err().stage, "budget");
    let (scoped, usage) = outer.metered();
    scoped.for_statement(None).tick(1).unwrap();
    assert_eq!(usage.used(), (1, 0));
    outer.cancel();
    assert_eq!(a.check().unwrap_err().stage, "cancelled");
    assert_eq!(b.check().unwrap_err().stage, "cancelled");
}
