//! Read a bound MATCH plan using owned records. The caller supplies a
//! catalogue and fallible, budgeted readers from the same snapshot.
use super::*;
use std::borrow::Cow;

fn unsupported() -> Error {
    Error::new(
        "unsupported",
        "unsupported disk MATCH, predicate or projection shape",
    )
}

/// A direct lookup must preserve identity order and multiplicity. Every
/// candidate goes through the same residual predicates as a full scan.
#[derive(Clone, Copy)]
pub enum StreamAccess<'a> {
    Scan(Option<&'a str>),
    Primary(&'a str, &'a Value),
    Property {
        label: &'a str,
        field: &'a str,
        value: &'a Value,
        estimated: u64,
    },
}

/// Fused operators can distinguish passing the residual filter from actually
/// producing a row, even when a slice, aggregate or bounded sort follows.
#[derive(Clone, Copy)]
pub enum StreamEvent {
    Matched,
    Produced,
}

struct Root<'a> {
    label: String,
    key: Cow<'a, Value>,
    hops: Vec<Hop>,
}

struct Hop {
    direction: Direction,
    label: Option<String>,
    edge_props: Props,
    // The terminal filter is applied once by the common projection plan.
    intermediate: Option<(Option<String>, Props)>,
}

/// A pre-bound, validated stream plan shared by explanation and execution.
/// Compiling normalizes the owned statement to its terminal node pattern.
pub struct StreamMatch<'a> {
    plan: Plan<'a>,
    target: &'a NodePattern,
    filter: Option<&'a Expr>,
    params: &'a Params,
    graph: &'a Graph,
    root: Option<Root<'a>>,
    props: Props,
    skip: usize,
    take: usize,
}

impl<'a> StreamMatch<'a> {
    pub fn compile(
        stmt: &'a mut Statement,
        catalogue: &'a Graph,
        params: &'a Params,
        budget: &Budget,
    ) -> Result<Self> {
        budget.check()?;
        let root = take_hops(stmt, catalogue, params, budget)?;
        let Statement::Query(clauses) = stmt else {
            return Err(unsupported());
        };
        let plan = select(clauses, Source::Stream(params)).ok_or_else(unsupported)?;
        let Clause::Match {
            patterns, filter, ..
        } = &clauses[0]
        else {
            return Err(unsupported());
        };
        let target = &patterns[0].start;
        if !patterns[0].hops.is_empty() || matches!(&plan.scan, Scan::Edges(_)) {
            return Err(unsupported());
        }
        if !plan.projection.order.is_empty() && plan.projection.limit.is_none() {
            return Err(Error::new("unsupported", "disk ORDER BY requires LIMIT"));
        }
        budget.tick(1)?;
        let props = expr::props_with_budget(&target.props, &Row::new(), params, budget)?;
        let (skip, take) = order::bounds(plan.projection, params, budget)?;
        Ok(Self {
            plan,
            target,
            filter: filter.as_ref(),
            params,
            graph: catalogue,
            root,
            props,
            skip,
            take,
        })
    }

    // A disk scan has no already-bound variables. Use the same leftmost
    // equality and mixed-numeric restrictions as the resident planner.
    fn equality(&self, field: &str) -> Option<&Value> {
        static EMPTY: std::sync::LazyLock<Row> = std::sync::LazyLock::new(Row::new);
        self.props.get(field).or_else(|| {
            traversal::seek_key(
                self.filter?,
                self.target.var.as_deref()?,
                Some(field),
                self.params,
                &EMPTY,
            )
        })
    }

    fn primary(&self) -> Option<(&str, &Value)> {
        if let Some(root) = &self.root {
            return Some((&root.label, &root.key));
        }
        let label = self.target.label.as_deref()?;
        let pk = self.graph.tables.get(label)?.primary_key.as_deref()?;
        Some((label, self.equality(pk)?))
    }

    /// Choose among safe equality lookups on the supplied active indexes
    /// (label, field, non-null count, distinct count). Estimates assume a
    /// uniform distribution and are never used to infer an empty result.
    pub fn access<'s>(
        &'s self,
        indexes: impl Iterator<Item = (&'s str, &'s str, u64, u64)>,
    ) -> StreamAccess<'s> {
        if let Some((label, key)) = self.primary() {
            return StreamAccess::Primary(label, key);
        }
        let Some(label) = self.target.label.as_deref() else {
            return StreamAccess::Scan(None);
        };
        let candidate = indexes
            .filter_map(|(table, field, count, distinct)| {
                if table != label {
                    return None;
                }
                let value = self.equality(field)?;
                let schema = self.graph.tables.get(table)?;
                let ty = &schema.fields.iter().find(|f| f.name == field)?.ty;
                let valid = match ty.as_str() {
                    "STRING" => value.is_string(),
                    "INT64" => value.is_i64(),
                    "BOOLEAN" => value.is_boolean(),
                    _ => false,
                };
                valid.then_some((count.div_ceil(distinct.max(1)), field, value))
            })
            .min_by_key(|(estimate, field, _)| (*estimate, *field));
        match candidate {
            Some((estimated, field, value)) => StreamAccess::Property {
                label,
                field,
                value,
                estimated,
            },
            None => StreamAccess::Scan(Some(label)),
        }
    }

    /// Explain the same access choice and bounded operators as execution,
    /// without reading records or disclosing parameter values.
    pub fn explain(
        &self,
        access: StreamAccess<'_>,
        indexed: bool,
        nodes: u64,
        edges: u64,
        budget: &Budget,
    ) -> Result<Output> {
        let mut output = Output {
            columns: vec!["operator".into(), "detail".into(), "estimatedReads".into()],
            rows: Vec::new(),
        };
        let step = |operator: &str, detail: &str, estimate: Option<u64>| -> Result<()> {
            budget.charge(
                operator
                    .len()
                    .saturating_add(detail.len())
                    .saturating_add(96),
            )?;
            output
                .rows
                .push(vec![json!(operator), json!(detail), json!(estimate)]);
            Ok(())
        };
        self.describe(access, indexed, nodes, edges, step)?;
        Ok(output)
    }

    /// Describe the physical operators without running or charging a second
    /// statement. Only the initial access and its hops visit storage.
    pub fn describe(
        &self,
        access: StreamAccess<'_>,
        indexed: bool,
        nodes: u64,
        edges: u64,
        mut step: impl FnMut(&str, &str, Option<u64>) -> Result<()>,
    ) -> Result<()> {
        if self.take == 0 {
            step("Empty", "", Some(0))?;
            return Ok(());
        }
        match access {
            StreamAccess::Scan(label) => step("NodeScan", label.unwrap_or("*"), Some(nodes))?,
            StreamAccess::Primary(label, _) if indexed => step("PrimaryKeySeek", label, Some(1))?,
            StreamAccess::Primary(label, _) => step("PrimaryKeyScan", label, Some(nodes))?,
            StreamAccess::Property {
                label,
                field,
                estimated,
                ..
            } => step("PropertySeek", &format!("{label}.{field}"), Some(estimated))?,
        }
        for hop in self.root.iter().flat_map(|r| &r.hops) {
            let detail = if hop.direction == Direction::Out {
                "out"
            } else {
                "in"
            };
            if indexed {
                step("AdjacencySeek", detail, None)?
            } else {
                step("EdgeScan", detail, Some(edges))?
            }
        }
        step(self.plan.name(), "", None)?;
        let p = self.plan.projection;
        if !p.order.is_empty() {
            step("TopK", "", None)?;
        }
        if p.skip.is_some() || p.limit.is_some() {
            step("Slice", "", None)?;
        }
        Ok(())
    }

    pub fn direction(&self, depth: usize) -> Option<Direction> {
        self.root.as_ref()?.hops.get(depth).map(|h| h.direction)
    }

    pub fn accepts_hop(&self, depth: usize, edge: &Value, node: &Value) -> bool {
        self.root
            .as_ref()
            .and_then(|r| r.hops.get(depth))
            .is_some_and(|h| {
                compatible(edge, &h.label, &h.edge_props)
                    && h.intermediate
                        .as_ref()
                        .is_none_or(|(label, props)| compatible(node, label, props))
            })
    }

    /// Pass a lazy source of checked candidate nodes from the bound snapshot.
    /// The source accounts for record decoding, this plan for filtering and output.
    pub fn project<I>(&self, budget: &Budget, source: impl FnOnce() -> Result<I>) -> Result<Output>
    where
        I: Iterator<Item = Result<Value>>,
    {
        let mut output = Output::default();
        self.project_batches(budget, source, usize::MAX, |batch| {
            output = batch;
            Ok(())
        })?;
        Ok(output)
    }

    /// Deliver checked rows in bounded batches. A consumer failure or
    /// cancellation stops traversal before the following record. Success
    /// with no matches still delivers the column names in an empty batch.
    pub fn project_batches<I>(
        &self,
        budget: &Budget,
        source: impl FnOnce() -> Result<I>,
        batch_rows: usize,
        consume: impl FnMut(Output) -> Result<()>,
    ) -> Result<()>
    where
        I: Iterator<Item = Result<Value>>,
    {
        self.project_observed(budget, source, batch_rows, consume, |_| {})
    }

    /// Same execution loop as ordinary batches, with statement-local progress.
    pub fn project_observed<I>(
        &self,
        budget: &Budget,
        source: impl FnOnce() -> Result<I>,
        batch_rows: usize,
        mut consume: impl FnMut(Output) -> Result<()>,
        observe: impl Fn(StreamEvent),
    ) -> Result<()>
    where
        I: Iterator<Item = Result<Value>>,
    {
        budget.check()?;
        if batch_rows == 0 {
            return Err(Error::new("bind", "batch_rows must be positive"));
        }
        let projection = self.plan.projection;
        let columns: Vec<_> = projection.items.iter().map(|(_, k)| k.clone()).collect();
        let mut sent = false;
        let mut send = |batch: Output| {
            budget.check()?;
            if sent {
                // Only the first header is included in the original
                // materialized-output contract. Meter repeated copies.
                let header = batch.columns.iter().fold(0usize, |n, c| {
                    n.saturating_add(c.len())
                        .saturating_add(size_of::<String>())
                });
                budget.charge(header)?;
            }
            consume(batch)?;
            sent = true;
            budget.check()
        };
        let matches = |node: &Value| -> Result<bool> {
            if !compatible(node, &self.target.label, &self.props) {
                return Ok(false);
            }
            if let Some(p) = &self.plan.predicate
                && p.evaluate(node, budget)? != Some(true)
            {
                return Ok(false);
            }
            observe(StreamEvent::Matched);
            Ok(true)
        };
        let (skip, take) = (self.skip, self.take);
        match &self.plan.scan {
            Scan::Edges(_) => Err(unsupported()),
            Scan::Nodes(_) | Scan::NonNull(..) => {
                let mut count = 0;
                for entry in source()? {
                    let node = entry?;
                    if matches(&node)?
                        && !matches!(&self.plan.scan, Scan::NonNull(_, key) if node[*key].is_null())
                    {
                        count += 1;
                    }
                }
                let batch = count_output(count, columns, budget)?;
                observe(StreamEvent::Produced);
                send(batch)
            }
            Scan::Project(_, keys) => {
                let mut rows = Vec::new();
                if take == 0 {
                    return send(Output { columns, rows });
                }
                // Never reserve based on an unchecked user-supplied batch size.
                let mut emitted = 0usize;
                let mut push = |row| -> Result<()> {
                    observe(StreamEvent::Produced);
                    rows.push(row);
                    emitted += 1;
                    if rows.len() == batch_rows {
                        send(Output {
                            columns: columns.clone(),
                            rows: std::mem::take(&mut rows),
                        })?;
                    }
                    Ok(())
                };
                if keys.is_empty() {
                    let mut remaining = skip;
                    let mut left = take;
                    for entry in source()? {
                        let node = entry?;
                        if !matches(&node)? {
                            continue;
                        }
                        if remaining > 0 {
                            remaining -= 1;
                            continue;
                        }
                        push(project_node(projection, &node, budget)?)?;
                        left -= 1;
                        // Never peek beyond this page.
                        if left == 0 {
                            break;
                        }
                    }
                } else {
                    let mut window = order::Window::with_capacity(
                        projection,
                        &columns,
                        skip,
                        skip.saturating_add(take),
                    );
                    for entry in source()? {
                        let node = entry?;
                        if matches(&node)? {
                            let values = project_node(projection, &node, budget)?;
                            window.push_with(values, budget, |expr| {
                                let Expr::Property(_, key) = expr else {
                                    return Err(unsupported());
                                };
                                Ok(node[key].clone())
                            })?;
                        }
                    }
                    for row in window.finish_page(skip, take, budget)? {
                        push(row)?;
                    }
                }
                if emitted == 0 || !rows.is_empty() {
                    send(Output { columns, rows })?;
                }
                budget.check()
            }
        }
    }
}

/// Execute a bound node scan or a directed one-hop scan rooted at an exact
/// primary key. Both readers must share the catalogue's snapshot. The latter
/// supplies checked (edge, neighbor) pairs in ascending edge identity order.
pub fn read_match_stream<I, J>(
    mut stmt: Statement,
    catalogue: &Graph,
    params: &Params,
    budget: &Budget,
    nodes: impl FnOnce(Option<(&str, &Value)>) -> Result<I>,
    neighbors: impl FnOnce(&str, &Value, Direction) -> Result<J>,
) -> Result<Output>
where
    I: Iterator<Item = Result<Value>>,
    J: Iterator<Item = Result<(Value, Value)>>,
{
    let plan = StreamMatch::compile(&mut stmt, catalogue, params, budget)?;
    if let Some(root) = &plan.root {
        // The legacy callback accepts only the first (primary-key) root.
        let [step] = root.hops.as_slice() else {
            return Err(unsupported());
        };
        return plan.project(budget, || {
            Ok(
                neighbors(&root.label, &root.key, step.direction)?.filter_map(
                    |entry| match entry {
                        Ok((edge, node)) => plan.accepts_hop(0, &edge, &node).then_some(Ok(node)),
                        Err(e) => Some(Err(e)),
                    },
                ),
            )
        });
    }
    plan.project(budget, || nodes(plan.primary()))
}

// Normalize only the bound plan we own. Its remaining node recognizer rejects
// predicates, sort keys and projections referring to removed variables.
fn take_hops<'a>(
    stmt: &mut Statement,
    catalogue: &Graph,
    params: &'a Params,
    budget: &Budget,
) -> Result<Option<Root<'a>>> {
    let Statement::Query(clauses) = stmt else {
        return Ok(None);
    };
    let [
        Clause::Match {
            patterns,
            optional: false,
            ..
        },
        Clause::Return(_),
    ] = clauses.as_mut_slice()
    else {
        return Ok(None);
    };
    let [pattern] = patterns.as_mut_slice() else {
        return Ok(None);
    };
    if pattern.hops.is_empty() {
        return Ok(None);
    }
    if pattern.var.is_some() || pattern.hops.len() > 2 {
        return Err(unsupported());
    }
    let mut names = std::collections::BTreeSet::new();
    names.extend(pattern.start.var.as_deref());
    for (rel, node) in &pattern.hops {
        if rel.range.is_some()
            || rel.direction == Direction::Both
            || rel
                .var
                .iter()
                .chain(&node.var)
                .any(|name| !names.insert(name.as_str()))
            || rel
                .props
                .iter()
                .chain(&node.props)
                .any(|(_, e)| !matches!(e, Expr::Literal(_) | Expr::Param(_)))
        {
            return Err(unsupported());
        }
    }
    let mut chain = std::mem::take(&mut pattern.hops);
    let (last, end) = chain.pop().ok_or_else(unsupported)?;
    let root = std::mem::replace(&mut pattern.start, end);
    let label = root.label.ok_or_else(unsupported)?;
    let [(name, expr)] = <[_; 1]>::try_from(root.props).map_err(|_| unsupported())?;
    if catalogue
        .tables
        .get(&label)
        .and_then(|s| s.primary_key.as_ref())
        != Some(&name)
    {
        return Err(unsupported());
    }
    let key = match expr {
        Expr::Literal(v) => Cow::Owned(v),
        Expr::Param(k) => Cow::Borrowed(params.get(&k).ok_or_else(unsupported)?),
        _ => return Err(unsupported()),
    };
    let mut hops = Vec::new();
    let step = |rel: RelPattern, intermediate| -> Result<Hop> {
        Ok(Hop {
            direction: rel.direction,
            label: rel.label,
            edge_props: expr::props_with_budget(&rel.props, &Row::new(), params, budget)?,
            intermediate,
        })
    };
    if let Some((first, middle)) = chain.pop() {
        let props = expr::props_with_budget(&middle.props, &Row::new(), params, budget)?;
        hops.push(step(first, Some((middle.label, props)))?);
    }
    hops.push(step(last, None)?);
    Ok(Some(Root { label, key, hops }))
}
