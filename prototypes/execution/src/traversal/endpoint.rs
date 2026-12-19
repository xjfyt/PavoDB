//! A selective endpoint can seed a fixed hop when the written start node
//! would otherwise require a full graph scan. Reorder borrowed hits before
//! materializing them so LIMIT and subsequent writes see forward scan order.
use super::*;

enum Key<'a> {
    Bound(&'a Value),
    Primary(&'a str, &'a Value),
    Identity(u64),
}

pub(super) struct Plan<'a> {
    start: &'a NodePattern,
    rel: &'a RelPattern,
    end: &'a NodePattern,
    key: Key<'a>,
}

pub(super) fn plan<'a>(
    g: &Graph,
    pattern: &'a Pattern,
    filter: Option<&'a Expr>,
    params: &'a Params,
    row: &'a Row,
) -> Option<Plan<'a>> {
    let [(rel, end)] = pattern.hops.as_slice() else {
        return None;
    };
    if pattern.var.is_some()
        || rel.range.is_some()
        || rel
            .props
            .iter()
            .chain(&end.props)
            .any(|(_, expr)| fixed::static_value(expr, params).is_none())
    {
        return None;
    }
    let equality = |pk| seek_key(filter?, end.var.as_deref()?, pk, params, row);
    let key = if let Some(bound) = end.var.as_ref().and_then(|var| row.get(var)) {
        Key::Bound(bound)
    } else if let Some(label) = end.label.as_deref()
        && let Some(pk) = g.tables.get(label)?.primary_key.as_deref()
        && let Some(value) = end
            .props
            .iter()
            .find(|(name, _)| name == pk)
            .and_then(|(_, expr)| fixed::static_value(expr, params))
            .or_else(|| equality(Some(pk)))
    {
        Key::Primary(label, value)
    } else {
        Key::Identity(equality(None)?.as_u64()?)
    };
    Some(Plan {
        start: &pattern.start,
        rel,
        end,
        key,
    })
}

struct Hit<'g> {
    order: (u64, bool, u64),
    root: &'g Value,
    edge: &'g Value,
}

impl Plan<'_> {
    pub(super) fn operator(&self) -> &'static str {
        match self.key {
            Key::Primary(..) => "EndpointPrimaryKeySeek",
            Key::Identity(_) | Key::Bound(_) => "EndpointIdentitySeek",
        }
    }

    pub(super) fn expand(
        self,
        ctx: &Context<'_>,
        graph: &Graph,
        row: &Row,
        props: &Props,
        output: &mut Vec<Row>,
    ) -> Result<()> {
        let Self {
            start,
            rel,
            end,
            key,
        } = self;
        let budget = ctx.budget;
        let endpoint = match key {
            Key::Primary(label, value) => graph.lookup(label, value),
            Key::Identity(id) => graph.nodes.get(&id),
            // A bound NULL from an earlier OPTIONAL MATCH cannot match.
            Key::Bound(v) => v["_id"]
                .as_u64()
                .and_then(|id| graph.nodes.get(&id))
                .filter(|current| *current == v),
        };
        let Some(target) = endpoint else {
            return Ok(());
        };
        if !fixed::accepts(target, &end.label, &end.props, ctx.params) {
            return Ok(());
        }
        let reverse = match rel.direction {
            Direction::In => Direction::Out,
            Direction::Out => Direction::In,
            Direction::Both => Direction::Both,
        };
        let target_id = identity(target)?;
        let mut hits = Vec::new();
        for (edge, root) in graph.neighbors(target_id, reverse) {
            budget.tick(1)?;
            if !compatible(root, &start.label, props)
                || !fixed::accepts(edge, &rel.label, &rel.props, ctx.params)
            {
                continue;
            }
            let id = identity(root)?;
            if start.var.is_some() && start.var == end.var && id != target_id {
                continue;
            }
            if hits.len() == hits.capacity() {
                let growth = hits.capacity().max(4);
                budget.charge(growth.saturating_mul(size_of::<Hit>()))?;
                hits.try_reserve_exact(growth)
                    .map_err(|_| Error::new("budget", "endpoint candidates exhausted"))?;
            }
            // Forward expansion visits each root's outgoing adjacency before
            // its incoming adjacency. Each adjacency is ordered by edge id.
            hits.push(Hit {
                order: (id, edge["_src"] != id, identity(edge)?),
                root,
                edge,
            });
        }
        if hits.is_empty() {
            return Ok(());
        }
        budget.tick(hits.len())?;
        hits.sort_unstable_by_key(|hit| hit.order);
        budget.charge(3 * size_of::<(&str, &Value)>())?;
        let mut bindings = Vec::with_capacity(3);
        for hit in hits {
            budget.tick(1)?;
            bindings.clear();
            if !fixed::bind_ref(row, &mut bindings, &start.var, hit.root)
                || !fixed::bind_ref(row, &mut bindings, &rel.var, hit.edge)
                || !fixed::bind_ref(row, &mut bindings, &end.var, target)
            {
                continue;
            }
            fixed::emit(row, &bindings, budget, output)?;
            // The adjacency index only stores one entry for a self-loop.
            if rel.direction == Direction::Both && hit.order.0 == target_id {
                budget.tick(1)?;
                fixed::emit(row, &bindings, budget, output)?;
            }
        }
        Ok(())
    }
}
