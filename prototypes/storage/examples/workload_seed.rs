//! Synthetic pre-index v2 fixtures only. Never open or modify existing files.
//! This measures bounded fixture construction, not production graph import.
#![forbid(unsafe_code)]

#[path = "../../../tools/bench/workload_graph.rs"]
mod graph;

use graph::{BATCH, Spec, score};
use pavodb_contracts::json;
use pavodb_storage::{RecordReader, StoreOptions};
use redb::{Database, Durability, TableDefinition};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog");
const NODES: TableDefinition<u64, &[u8]> = TableDefinition::new("nodes");
const EDGES: TableDefinition<u64, &[u8]> = TableDefinition::new("edges");

fn payload(file: File, spec: Spec) -> Result<u64> {
    let db = Database::builder()
        .set_cache_size(16 << 20)
        .create_with_backend(redb::backends::FileBackend::new(file))?;
    let mut logical = 0;
    let mut row = Vec::new();
    for (table, count, nodes) in [(NODES, spec.nodes, true), (EDGES, spec.edges, false)] {
        for base in (0..count).step_by(BATCH as usize) {
            let mut tx = db.begin_write()?;
            tx.set_durability(Durability::Immediate)?;
            let mut rows = tx.open_table(table)?;
            for n in base + 1..=(base + BATCH).min(count) {
                let id = if nodes { n } else { n + spec.nodes };
                row.clear();
                if nodes {
                    write!(
                        row,
                        r#"{{"_id":{id},"_label":"V","id":{id},"score":{}}}"#,
                        score(id)
                    )?;
                } else {
                    let (a, b) = spec.endpoints(n);
                    write!(row, r#"{{"_dst":{b},"_id":{id},"_label":"E","_src":{a}}}"#)?;
                }
                rows.insert(id, row.as_slice())?;
                logical += row.len() as u64;
            }
            drop(rows);
            tx.commit()?;
        }
    }
    let mut tx = db.begin_write()?;
    tx.set_durability(Durability::Immediate)?;
    for schema in [
        json!({"name":"V", "fields":[{"name":"id","ty":"INT64"},{"name":"score","ty":"INT64"}],
               "primary_key":"id", "endpoints":[]}),
        json!({"name":"E", "fields":[], "primary_key":null, "endpoints":[["V","V"]]}),
    ] {
        let bytes = serde_json::to_vec(&schema)?;
        tx.open_table(CATALOG)?
            .insert(schema["name"].as_str().unwrap(), bytes.as_slice())?;
        logical += bytes.len() as u64;
    }
    let stamp = [
        2,
        spec.nodes + spec.edges,
        2,
        spec.nodes,
        spec.edges,
        logical,
    ];
    tx.open_table(META)?
        .insert("v2", serde_json::to_vec(&stamp)?.as_slice())?;
    tx.commit()?;
    Ok(logical)
}

fn create(path: &Path, spec: Spec) -> Result<u64> {
    let mut output = File::create_new(path)?;
    output.try_lock()?;
    // Keep the legacy layout explicit. The payload is closed before it is
    // copied, so its redb commit marker and internal offsets remain intact.
    let scratch = path.with_added_extension("payload");
    let logical = payload(File::create_new(&scratch)?, spec)?;
    output.write_all(b"PavoDB\r\n")?;
    output.write_all(&2u64.to_le_bytes())?;
    output.write_all(b"RECORDS\0")?;
    io::copy(&mut File::open(&scratch)?, &mut output)?;
    output.sync_all()?;
    drop(output);
    std::fs::remove_file(scratch)?;

    let options = StoreOptions::new(StoreOptions::MAX_GRAPH_BYTES)?;
    let reader = RecordReader::open_with_options(path, options)?;
    let info = reader.info();
    if reader.has_indexes()
        || info.nodes != spec.nodes
        || info.edges != spec.edges
        || info.logical_bytes != logical
    {
        return Err("synthetic legacy fixture metadata mismatch".into());
    }
    Ok(logical)
}

fn main() -> Result<()> {
    let args = std::env::args_os().collect::<Vec<_>>();
    let [_, path, scale, distribution] = args.as_slice() else {
        return Err("usage: workload_seed NEW_FILE SCALE DISTRIBUTION".into());
    };
    let spec = Spec::parse(&scale.to_string_lossy(), &distribution.to_string_lossy())?;
    let start = Instant::now();
    let logical = create(Path::new(path), spec)?;
    println!(
        "{}",
        json!({
            "stage":"legacy-seed", "input":spec.describe(), "logicalBytes":logical,
            "elapsedMs":start.elapsed().as_secs_f64()*1000.0, "hasIndexes":false,
        })
    );
    Ok(())
}

#[test]
fn generated_file_loads_as_a_graph_and_rebuilds_without_reusing_existing_files() -> Result<()> {
    use pavodb_contracts::Budget;
    use pavodb_storage::Store;
    let dir = std::env::temp_dir().join(format!("pavodb-seed-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("graph.pavo");
    let mut spec = Spec::parse("small", "long-tail")?;
    (spec.nodes, spec.edges, spec.hub) = (400, 4000, 200);
    create(&path, spec)?;
    let bytes = std::fs::read(&path)?;
    assert!(create(&path, spec).is_err());
    assert_eq!(std::fs::read(&path)?, bytes);
    let graph = Store::open_read_only(&path)?.snapshot()?;
    assert_eq!(graph.nodes.len(), 400);
    for number in 1..=spec.edges {
        let edge = graph.edges.get(&(spec.nodes + number)).unwrap();
        let (from, to) = spec.endpoints(number);
        assert_eq!(edge["_src"], from);
        assert_eq!(edge["_dst"], to);
    }
    RecordReader::rebuild_indexes(&path, StoreOptions::default(), &Budget::default())?;
    RecordReader::open(&path)?.verify_indexes(&Budget::default())?;
    assert_eq!(Store::open_read_only(&path)?.snapshot()?, graph);
    std::fs::remove_file(path)?;
    std::fs::remove_dir(dir)?;
    Ok(())
}
