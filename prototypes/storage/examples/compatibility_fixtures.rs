//! Emit the fixed P5 probes to a new, private directory for CLI validation.
mod compatibility;

fn main() -> compatibility::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let usage = "expected one new directory";
    let root = std::path::PathBuf::from(args.next().ok_or(usage)?);
    if args.next().is_some() {
        return Err(usage.into());
    }
    compatibility::create(&root)
}
