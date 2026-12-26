//! 定长遍历在一条模式内借用快照实体。每层保留邻接迭代器和绑定长度，
//! 回溯时截断本层新增绑定。完整匹配后才复制命名变量并作为行输出。
//! 工作栈和绑定槽按模式长度分配，跨起点复用。输出仍按子句物化。
//!
//! 适用范围为展开后至多 64 跳的定长链，支持匿名正定长 WALK 段。
//! 边与终点属性只能使用字面量或参数。命名路径、变长关系列表、动态
//! 属性与其他路径模式交给通用遍历。两条分支都由上层完整执行 WHERE
//! 与 OPTIONAL MATCH。见 tests/traversal_perf.rs 的对照查询和预算用例。

use super::*;

type Step<'p> = (&'p RelPattern, Option<&'p NodePattern>);
type Binding<'p, 'g> = (&'p str, &'g Value);

fn reserve<T>(budget: &Budget, capacity: usize) -> Result<Vec<T>> {
    budget.charge(capacity * size_of::<T>())?;
    Ok(Vec::with_capacity(capacity))
}

// Variable-dependent expressions must still run at their original point in
// the generic executor, including when a preceding expansion produces no rows.
pub(super) fn static_value<'a>(expr: &'a Expr, params: &'a Params) -> Option<&'a Value> {
    match expr {
        Expr::Literal(value) => Some(value),
        Expr::Param(name) => params.get(name),
        _ => None,
    }
}

pub(super) fn accepts(
    entity: &Value,
    label: &Option<String>,
    props: &[(String, Expr)],
    params: &Params,
) -> bool {
    label
        .as_ref()
        .is_none_or(|name| entity["_label"].as_str() == Some(name))
        && props.iter().all(|(key, expr)| {
            static_value(expr, params).is_some_and(|v| property_matches(entity, key, v))
        })
}

fn steps<'p>(
    pattern: &'p Pattern,
    params: &Params,
    budget: &Budget,
) -> Result<Option<Vec<Step<'p>>>> {
    if pattern.var.is_some() {
        return Ok(None);
    }
    // Bound the auxiliary stack independently of user-provided range limits.
    // Larger ranges, path objects and relationship lists use the general path.
    let mut len = 0;
    for (rel, node) in &pattern.hops {
        let width = match &rel.range {
            None => 1,
            Some(r)
                if r.mode == Mode::Walk
                    && r.max == Some(r.min)
                    && r.min > 0
                    && rel.var.is_none() =>
            {
                r.min
            }
            _ => return Ok(None),
        };
        if width > 64 - len
            || rel
                .props
                .iter()
                .chain(&node.props)
                .any(|(_, expr)| static_value(expr, params).is_none())
        {
            return Ok(None);
        }
        len += width;
    }
    let mut steps = reserve(budget, len)?;
    for (rel, node) in &pattern.hops {
        if let Some(r) = &rel.range {
            // Intermediate nodes of an exact range have no endpoint predicate.
            steps.extend(std::iter::repeat_n((rel, None), r.min - 1));
        }
        steps.push((rel, Some(node)));
    }
    Ok(Some(steps))
}

pub(super) fn bind_ref<'p, 'g>(
    row: &Row,
    bindings: &mut Vec<Binding<'p, 'g>>,
    name: &'p Option<String>,
    value: &'g Value,
) -> bool {
    let Some(name) = name.as_deref() else {
        return true;
    };
    if let Some(bound) = row.get(name) {
        return bound == value;
    }
    if let Some((_, bound)) = bindings.iter().find(|(key, _)| *key == name) {
        return *bound == value;
    }
    bindings.push((name, value));
    true
}

pub(super) fn emit(
    row: &Row,
    bindings: &[Binding<'_, '_>],
    budget: &Budget,
    output: &mut Vec<Row>,
) -> Result<()> {
    let extra = bindings
        .iter()
        .map(|(k, v)| 64 + k.len() + value_cost(v))
        .sum::<usize>();
    budget.charge(row_cost(row) + extra)?;
    let mut matched = row.clone();
    matched.extend(
        bindings
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).clone())),
    );
    output.push(matched);
    Ok(())
}

fn adjacent(graph: &Graph, id: u64, dir: Direction) -> impl Iterator<Item = (&Value, &Value)> {
    graph.neighbors(id, dir).flat_map(move |(edge, target)| {
        // The adjacency index emits a loop once. An undirected pattern can
        // match it in either orientation, even in the middle of a walk.
        let double = dir == Direction::Both && edge["_src"] == edge["_dst"];
        std::iter::repeat_n((edge, target), if double { 2 } else { 1 })
    })
}

type MaybeWalker<W> = Result<Option<W>>;

/// Reuse the same adjacency cursors' storage and binding slots across roots.
/// Every leaf has the same depth, so DFS emits in the former BFS leaf order.
pub(super) fn walker<'p, 'g: 'p>(
    graph: &'g Graph,
    pattern: &'p Pattern,
    row: &'p Row,
    params: &'p Params,
    budget: &'p Budget,
    prefix: Option<usize>,
) -> MaybeWalker<impl FnMut(&'g Value, &mut Vec<Row>) -> Result<()> + 'p> {
    let Some(steps) = steps(pattern, params, budget)? else {
        return Ok(None);
    };
    let cap = prefix.unwrap_or(usize::MAX);
    let mut stack = reserve(budget, steps.len())?;
    let slots = usize::from(pattern.start.var.is_some())
        + pattern
            .hops
            .iter()
            .map(|(r, n)| usize::from(r.var.is_some()) + usize::from(n.var.is_some()))
            .sum::<usize>();
    let mut bindings = reserve(budget, slots)?;
    Ok(Some(move |root: &'g Value, output: &mut Vec<Row>| {
        bindings.clear();
        if output.len() >= cap || !bind_ref(row, &mut bindings, &pattern.start.var, root) {
            return Ok(());
        }
        let Some((first, _)) = steps.first() else {
            return emit(row, &bindings, budget, output);
        };
        stack.push((
            adjacent(graph, identity(root)?, first.direction),
            bindings.len(),
        ));
        while !stack.is_empty() {
            budget.tick(1)?;
            let depth = stack.len() - 1;
            let (neighbors, keep) = &mut stack[depth];
            bindings.truncate(*keep);
            let Some((edge, target)) = neighbors.next() else {
                stack.pop();
                continue;
            };
            let (rel, node) = steps[depth];
            if !accepts(edge, &rel.label, &rel.props, params)
                || !bind_ref(row, &mut bindings, &rel.var, edge)
            {
                continue;
            }
            if let Some(node) = node
                && (!accepts(target, &node.label, &node.props, params)
                    || !bind_ref(row, &mut bindings, &node.var, target))
            {
                continue;
            }
            if let Some((next, _)) = steps.get(depth + 1) {
                stack.push((
                    adjacent(graph, identity(target)?, next.direction),
                    bindings.len(),
                ));
            } else {
                emit(row, &bindings, budget, output)?;
                if output.len() >= cap {
                    stack.clear();
                    break;
                }
            }
        }
        Ok(())
    }))
}
