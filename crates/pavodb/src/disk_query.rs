use crate::{Budget, Error, Output, Params, RecordKind, RecordReader, Result, StoreOptions};
use pavodb_language::Parsed;
use std::borrow::Cow;
use std::path::Path;

/// A read-only Cypher subset over one closed v2 file. Scans decode input
/// incrementally. The returned output is materialized. Unsupported statements
/// fail rather than falling back to an unbounded in-memory open.
pub struct DiskQuery(RecordReader);

impl DiskQuery {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(path, StoreOptions::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, options: StoreOptions) -> Result<Self> {
        Ok(Self(RecordReader::open_with_options(path, options)?))
    }

    /// Run a single-node or rooted one-hop MATCH with projection or count. ORDER BY
    /// requires LIMIT. The budget charges all decoded records, including
    /// filtered and skipped inputs, as well as projected values.
    pub fn execute(&self, query: &str, params: Params, budget: &Budget) -> Result<Output> {
        budget.check()?;
        let parsed = pavodb_language::parse_compound(query)?;
        if parsed.is_write() {
            return Err(Error::new("transaction", "read-only disk query"));
        }
        let Parsed::Single(mut stmt) = parsed else {
            return Err(Error::new(
                "unsupported",
                "disk query does not support UNION",
            ));
        };
        let graph = self.0.catalogue();
        if let Cow::Owned(expanded) = pavodb_binder::plan(&stmt, graph, &params)? {
            stmt = expanded;
        }
        let output = pavodb_execution::read_match_stream(
            stmt,
            graph,
            &params,
            budget,
            |seek| {
                let (one, scan) = match seek {
                    Some((label, key)) => (self.0.get_by_primary_key(label, key, budget)?, None),
                    None => (None, Some(self.0.scan(RecordKind::Node, 0, budget)?)),
                };
                Ok(one.into_iter().map(Ok).chain(scan.into_iter().flatten()))
            },
            |label, key, direction| {
                let root = self.0.get_by_primary_key(label, key, budget)?;
                let edges = root
                    .map(|node| {
                        let id = node["_id"]
                            .as_u64()
                            .ok_or_else(|| Error::new("storage", "invalid node identity"))?;
                        self.0.checked_neighbors(id, direction, 0, budget)
                    })
                    .transpose()?;
                Ok(edges.into_iter().flatten())
            },
        )?;
        budget.check()?;
        Ok(output)
    }
}
