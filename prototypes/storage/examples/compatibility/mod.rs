//! Synthetic logical layouts, deliberately independent of PavoDB codecs.
//! Review every change to these bytes as a file compatibility change.
use redb::{Database, TableDefinition};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const V1: &[u8; 16] = b"PavoDB\r\n\x01\0\0\0\0\0\0\0";
pub const V2: &[u8; 24] = b"PavoDB\r\n\x02\0\0\0\0\0\0\0RECORDS\0";
const UNKNOWN: &[u8; 24] = b"PavoDB\r\n\xff\xff\xff\xff\xff\xff\xff\xffRECORDS\0";

const GRAPH: TableDefinition<&str, &[u8]> = TableDefinition::new("pavodb");
pub const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog");
pub const NODES: TableDefinition<u64, &[u8]> = TableDefinition::new("nodes");
pub const EDGES: TableDefinition<u64, &[u8]> = TableDefinition::new("edges");
pub const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");

pub const V: &str = r#"{"name":"V","fields":[{"name":"id","ty":"INT64"},{"name":"score","ty":"INT64"},{"name":"name","ty":"STRING"}],"primary_key":"id","endpoints":[]}"#;
pub const E: &str = r#"{"name":"E","fields":[],"primary_key":null,"endpoints":[["V","V"]]}"#;
pub const FIRST: &str =
    r#"{"_id":1,"_label":"V","id":9223372036854775807,"name":"云🦚","score":10}"#;
pub const SECOND: &str = r#"{"_id":2,"_label":"V","id":-4,"name":null,"score":20}"#;
pub const EDGE: &str = r#"{"_dst":2,"_id":3,"_label":"E","_src":1}"#;
pub const STAMP: &str = "[2,7,2,2,1,379]";

fn wrap(path: &Path, header: &[u8], payload: &Path) -> Result<()> {
    let mut output = File::create_new(path)?;
    output.write_all(header)?;
    io::copy(&mut File::open(payload)?, &mut output)?;
    output.sync_all()?;
    Ok(())
}

/// Create fresh files only. On error leave the partial directory for inspection.
pub fn create(root: &Path) -> Result<()> {
    fs::create_dir(root)?;
    let legacy = root.join("snapshot.redb");
    {
        let db = Database::create(&legacy)?;
        let tx = db.begin_write()?;
        let graph = format!(
            r#"{{"epoch":2,"next_id":7,"tables":{{"V":{V},"E":{E}}},"nodes":{{"1":{FIRST},"2":{SECOND}}},"edges":{{"3":{EDGE}}}}}"#
        );
        tx.open_table(GRAPH)?.insert("graph", graph.as_bytes())?;
        tx.commit()?;
    }
    wrap(&root.join("v1.pavo"), V1, &legacy)?;
    fs::remove_file(legacy)?;
    let records = root.join("records.redb");
    {
        let db = Database::create(&records)?;
        let tx = db.begin_write()?;
        tx.open_table(CATALOG)?.insert("V", V.as_bytes())?;
        tx.open_table(CATALOG)?.insert("E", E.as_bytes())?;
        tx.open_table(NODES)?.insert(1, FIRST.as_bytes())?;
        tx.open_table(NODES)?.insert(2, SECOND.as_bytes())?;
        tx.open_table(EDGES)?.insert(3, EDGE.as_bytes())?;
        tx.open_table(META)?.insert("v2", STAMP.as_bytes())?;
        tx.commit()?;
    }
    wrap(&root.join("v2.pavo"), V2, &records)?;
    wrap(&root.join("unknown.pavo"), UNKNOWN, &records)?;
    fs::remove_file(records)?;
    Ok(())
}
