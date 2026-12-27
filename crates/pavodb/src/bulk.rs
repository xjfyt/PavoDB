use super::{
    Budget, Error, Graph, Params, Result, Session, Transaction, Value, WriteTxn, transaction,
};

/// One insert into an existing node table. Include the table's primary key.
#[derive(Clone, Debug)]
pub struct BulkNode<'a> {
    pub label: &'a str,
    pub properties: Params,
}

/// One directed relationship. Both endpoints are (node table, typed primary key).
#[derive(Clone, Debug)]
pub struct BulkEdge<'a> {
    pub label: &'a str,
    pub source: (&'a str, Value),
    pub target: (&'a str, Value),
    pub properties: Params,
}

/// Physical IDs in input order within each group. In an explicit transaction
/// these are provisional until commit. Use business keys for future imports.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BulkIds {
    pub nodes: Vec<u64>,
    pub edges: Vec<u64>,
}

impl Session {
    /// Insert nodes followed by edges in one write transaction, without Cypher
    /// parsing. Edge lookups see earlier writes, including nodes in this batch.
    /// Missing endpoints and duplicate node keys fail the batch.
    ///
    /// Outside a transaction, success commits once. In an explicit transaction
    /// the caller commits on success and must roll back after any error.
    /// The shared budget limits estimated materialization and work. Cancellation
    /// is cooperative between rows, including before commit. It cannot interrupt
    /// the iterator's own work or a commit in progress.
    ///
    /// ```
    /// use pavodb::{Budget, BulkEdge, BulkNode, Database, Params, json};
    /// let mut s = Database::memory().session();
    /// s.execute("CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))", Params::new())?;
    /// s.execute("CREATE REL TABLE E(FROM V TO V)", Params::new())?;
    /// let nodes = [20, 10].map(|id| BulkNode {
    ///     label: "V", properties: Params::from_iter([("id".into(), json!(id))]),
    /// });
    /// let edge = BulkEdge {
    ///     label: "E", source: ("V", json!(10)), target: ("V", json!(20)),
    ///     properties: Params::new(),
    /// };
    /// let ids = s.bulk_insert(nodes, [edge], &Budget::default())?;
    /// assert_eq!((ids.nodes.len(), ids.edges.len()), (2, 1));
    /// # Ok::<(), pavodb::Error>(())
    /// ```
    pub fn bulk_insert<'a>(
        &mut self,
        nodes: impl IntoIterator<Item = BulkNode<'a>>,
        edges: impl IntoIterator<Item = BulkEdge<'a>>,
        budget: &Budget,
    ) -> Result<BulkIds> {
        self.try_bulk_insert(nodes.into_iter().map(Ok), edges.into_iter().map(Ok), budget)
    }

    /// Like [`Session::bulk_insert`], accepting fallible iterators for streaming
    /// decoders. The first row error stops ingestion and retains its error stage.
    /// Row numbers in messages are one-based and restart for the edge stream.
    /// Both streams run while the session holds the single writer.
    pub fn try_bulk_insert<'a>(
        &mut self,
        nodes: impl IntoIterator<Item = Result<BulkNode<'a>>>,
        edges: impl IntoIterator<Item = Result<BulkEdge<'a>>>,
        budget: &Budget,
    ) -> Result<BulkIds> {
        if self.failed {
            return Err(transaction("rollback required"));
        }
        if let Some(tx) = self.txn.take() {
            // Keep the transaction uncommittable even if a decoder unwinds.
            self.failed = true;
            budget.check()?;
            let Transaction::Write(mut writer) = tx else {
                return Err(transaction("read-only transaction"));
            };
            let ids = ingest(&mut writer, nodes, edges, budget)?;
            self.txn = Some(Transaction::Write(writer));
            self.failed = false;
            Ok(ids)
        } else {
            budget.check()?;
            let mut writer = self.store.begin()?;
            let ids = ingest(&mut writer, nodes, edges, budget)?;
            super::import::user_commit(&self.store, writer)?;
            Ok(ids)
        }
    }
}

fn ingest<'a>(
    writer: &mut WriteTxn,
    nodes: impl IntoIterator<Item = Result<BulkNode<'a>>>,
    edges: impl IntoIterator<Item = Result<BulkEdge<'a>>>,
    budget: &Budget,
) -> Result<BulkIds> {
    let nodes = insert_rows("node", nodes, budget, |row| {
        charge(writer.view(), row.label, &row.properties, true, budget)?;
        writer.graph().insert_node_id(row.label, row.properties)
    })?;
    let edges = insert_rows("edge", edges, budget, |row| {
        let graph = writer.view();
        charge(graph, row.label, &row.properties, false, budget)?;
        let src = graph
            .lookup_id(row.source.0, &row.source.1)
            .ok_or_else(|| Error::new("constraint", "missing source endpoint"))?;
        let dst = graph
            .lookup_id(row.target.0, &row.target.1)
            .ok_or_else(|| Error::new("constraint", "missing target endpoint"))?;
        writer
            .graph()
            .insert_edge_id(row.label, src, dst, row.properties)
    })?;
    budget.check()?;
    Ok(BulkIds { nodes, edges })
}

fn insert_rows<T>(
    kind: &str,
    stream: impl IntoIterator<Item = Result<T>>,
    budget: &Budget,
    mut insert: impl FnMut(T) -> Result<u64>,
) -> Result<Vec<u64>> {
    // Do not reserve based on a decoder's potentially unbounded size hint.
    let mut ids = Vec::new();
    let mut input = stream.into_iter();
    loop {
        budget.check()?;
        let Some(row) = input.next() else {
            return Ok(ids);
        };
        let id = row.and_then(&mut insert).map_err(|mut err| {
            err.message = format!("bulk {kind} row {}: {}", ids.len() + 1, err.message);
            err
        })?;
        ids.push(id);
    }
}

pub(super) fn charge(
    graph: &Graph,
    label: &str,
    props: &Params,
    node: bool,
    budget: &Budget,
) -> Result<()> {
    let schema = graph
        .tables
        .get(label)
        .filter(|s| s.is_node() == node)
        .ok_or_else(|| Error::new("bind", format!("wrong or missing table {label}")))?;
    let mut bytes = record_size(
        label,
        node,
        schema.fields.len(),
        schema.endpoints.len(),
        props.len(),
        budget,
    )?;
    for field in &schema.fields {
        bytes = bytes.saturating_add(field.name.len());
    }
    for (name, value) in props {
        if let Some(s) = value.as_str() {
            bytes = bytes.saturating_add(s.len());
            if schema.primary_key.as_ref() == Some(name) {
                bytes = bytes.saturating_add(s.len());
            }
        }
    }
    budget.charge(bytes)
}

fn record_size(
    label: &str,
    node: bool,
    fields: usize,
    endpoints: usize,
    properties: usize,
    budget: &Budget,
) -> Result<usize> {
    budget.tick(1 + fields + endpoints + properties)?;
    // Estimate the normalized scalar record (including omitted NULL fields),
    // the ID result and any string key copied into the primary index.
    let columns = fields + if node { 2 } else { 4 };
    let bytes = (64 + size_of::<Value>())
        .saturating_mul(columns + 1)
        .saturating_add(label.len() + size_of::<u64>());
    Ok(bytes)
}

/// Internal bridge for a transient graph with one sorted STRING primary key
/// and unweighted, directed edges. Charge the same logical records as bulk
/// insertion followed by algo.louvain, without retaining a second full graph.
#[cfg(feature = "analytics")]
#[doc(hidden)]
pub fn louvain_by_key(
    node: (&str, &str),
    edge: &str,
    keys: &[&str],
    links: &[(&str, &str)],
    budget: &Budget,
) -> Result<(Vec<usize>, bool)> {
    budget.check()?;
    for (i, key) in keys.iter().enumerate() {
        let bytes = record_size(node.0, true, 1, 0, 1, budget)?;
        budget.charge(
            bytes
                .saturating_add(node.1.len())
                .saturating_add(key.len().saturating_mul(2)),
        )?;
        if i > 0 && keys[i - 1] >= *key {
            return Err(Error::new("constraint", "expected sorted, unique keys"));
        }
    }
    let endpoint = |key: &str| {
        keys.binary_search(&key)
            .map_err(|_| Error::new("constraint", "missing edge endpoint"))
    };
    let mut offsets = Vec::new();
    for &(source, target) in links {
        let bytes = record_size(edge, false, 0, 1, 0, budget)?;
        budget.charge(bytes)?;
        offsets.push((endpoint(source)?, endpoint(target)?));
    }
    pavodb_analytics::communities::louvain_unweighted(keys.len(), &offsets, budget)
}
