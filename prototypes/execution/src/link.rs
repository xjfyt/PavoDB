//! Terminal MATCH by two independent primary keys followed by a single
//! relationship CREATE. Each endpoint can match at most once. Save only
//! IDs and input row offsets between the match and the mutation.
use super::*;

struct Endpoint<'a> {
    name: &'a str,
    table: &'a str,
    key: &'a Expr,
}
struct Link<'a> {
    left: Endpoint<'a>,
    right: Endpoint<'a>,
    reverse: bool,
    label: &'a str,
    props: &'a [(String, Expr)],
}

fn endpoint<'a>(graph: &Graph, p: &'a Pattern) -> Option<Endpoint<'a>> {
    if p.var.is_some() || !p.hops.is_empty() {
        return None;
    }
    let n = &p.start;
    let [(property, key)] = n.props.as_slice() else {
        return None;
    };
    let table = n.label.as_deref()?;
    if graph.tables.get(table)?.primary_key.as_ref()? != property {
        return None;
    }
    Some(Endpoint {
        name: n.var.as_deref()?,
        table,
        key,
    })
}

fn plan<'a>(graph: &Graph, tail: &'a [Clause]) -> Option<Link<'a>> {
    let [
        Clause::Match {
            optional: false,
            filter: None,
            patterns,
        },
        Clause::Create(writes),
    ] = tail
    else {
        return None;
    };
    let [a, b] = patterns.as_slice() else {
        return None;
    };
    let left = endpoint(graph, a)?;
    let right = endpoint(graph, b)?;
    let [p] = writes.as_slice() else { return None };
    let [(r, n)] = p.hops.as_slice() else {
        return None;
    };
    if left.name == right.name
        || p.var.is_some()
        || r.range.is_some()
        || r.direction == Direction::Both
        || r.var.is_some()
        || p.start.label.is_some()
        || n.label.is_some()
        || !p.start.props.is_empty()
        || !n.props.is_empty()
    {
        return None;
    }
    // Do not bypass any expression depending on the matched entities.
    let independent = |expr: &Expr| match expr {
        Expr::Literal(_) | Expr::Param(_) => true,
        Expr::Var(v) | Expr::Property(v, _) => v != left.name && v != right.name,
        _ => false,
    };
    if !independent(left.key)
        || !independent(right.key)
        || !r.props.iter().all(|(_, v)| independent(v))
    {
        return None;
    }
    let (start, end) = (p.start.var.as_deref()?, n.var.as_deref()?);
    let reverse = if start == left.name && end == right.name {
        false
    } else if start == right.name && end == left.name {
        true
    } else {
        return None;
    };
    Some(Link {
        left,
        right,
        reverse: reverse ^ (r.direction == Direction::In),
        label: r.label.as_deref()?,
        props: &r.props,
    })
}

/// Only the initial unit row or a lone UNWIND may precede the terminal pair.
pub fn operator(clauses: &[Clause], graph: &Graph) -> bool {
    eligible(clauses, graph).is_some()
}
fn eligible<'a>(clauses: &'a [Clause], graph: &Graph) -> Option<Link<'a>> {
    match clauses {
        [Clause::Unwind { var, .. }, tail @ ..] => {
            let plan = plan(graph, tail)?;
            (var != plan.left.name && var != plan.right.name).then_some(plan)
        }
        _ => plan(graph, clauses),
    }
}

impl Context<'_> {
    pub(super) fn link(&self, clauses: &[Clause], graph: &mut Graph) -> Result<bool> {
        let Some(link) = eligible(clauses, graph) else {
            return Ok(false);
        };
        let mut input = vec![Row::new()];
        if let Clause::Unwind { expr, var } = &clauses[0] {
            input = self.unwind(input, expr, var)?
        }
        let mut matched = Vec::new();
        for (i, row) in input.iter().enumerate() {
            self.budget.tick(1)?;
            let lookup = |e: &Endpoint| -> Result<Option<u64>> {
                let key = expr::operand(e.key, row, self.params, self.budget)?;
                Ok(graph.lookup_id(e.table, &key))
            };
            if let Some(a) = lookup(&link.left)?
                && let Some(b) = lookup(&link.right)?
            {
                self.budget.charge(size_of::<(usize, u64, u64)>())?;
                matched.push((i, a, b));
            }
        }
        for (i, a, b) in matched {
            self.budget.tick(1)?;
            let props = expr::props_with_budget(link.props, &input[i], self.params, self.budget)?;
            let (src, dst) = if link.reverse { (b, a) } else { (a, b) };
            let id = graph.insert_edge_id(link.label, src, dst, props)?;
            self.budget.charge(value_cost(&graph.edges[&id]))?;
        }
        self.budget.check()?;
        Ok(true)
    }
}
