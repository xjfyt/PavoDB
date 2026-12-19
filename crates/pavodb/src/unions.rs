//! Execute a read-only compound statement against one captured view.
use super::*;
use pavodb_language::UnionMode;
use std::collections::HashMap;
use std::hash::BuildHasher;

pub(super) fn read(
    branches: &[Statement],
    mode: UnionMode,
    graph: &Graph,
    params: &Params,
    budget: &Budget,
) -> Result<Output> {
    if mode == UnionMode::Mixed {
        return Err(Error::new("bind", "cannot mix UNION and UNION ALL"));
    }
    let (plans, mut types) = pavodb_binder::union_plans(branches, graph, params, budget)?;
    let mut output = Output::default();
    let mut seen: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, plan) in plans.into_iter().enumerate() {
        budget.check()?;
        let result = pavodb_execution::read(&plan, graph, params, budget)?;
        if index == 0 {
            output.columns = result.columns;
        }
        for row in result.rows {
            budget.tick(row.len().saturating_add(1))?;
            types.check_row(index, &row)?;
            if mode == UnionMode::Distinct {
                // Keep indices, not a second copy of every path, map and list.
                // Equal hashes must still compare equal across all columns.
                let hash = seen.hasher().hash_one(&row);
                let indices = seen.entry(hash).or_default();
                if indices.iter().any(|&i| output.rows[i] == row) {
                    continue;
                }
                budget.charge(96)?;
                indices.push(output.rows.len());
            }
            budget.charge(size_of::<Vec<Value>>())?;
            output.rows.push(row);
        }
    }
    budget.check()?;
    Ok(output)
}
