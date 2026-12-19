//! Local line-oriented Cypher shell. Scripts must contain one statement per line.
use pavodb::{Database, Params, json};
use std::io::{self, BufRead, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| ":memory:".into());
    if path == "--copy" {
        let (Some(source), Some(target), None) = (args.next(), args.next(), args.next()) else {
            return Err("usage: pavo --copy SOURCE NEW_DIRECTORY".into());
        };
        let output = Database::open_read_only(source)?.copy_to(target)?;
        println!("{}", output.display());
        return Ok(());
    }
    if path == "--help" || args.next().is_some() {
        println!(
            "pavo [DATABASE.pavo | :memory:]\npavo --copy SOURCE NEW_DIRECTORY\nRead one Cypher statement per line. Transaction commands: :begin :commit :rollback"
        );
        return Ok(());
    }
    let db = if path == ":memory:" {
        Database::memory()
    } else {
        Database::open(path)?
    };
    let mut session = db.session();
    let mut stdout = io::stdout().lock();
    for (i, line) in io::stdin().lock().lines().enumerate() {
        let line = line?;
        let query = line.trim();
        match query {
            "" => continue,
            ":begin" => session.begin(false)?,
            ":commit" => session.commit()?,
            ":rollback" => session.rollback()?,
            _ => {
                let out = session
                    .execute(query, Params::new())
                    .map_err(|e| format!("line {}: {e}", i + 1))?;
                writeln!(stdout, "{}", json!({"columns":out.columns,"rows":out.rows}))?;
            }
        }
    }
    if session.in_transaction() {
        return Err("uncommitted transaction rolled back".into());
    }
    Ok(())
}
