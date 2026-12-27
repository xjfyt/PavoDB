//! Fused scans over snapshot records. Only expressions without data-dependent
//! failures can bypass row construction or stop early at a page boundary.
use super::*;
use expr::order;

mod predicate;
mod stream;
use predicate::Predicate;
pub use stream::{StreamAccess, StreamEvent, StreamMatch, read_match_stream};

struct Plan<'a> {
    projection: &'a Projection,
    scan: Scan<'a>,
    predicate: Option<Predicate<'a>>,
}

impl Plan<'_> {
    fn name(&self) -> &'static str {
        match (&self.scan, self.predicate.is_some()) {
            (Scan::Nodes(_), true) => "FilteredNodeCount",
            (Scan::Nodes(_), false) => "NodeCount",
            (Scan::NonNull(..), true) => "FilteredNonNullCount",
            (Scan::NonNull(..), false) => "NonNullCount",
            (Scan::Edges(_), _) => "EdgeCount",
            (Scan::Project(..), true) => "FilteredNodeProjection",
            (Scan::Project(..), false) => "NodeProjection",
        }
    }
}

enum Scan<'a> {
    Nodes(Option<&'a str>),
    NonNull(Option<&'a str>, &'a str),
    Edges(&'a Pattern),
    Project(Option<&'a str>, Vec<(&'a str, bool)>),
}
enum Source<'a> {
    Snapshot(&'a Graph, &'a Params),
    // Directed expansions have already been checked and will be consumed
    // by the reader. Only the terminal node is in scope for this scan.
    Stream(&'a Params, &'a NodePattern),
    Unknown,
}
fn select<'a>(clauses: &'a [Clause], source: Source<'a>) -> Option<Plan<'a>> {
    let [
        Clause::Match {
            patterns,
            optional: false,
            filter,
        },
        Clause::Return(p),
    ] = clauses
    else {
        return None;
    };
    let [pat] = patterns.as_slice() else {
        return None;
    };
    let (start, hops) = match source {
        Source::Stream(_, target) => (target, &[][..]),
        _ => (&pat.start, pat.hops.as_slice()),
    };
    if pat.var.is_some()
        || (!start.props.is_empty() && !matches!(source, Source::Stream(..)))
        || p.distinct
        || p.filter.is_some()
    {
        return None;
    }
    let predicate = if let Some(filter) = filter {
        if !hops.is_empty() {
            return None;
        }
        // The in-memory planner delegates exact lookups to traversal.
        // Streaming scans resolve primary keys against their own reader.
        let params = match source {
            Source::Snapshot(graph, params)
                if start_operator(graph, start, Some(filter), params) == "Match" =>
            {
                params
            }
            Source::Stream(params, _) => params,
            _ => return None,
        };
        Some(Predicate::compile(filter, start, params)?)
    } else {
        None
    };
    let plan = |scan| {
        Some(Plan {
            projection: p,
            scan,
            predicate,
        })
    };
    let label = start.label.as_deref();
    if let [(Expr::Call(name, args), _)] = p.items.as_slice()
        && name.eq_ignore_ascii_case("count")
        && p.skip.is_none()
        && p.limit.is_none()
        && p.order.is_empty()
    {
        let [arg] = args.as_slice() else { return None };
        let matches_var =
            |var: &Option<String>| matches!(arg,Expr::Var(v) if Some(v)==var.as_ref());
        let all = matches!(arg, Expr::Star) || matches_var(&start.var);
        let scan = match hops {
            [] if all => Scan::Nodes(label),
            [] => {
                let Expr::Property(v, key) = arg else {
                    return None;
                };
                if start.var.as_ref() != Some(v) {
                    return None;
                }
                Scan::NonNull(label, key)
            }
            [(rel, end)]
                if rel.range.is_none()
                    && rel.props.is_empty()
                    && end.props.is_empty()
                    && (all || matches_var(&rel.var) || matches_var(&end.var))
                    && (start.var.is_none() || start.var != end.var)
                    && (rel.var.is_none() || (rel.var != start.var && rel.var != end.var)) =>
            {
                Scan::Edges(pat)
            }
            _ => return None,
        };
        return plan(scan);
    }
    let var = start.var.as_ref()?;
    if !hops.is_empty()
        || p.items.is_empty()
        || !p
            .items
            .iter()
            .all(|(e, _)| matches!(e,Expr::Var(v)|Expr::Property(v,_) if v==var))
    {
        return None;
    }
    // ORDER BY sees projected aliases before input variables. In particular
    // RETURN v.score AS v ORDER BY v sorts scores, not whole nodes. Resolve
    // node aliases separately so a shadowed input name is never reused.
    let binding = |name: &str| {
        p.items
            .iter()
            .rev()
            .find(|(_, alias)| alias == name)
            .map(|(expr, _)| expr)
    };
    let mut keys = Vec::with_capacity(p.order.len());
    for (expr, desc) in &p.order {
        let key = match expr {
            Expr::Var(name) => {
                let Expr::Property(_, key) = binding(name)? else {
                    return None;
                };
                key
            }
            Expr::Property(name, key) => match binding(name) {
                Some(Expr::Var(_)) => key,
                None if name == var => key,
                _ => return None,
            },
            _ => return None,
        };
        keys.push((key.as_str(), *desc));
    }
    plan(Scan::Project(label, keys))
}

/// Context-free recognizer. Filtered scans require checking for an
/// alternative index access path on the actual bound snapshot.
pub fn scan_operator(clauses: &[Clause]) -> Option<&'static str> {
    Some(select(clauses, Source::Unknown)?.name())
}

pub fn scan_operator_with_context(
    clauses: &[Clause],
    graph: &Graph,
    params: &Params,
) -> Option<&'static str> {
    Some(select(clauses, Source::Snapshot(graph, params))?.name())
}

fn has_label(entity: &Value, label: Option<&str>) -> bool {
    label.is_none_or(|l| entity["_label"].as_str() == Some(l))
}

fn edge_count(g: &Graph, pat: &Pattern, budget: &Budget) -> Result<usize> {
    let (r, end) = &pat.hops[0];
    let (left, right) = (pat.start.label.as_deref(), end.label.as_deref());
    if r.label.is_none() && left.is_none() && right.is_none() {
        return Ok(g.edges.len() * if r.direction == Direction::Both { 2 } else { 1 });
    }
    // The declared endpoint set may prove an orientation without either
    // random node lookup. Multi-pair tables still need record-level checks.
    let fixed = r
        .label
        .as_ref()
        .and_then(|l| g.tables.get(l))
        .and_then(|s| {
            let [(a, b)] = s.endpoints.as_slice() else {
                return None;
            };
            Some((a.as_str(), b.as_str()))
        });
    if let Some(label) = r.label.as_deref()
        && (fixed.is_some() || (left.is_none() && right.is_none()))
    {
        let accepts = |a: Option<&str>, b: Option<&str>| {
            fixed.is_none_or(|(src, dst)| a.is_none_or(|l| l == src) && b.is_none_or(|l| l == dst))
        };
        let forward = r.direction != Direction::In && accepts(left, right);
        let reverse = r.direction != Direction::Out && accepts(right, left);
        return Ok(
            g.edges.label_count(label, budget)? * (usize::from(forward) + usize::from(reverse))
        );
    }
    let mut count = 0;
    for edge in g.edges.values() {
        budget.tick(1)?;
        if !has_label(edge, r.label.as_deref()) {
            continue;
        }
        let accepts = |a: Option<&str>, b: Option<&str>| {
            let check = |key: &str, label: Option<&str>| {
                label.is_none()
                    || edge[key]
                        .as_u64()
                        .and_then(|i| g.nodes.get(&i))
                        .is_some_and(|v| has_label(v, label))
            };
            check("_src", a) && check("_dst", b)
        };
        if r.direction != Direction::In && accepts(left, right) {
            count += 1
        }
        if r.direction != Direction::Out && accepts(right, left) {
            count += 1
        }
    }
    Ok(count)
}

fn project_node(proj: &Projection, node: &Value, budget: &Budget) -> Result<Vec<Value>> {
    let mut vals = Vec::with_capacity(proj.items.len());
    for (expr, _) in &proj.items {
        let v = if let Expr::Property(_, key) = expr {
            &node[key]
        } else {
            node
        };
        budget.charge(value_cost(v).saturating_add(32))?;
        vals.push(v.clone());
    }
    Ok(vals)
}

pub(super) fn execute(
    clauses: &[Clause],
    g: &Graph,
    params: &Params,
    budget: &Budget,
) -> Result<Option<Output>> {
    let Some(Plan {
        projection: proj,
        scan,
        predicate,
    }) = select(clauses, Source::Snapshot(g, params))
    else {
        return Ok(None);
    };
    budget.tick(1)?;
    let columns: Vec<_> = proj.items.iter().map(|(_, k)| k.clone()).collect();
    let accepts = |node: &Value| match &predicate {
        Some(p) => Ok(p.evaluate(node, budget)? == Some(true)),
        None => Ok(true),
    };
    let count_matching = |label: Option<&str>, key: Option<&str>| -> Result<usize> {
        let mut n = 0;
        for node in g.nodes.values() {
            budget.tick(1)?;
            if has_label(node, label) && accepts(node)? && key.is_none_or(|k| !node[k].is_null()) {
                n += 1;
            }
        }
        Ok(n)
    };
    let count = match scan {
        Scan::Nodes(label) if predicate.is_none() => g.node_count(label),
        Scan::Nodes(label) => count_matching(label, None)?,
        Scan::NonNull(label, key) => count_matching(label, Some(key))?,
        Scan::Edges(pat) => edge_count(g, pat, budget)?,
        Scan::Project(label, keys) => {
            // The binder guarantees row-independent bounds. Only total predicates
            // and direct projections can skip evaluating discarded rows.
            let (skip, take) = order::bounds(proj, params, budget)?;
            let mut rows = Vec::new();
            let mut emit = |node: &Value| -> Result<()> {
                rows.push(project_node(proj, node, budget)?);
                Ok(())
            };
            if keys.is_empty() {
                let mut skip = skip;
                let mut take = take;
                for node in g.nodes.values() {
                    if take == 0 {
                        break;
                    }
                    budget.tick(1)?;
                    if !has_label(node, label) || !accepts(node)? {
                        continue;
                    }
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    emit(node)?;
                    take -= 1;
                }
            } else {
                for node in order::node_page(g, label, &keys, skip, take, budget, accepts)? {
                    emit(node)?;
                }
            }
            budget.check()?;
            return Ok(Some(Output { columns, rows }));
        }
    };
    Ok(Some(count_output(count, columns, budget)?))
}

fn count_output(count: usize, columns: Vec<String>, budget: &Budget) -> Result<Output> {
    let v = json!(count);
    budget.charge(value_cost(&v) + 32)?;
    Ok(Output {
        columns,
        rows: vec![vec![v]],
    })
}
