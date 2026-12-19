use super::data::check;
use super::graph::{Spec, score};
use super::samples::{measure, summarize};
use super::{ensure, options};
use pavodb::{Budget, Direction, DiskQuery, Params, RecordReader, Result, Value, json};
use std::path::Path;
use std::time::Instant;

const POINT: &str = "MATCH (v:V {id:$id}) RETURN v.id AS id, v.score AS score";
const TWO: &str = "MATCH (:V {id:1})-[:E]->(:V)-[:E]->(v:V) RETURN v.id AS id LIMIT 100";
const STEPS: usize = 10_000;
const BYTES: usize = 4 << 20;

fn budget() -> Budget {
    Budget::new(STEPS, BYTES)
}

fn params(id: u64) -> Params {
    Params::from_iter([("id".into(), json!(id))])
}

pub fn reopen(path: &Path, spec: Spec, samples: usize) -> Result<Value> {
    let options = options()?;
    Ok(summarize(json!({"reopen":measure(samples, |_, _| {
        let reader = RecordReader::open_with_options(path, options)?;
        check(&reader, spec)?;
        Ok(None)
    })})))
}

pub fn read(path: &Path, spec: Spec, samples: usize) -> Result<Value> {
    let opened = Instant::now();
    let reader = RecordReader::open_with_options(path, options()?)?;
    let open_ms = opened.elapsed().as_secs_f64() * 1000.0;
    check(&reader, spec)?;
    let page = measure(samples, |i, start| {
        let offset = (i as u64 * 100) % spec.hub;
        let after = if offset == 0 { 0 } else { spec.nodes + offset };
        let mut first = None;
        let mut count = 0;
        let budget = budget();
        for entry in reader
            .checked_neighbors(1, Direction::Out, after, &budget)?
            .take(100)
        {
            let (edge, other) = entry?;
            first.get_or_insert_with(|| start.elapsed());
            count += 1;
            let position = offset + count;
            let target = spec.endpoints(position).1;
            ensure(
                edge["_id"] == spec.nodes + position
                    && edge["_src"] == 1
                    && edge["_dst"] == target
                    && other["id"] == target
                    && other["score"] == score(target),
                "incorrect hub page or keyset continuation",
            )?;
        }
        ensure(count == 100, "short hub page")?;
        Ok(first)
    });
    drop(reader);

    let opened = Instant::now();
    let disk = DiskQuery::open_with_options(path, options()?)?;
    let disk_open_ms = opened.elapsed().as_secs_f64() * 1000.0;
    let point = measure(samples, |i, start| {
        let id = (i as u64 * 7919 + 42) % spec.nodes + 1;
        let answer = disk.execute(POINT, params(id), &budget())?;
        let first = start.elapsed();
        ensure(
            answer.columns == ["id", "score"] && answer.rows == [[json!(id), json!(score(id))]],
            "incorrect primary key hit",
        )?;
        Ok(Some(first))
    });
    let miss = measure(samples, |i, _| {
        let answer = disk.execute(POINT, params(spec.nodes + 1 + i as u64), &budget())?;
        ensure(
            answer.columns == ["id", "score"] && answer.rows.is_empty(),
            "incorrect key miss",
        )?;
        Ok(None)
    });
    // 1 -> 2 occurs twice, then 1 -> 3..100. Each middle node reaches
    // exactly one target, so the first 100 output rows visit 200 edges.
    let expected = (1..=100)
        .map(|i| {
            let middle = i.max(2);
            [json!(spec.endpoints(spec.hub + middle - 1).1)]
        })
        .collect::<Vec<_>>();
    let two = measure(samples, |_, start| {
        let mut first = None;
        let mut count = 0;
        disk.execute_batches(TWO, Params::new(), &budget(), 1, |batch| {
            first.get_or_insert_with(|| start.elapsed());
            ensure(
                batch.columns == ["id"]
                    && batch.rows.len() == 1
                    && count < expected.len()
                    && batch.rows[0] == expected[count],
                "incorrect two-hop path, result order or multiplicity",
            )?;
            count += 1;
            Ok(())
        })?;
        ensure(count == expected.len(), "short two-hop page")?;
        Ok(first)
    });
    let over_budget = measure(samples, |_, _| {
        let answer = disk.execute(TWO, Params::new(), &Budget::new(10, BYTES));
        ensure(
            matches!(answer, Err(e) if e.stage=="budget"),
            "expected bounded failure",
        )?;
        Ok(None)
    });
    let cancel = measure(samples, |_, _| {
        let budget = budget();
        let mut delivered = 0;
        let answer = disk.execute_batches(
            "MATCH (v:V) RETURN v.id AS id",
            Params::new(),
            &budget,
            16,
            |batch| {
                delivered += batch.rows.len();
                budget.cancel();
                Ok(())
            },
        );
        ensure(
            delivered == 16 && matches!(answer, Err(e) if e.stage=="cancelled"),
            "expected cancellation after one provisional batch",
        )?;
        Ok(None)
    });
    let mut report = summarize(json!({
        "point":point, "missing":miss, "hubPage":page, "twoHop":two,
        "expectedBudgetError":over_budget, "expectedCancellation":cancel,
    }));
    let scan = Instant::now();
    let answer = disk.execute(
        "MATCH (v:V) RETURN count(*) AS total",
        Params::new(),
        &Budget::new(usize::MAX, usize::MAX),
    )?;
    ensure(
        answer.columns == ["total"] && answer.rows == [[json!(spec.nodes)]],
        "full scan count mismatch",
    )?;
    report["fullNodeCountMs"] = json!(scan.elapsed().as_secs_f64() * 1000.0);
    report["recordOpenMs"] = json!(open_ms);
    report["diskOpenMs"] = json!(disk_open_ms);
    report["queryBudget"] = json!({"steps":STEPS, "bytes":BYTES, "overLimitSteps":10});
    report["twoHop"] = json!({"expectedEdgeVisits":200, "limit":100, "batch":1});
    Ok(report)
}
