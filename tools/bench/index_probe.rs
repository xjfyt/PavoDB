//! Compile this same standalone source against each revision's pavodb rlib.
//! Build saves the untimed index. Load checks a trusted peer's saved index
//! against the identical in-memory snapshot and emits every ranked row.
#![forbid(unsafe_code)]

use pavodb::{Budget, Database, Params, Value, json};
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "usage: index_probe 112|1120|4480 build|load INDEX REPORT";

// Resolve the parent so aliases through relative paths or directory links
// are caught even before either new file exists.
fn target(path: &Path) -> Result<PathBuf> {
    let name = path.file_name().ok_or(USAGE)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent.canonicalize()?.join(name))
}

fn require_new(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => Err(format!("refusing to overwrite {}", path.display()).into()),
    }
}

fn opts(v: Value) -> Params {
    v.as_object().expect("probe options are objects").clone()
}

fn rnd(seed: &mut u64) -> i64 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((*seed >> 48) as i64) - 32768
}

fn vector(seed: &mut u64) -> Vec<f64> {
    (0..16).map(|_| rnd(seed) as f64 / 32768.).collect()
}

fn max_quota() -> Budget {
    Budget::new(100_000_000, 1024 * 1024 * 1024)
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [count, mode, index, report] = args.as_slice() else {
        return Err(USAGE.into());
    };
    let n = match count.to_str() {
        Some("112") => 112usize,
        Some("1120") => 1120,
        Some("4480") => 4480,
        _ => return Err(USAGE.into()),
    };
    let mode = match mode.to_str() {
        Some(mode @ ("build" | "load")) => mode,
        _ => return Err(USAGE.into()),
    };
    let index_path = Path::new(index);
    let report_path = Path::new(report);
    let index_target = target(index_path)?;
    let report_target = target(report_path)?;
    if index_target == report_target
        || (cfg!(windows)
            && index_target
                .as_os_str()
                .eq_ignore_ascii_case(report_target.as_os_str()))
    {
        return Err("INDEX and REPORT must be distinct files".into());
    }
    // Preflight both outputs before building. The actual writes also use
    // exclusive creation, protecting files created during the run.
    require_new(report_path)?;
    if mode == "build" {
        require_new(index_path)?;
    }

    let mut seed = 0x6a09e667f3bcc909_u64;
    let mut s = Database::memory().session();
    s.execute(
        "CREATE NODE TABLE Paper(id INT64 PRIMARY KEY,title STRING,embedding STRING)",
        Params::new(),
    )?;
    let mut vectors = vec![];
    for i in 0..n {
        // Repeated basis vectors force exact ties without consuming the
        // document generator. Document order determines physical identity.
        let v = if i % 29 < 7 {
            let mut a = vec![0.0; 16];
            a[i % 3] = 1.0;
            a
        } else {
            vector(&mut seed)
        };
        vectors.push(v);
    }
    for base in (0..n).step_by(256) {
        let data: Vec<_> = (base..(base + 256).min(n))
            .map(|id| {
                json!({
                    "id": id, "title": format!("paper cluster{} echo", id % 7),
                    "embedding": json!(vectors[id]).to_string()
                })
            })
            .collect();
        s.execute(
            "UNWIND $rows AS r CREATE (:Paper {id:r.id,title:r.title,embedding:r.embedding})",
            opts(json!({"rows":data})),
        )?;
    }
    s.begin(true)?;
    let mut builds = vec![];
    let mut queries = vec![];
    // Keep the query sequence independent of the document count. Each
    // group uses the same five positions as the searchNs arrays below.
    let mut ref_seed = 20261226;
    for q in 0..48 {
        let v = if q % 4 == 0 {
            vectors[q % 3].clone()
        } else {
            vector(&mut ref_seed)
        };
        for ef in [16, 64, 256] {
            queries.push(opts(json!({"vector":v,"ef":ef,"topK":10})));
        }
        queries.push(opts(json!({"query":"paper echo","topK":10})));
        queries.push(opts(
            json!({"query":format!("cluster{}",q%7),"vector":v,"topK":10,"ef":64}),
        ));
    }
    let mut observed = Vec::new();
    let mut times = vec![Vec::new(); 5];
    let make = || s.build_search_index("Paper", &["title"], Some("embedding"), &max_quota());
    let index = if mode == "build" {
        let keep = make()?;
        keep.save(index_path)?;
        for _ in 0..5 {
            let start = Instant::now();
            let candidate = make()?;
            builds.push(u64::try_from(start.elapsed().as_nanos())?);
            std::hint::black_box(candidate);
        }
        keep
    } else {
        s.open_search_index(index_path, &max_quota())?
    };
    // Exclude round zero from all timings. Its complete ordered rows are
    // the cross-version reference and must repeat exactly in timed rounds.
    let loops = if mode == "build" { 4 } else { 1 };
    for r in 0..loops {
        for (k, o) in queries.iter().enumerate() {
            let p = o.clone();
            let b = max_quota();
            let start = Instant::now();
            let rows = s.search_index(&index, p, &b)?.rows;
            let elapsed = u64::try_from(start.elapsed().as_nanos())?;
            if rows.len() != 10 {
                return Err(format!("round {r}, query {k} returned {} rows", rows.len()).into());
            }
            if r == 0 {
                observed.push(rows);
            } else {
                if rows != observed[k] {
                    return Err(format!("round {r}, query {k} changed ranked rows").into());
                }
                times[k % 5].push(elapsed);
            }
        }
    }
    s.rollback()?;
    let report = json!({
        "documents":n, "mode":mode, "buildNs":builds, "searchNs":times, "rows":observed
    });
    let mut file = File::create_new(report_path)?;
    file.write_all(report.to_string().as_bytes())?;
    file.sync_all()?;
    Ok(())
}
