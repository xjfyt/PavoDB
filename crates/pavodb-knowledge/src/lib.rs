//! Versioned evidence on an exclusive PavoDB database. Only the journal is
//! authoritative. Derived views are reconstructed from committed revisions.
//! The handle, raw file, backup and change feed are for trusted owners only.
#![forbid(unsafe_code)]

mod inference;
mod ledger;
mod model;
mod rdf;
mod retrieval;
mod skos;
mod validation;
pub use inference::{Cause, Conclusion, Inference, Proof, ProofRefresh, Rule, RuleSet};
pub use ledger::{Checked, Checkpoint, Commit, Knowledge, Preview, Receipt};
pub use model::*;
pub use pavodb::{Budget, Error, Result};
pub use rdf::{ExportReport, Format, RdfExport};
pub use retrieval::{
    Community, Coverage, KnowledgeIndex, RefreshIndex, RefreshPhase, RefreshStatus, RefreshTiming,
    Search, SearchHit, SearchScope,
};
pub use skos::{Concept, LabelConflict, Vocabulary};
pub use validation::{CheckScope, PropertyPath, ShapePath, Shapes, ValidatedGraph};
/// A violation in the original single-predicate or inverse-predicate API.
pub type Violation = validation::Violation<PropertyPath>;
/// The original validation report, including for empty struct literals.
pub type ValidationReport = validation::ValidationReport<PropertyPath>;
/// One result from [Shapes::validate_with_paths].
pub type PathViolation = validation::Violation<ShapePath>;
/// Offline report preserving nested property path expressions.
pub type PathValidationReport = validation::ValidationReport<ShapePath>;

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
