//! Versioned evidence on an exclusive PavoDB database. Only the journal is
//! authoritative. Derived views are reconstructed from committed revisions.
//! The handle, raw file, backup and change feed are for trusted owners only.
#![forbid(unsafe_code)]

mod ledger;
mod model;
pub use ledger::{Checkpoint, Commit, Knowledge, Receipt};
pub use model::*;
pub use pavodb::{Budget, Error, Result};

fn invalid(reason: impl Into<String>) -> Error {
    Error::new("knowledge", reason)
}
fn name(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > 4096 || value.chars().any(char::is_control) {
        return Err(invalid(
            "expected a nonempty identifier of at most 4096 bytes",
        ));
    }
    Ok(())
}
