//! Compare canonical RDF terms without coercing distinct lexical forms.
use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) enum Pair {
    Equals,
    Disjoint,
}

impl Pair {
    pub(super) fn check(
        self,
        values: &BTreeSet<&str>,
        compared: Option<&BTreeSet<&str>>,
        b: &Budget,
        mut issue: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        for &value in values {
            b.tick(1)?;
            let present = compared.is_some_and(|set| set.contains(value));
            if present == matches!(self, Self::Disjoint) {
                issue(value)?;
            }
        }
        if matches!(self, Self::Equals)
            && let Some(other) = compared
        {
            for &value in other {
                b.tick(1)?;
                if !values.contains(value) {
                    issue(value)?;
                }
            }
        }
        Ok(())
    }
}
