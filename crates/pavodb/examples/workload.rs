//! One stage per process. Use tools/bench/workload.py for isolated input,
//! process I/O, peak RSS and recording failed/terminated stages.
#![forbid(unsafe_code)]

#[path = "workload/concurrent.rs"]
mod concurrent;
#[path = "workload/data.rs"]
mod data;
#[path = "../../../tools/bench/workload_graph.rs"]
mod graph;
#[path = "workload/point.rs"]
mod point;
#[path = "workload/reads.rs"]
mod reads;
#[path = "workload/samples.rs"]
mod samples;

use graph::Spec;
use pavodb::{Error, Result, StoreOptions, Value, json};
use std::path::Path;
use std::process::ExitCode;

fn failure(message: impl ToString) -> Error {
    Error::new("workload", message.to_string())
}

fn ensure(test: bool, message: &str) -> Result<()> {
    if test { Ok(()) } else { Err(failure(message)) }
}

fn options() -> Result<StoreOptions> {
    StoreOptions::new(StoreOptions::MAX_GRAPH_BYTES)
}

fn run() -> Result<Value> {
    let args = std::env::args_os().collect::<Vec<_>>();
    let [_, stage, file, scale, distribution, samples] = args.as_slice() else {
        return Err(failure(
            "usage: workload STAGE FILE SCALE DISTRIBUTION SAMPLES",
        ));
    };
    let stage = stage.to_string_lossy();
    let spec =
        Spec::parse(&scale.to_string_lossy(), &distribution.to_string_lossy()).map_err(failure)?;
    let path = Path::new(file);
    let samples: usize = samples.to_string_lossy().parse().map_err(failure)?;
    ensure((1..=10_000).contains(&samples), "expected 1..10000 samples")?;
    let result = match stage.as_ref() {
        "prepare" => data::prepare(path, spec)?,
        "verify" => data::verify(path, spec)?,
        "read" => reads::read(path, spec, samples)?,
        "reopen" => reads::reopen(path, spec, samples)?,
        "concurrent" => concurrent::run(path, spec, samples)?,
        "point" => point::run(path, spec, samples)?,
        _ => return Err(failure("unknown stage")),
    };
    Ok(json!({
        "stage":stage, "input":spec.describe(), "result":result,
        "requestedSamples":samples, "logicalLimitBytes":options()?.max_graph_bytes(),
    }))
}

fn main() -> ExitCode {
    match run() {
        Ok(report) => {
            let ok = report["result"]["failed"].as_u64().unwrap_or(0) == 0;
            println!("{report}");
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[test]
fn stages_check_both_results_and_identity_without_mutating_the_input() -> Result<()> {
    let root = std::env::temp_dir().join(format!("pavodb-workload-{}", std::process::id()));
    std::fs::create_dir(&root).map_err(failure)?;
    let path = root.join("工作集.pavo");
    let fixture = |distribution| {
        let mut spec = Spec::parse("small", distribution).unwrap();
        (spec.nodes, spec.edges, spec.hub) = (400, 4000, 200);
        spec
    };
    let spec = fixture("long-tail");
    data::prepare(&path, spec)?;
    let bytes = std::fs::read(&path).map_err(failure)?;
    assert!(data::prepare(&path, spec).is_err());
    assert!(data::verify(&path, fixture("uniform")).is_err());
    assert_eq!(data::verify(&path, spec)?["hasIndexes"], true);
    for worker in [reads::read, reads::reopen, concurrent::run, point::run] {
        let report = worker(&path, spec, 2)?;
        assert_eq!(report["failed"], 0, "{report}");
        for s in report["measurements"].as_object().unwrap().values() {
            assert_eq!(s["successful"], 2);
        }
    }
    let existing = path.with_added_extension("writer");
    std::fs::write(&existing, b"unrelated").map_err(failure)?;
    assert!(concurrent::run(&path, spec, 1).is_err());
    let point_copy = path.with_added_extension("point");
    std::fs::write(&point_copy, b"unrelated").map_err(failure)?;
    assert!(point::run(&path, spec, 1).is_err());
    assert_eq!(std::fs::read(&point_copy).map_err(failure)?, b"unrelated");
    std::fs::remove_file(point_copy).map_err(failure)?;
    assert_eq!(std::fs::read(&existing).map_err(failure)?, b"unrelated");
    assert_eq!(std::fs::read(&path).map_err(failure)?, bytes);
    std::fs::remove_file(existing).map_err(failure)?;
    std::fs::remove_file(path).map_err(failure)?;
    std::fs::remove_dir(root).map_err(failure)
}
