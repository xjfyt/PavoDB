//! Compile this same probe against each revision's pavodb rlib (439673d or later).
//! Times whole batches. Fixture setup, checks and budget metering are untimed.
#![forbid(unsafe_code)]

use pavodb::{Budget, Database, Output, Params, Prepared, Result, Session, Value, json};
use std::hint::black_box;
use std::time::Instant;

const ROUNDS: usize = 8;
const USAGE: &str = "usage: query_probe prepare|execute|reads|page";

#[derive(Clone, Copy)]
enum Action {
    Prepare,
    Execute,
    Run,
}

struct Case {
    name: &'static str,
    action: Action,
    iterations: usize,
    query: String,
    args: Params,
    expected: Output,
}

fn column(name: &str, values: impl IntoIterator<Item = Value>) -> Output {
    Output {
        columns: vec![name.to_owned()],
        rows: values.into_iter().map(|v| vec![v]).collect(),
    }
}

fn scalars(action: Action) -> Vec<Case> {
    let long = "x".repeat(256);
    let item = |name, query, iterations, args, value| Case {
        name,
        action,
        iterations,
        query,
        args,
        expected: column("c0", [value]),
    };
    vec![
        item(
            "none",
            "RETURN 41 AS c0".into(),
            4000,
            Params::new(),
            json!(41),
        ),
        item(
            "short",
            "RETURN $x AS c0".into(),
            2400,
            Params::from_iter([("x".to_owned(), json!(1))]),
            json!(1),
        ),
        item(
            "longName",
            format!("RETURN ${long} AS c0"),
            1000,
            Params::from_iter([(long, json!(1))]),
            json!(1),
        ),
        item(
            "literalDollar",
            "/* $block */ RETURN '$string' AS c0 // $line\n".into(),
            1800,
            Params::new(),
            json!("$string"),
        ),
    ]
}

fn seed(session: &mut Session) -> Result<()> {
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY)",
        "CREATE REL TABLE E(FROM V TO V)",
        "CREATE (:V {id:1}), (:V {id:2}), (:V {id:3})",
        "UNWIND range(1,1000) AS i MATCH (a:V {id:1}), (b:V {id:2}) CREATE (a)-[:E]->(b)",
        "MATCH (a:V {id:1}), (b:V {id:3}) CREATE (a)-[:E]->(b)",
    ] {
        session.execute(q, Params::new())?;
    }
    // Verify the entire fanout, even when the measured query reads just two rows.
    let all = "MATCH (:V {id:1})-[:E]->(v:V) RETURN v.id AS id";
    assert_eq!(
        session.execute(all, Params::new())?,
        column("id", std::iter::repeat_n(json!(2), 1000).chain([json!(3)])),
        "unexpected graph fixture"
    );
    Ok(())
}

fn graph_cases(page: bool) -> Vec<Case> {
    let (query, id, iterations, names, values) = if page {
        (
            "MATCH (:V {id:$id})<-[:E]-(:V)-[:E]->(v:V) RETURN v.id AS id LIMIT 2",
            3,
            100,
            ["pageDirect", "pagePrepared"],
            vec![json!(2), json!(2)],
        )
    } else {
        (
            "MATCH (v:V {id:$id}) RETURN v.id AS id",
            2,
            2000,
            ["pointDirect", "pointPrepared"],
            vec![json!(2)],
        )
    };
    names
        .into_iter()
        .zip([Action::Execute, Action::Run])
        .map(|(name, action)| Case {
            name,
            action,
            iterations,
            query: query.to_owned(),
            args: Params::from_iter([("id".to_owned(), json!(id))]),
            expected: column("id", values.clone()),
        })
        .collect()
}

fn verify(s: &mut Session, c: &Case, plan: &Prepared) -> Result<()> {
    assert!(!plan.is_write(), "{} is not read-only", c.name);
    assert_eq!(
        s.execute(&c.query, c.args.clone())?,
        c.expected,
        "{}",
        c.name
    );
    assert_eq!(s.run(plan, c.args.clone())?, c.expected, "{}", c.name);
    Ok(())
}

fn batch(s: &mut Session, c: &Case, plan: &Prepared, count: usize) -> Result<u64> {
    let start = Instant::now();
    match c.action {
        Action::Prepare => {
            for _ in 0..count {
                drop(black_box(s.prepare(black_box(&c.query))?));
            }
        }
        Action::Execute => {
            for _ in 0..count {
                drop(black_box(s.execute(black_box(&c.query), c.args.clone())?));
            }
        }
        Action::Run => {
            for _ in 0..count {
                drop(black_box(s.run(black_box(plan), c.args.clone())?));
            }
        }
    }
    Ok(start.elapsed().as_nanos().try_into().unwrap())
}

fn measure(s: &mut Session, cases: &[Case]) -> Result<Vec<Value>> {
    let plans = cases
        .iter()
        .map(|c| s.prepare(&c.query))
        .collect::<Result<Vec<_>>>()?;
    for (c, plan) in cases.iter().zip(&plans) {
        verify(s, c, plan)?;
        batch(s, c, plan, c.iterations / 8)?;
    }
    // Each pair rotates its starting slot, then runs in reverse order.
    let n = cases.len();
    let mut samples = vec![[0_u64; ROUNDS]; n];
    for round in 0..ROUNDS {
        for slot in 0..n {
            let offset = if round % 2 == 0 { slot } else { n - 1 - slot };
            let i = (round / 2 + offset) % n;
            let c = &cases[i];
            samples[i][round] = batch(s, c, &plans[i], c.iterations)?;
            assert!(samples[i][round] > 0, "{} measured zero time", c.name);
        }
    }
    let mut report = Vec::with_capacity(n);
    for ((c, plan), times) in cases.iter().zip(&plans).zip(samples) {
        verify(s, c, plan)?;
        let usage = if matches!(c.action, Action::Run) {
            let (budget, meter) = Budget::default().metered();
            let output = s.run_with_budget(plan, c.args.clone(), &budget)?;
            assert_eq!(output, c.expected, "{}", c.name);
            let (steps, bytes) = meter.used();
            json!({"steps":steps, "bytes":bytes})
        } else {
            Value::Null
        };
        report.push(json!({
            "name":c.name, "iterations":c.iterations, "samplesNs":times, "usage":usage
        }));
    }
    Ok(report)
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mode = args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .ok_or(USAGE)?;
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    let mut session = Database::memory().session();
    let cases = match mode.as_str() {
        "prepare" => scalars(Action::Prepare),
        "execute" => scalars(Action::Execute),
        "reads" | "page" => {
            seed(&mut session)?;
            graph_cases(mode == "page")
        }
        _ => return Err(USAGE.into()),
    };
    let report = measure(&mut session, &cases)?;
    println!("{}", json!({"mode":mode, "cases":report}));
    Ok(())
}
