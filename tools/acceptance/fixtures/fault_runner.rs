//! A test-only JSONL peer, compiled in a temporary directory. Its executable
//! name selects a fault. The production runner and SDKs have no test switches.
#![forbid(unsafe_code)]

use std::{
    env,
    fs::{self, File, TryLockError},
    io::{self, Write},
    path::Path,
    process::ExitCode,
    thread,
    time::Duration,
};

fn probe(path: &Path) -> io::Result<ExitCode> {
    let file = File::options().read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(TryLockError::WouldBlock) => Ok(ExitCode::from(42)),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

// Only the SDKs' compact open, begin and commit frames reach this peer.
// Check both control fields before claiming the intended point was reached.
fn receive(id: u32, op: &str) -> io::Result<()> {
    let mut request = String::new();
    io::stdin().read_line(&mut request)?;
    let fields = request.trim().trim_matches(['{', '}']).split(',');
    let expected_id = format!(r#""id":{id}"#);
    let expected_op = format!(r#""op":"{op}""#);
    if ![expected_id, expected_op]
        .iter()
        .all(|want| fields.clone().any(|field| field == want))
    {
        return Err(io::Error::other("unexpected test request"));
    }
    Ok(())
}

fn respond(id: u32, active: bool) -> io::Result<()> {
    println!(
        r#"{{"id":{id},"ok":true,"columns":[],"rows":[],"more":false,"inTransaction":{active}}}"#
    );
    io::stdout().flush()
}

fn main() -> io::Result<ExitCode> {
    let executable = env::current_exe()?;
    let marker = executable.with_extension("lock");
    if env::args().nth(1).as_deref() == Some("--probe") {
        return probe(&marker);
    }
    receive(1, "open")?;
    match executable.file_stem().and_then(|mode| mode.to_str()) {
        Some("stall") => {
            // The kernel releases the lock even on forced process exit.
            let mut file = File::create_new(marker)?;
            file.lock()?;
            file.write_all(b"ready")?;
            thread::sleep(Duration::from_secs(20));
        }
        Some("malformed") => {
            fs::write(executable.with_extension("seen"), "open")?;
            respond(2, false)?;
            // Wait for the client to retire the transport after the wrong ID.
            io::stdin().read_line(&mut String::new())?;
        }
        Some("commit") => {
            respond(1, false)?;
            receive(2, "begin")?;
            respond(2, true)?;
            receive(3, "commit")?;
            fs::write(executable.with_extension("seen"), "commit")?;
            // Close the transport without acknowledging the commit.
        }
        _ => return Err(io::Error::other("unknown test mode")),
    }
    Ok(ExitCode::FAILURE)
}
