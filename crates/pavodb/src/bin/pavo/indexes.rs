//! Index repair requires an explicit subcommand and an existing offline file.
use super::{Budget, Result, StoreOptions, once};
use pavodb::{RecordReader, json};
use std::num::NonZeroUsize;

pub(super) fn run(args: &[String]) -> Result<()> {
    let [mode, path, rest @ ..] = args else {
        return Err("--indexes requires verify or rebuild and an existing file".into());
    };
    if path == ":memory:" || path.is_empty() || path.starts_with("--") {
        return Err("expected a file path after index operation".into());
    }
    let (mut options, mut bytes) = (None, None);
    let (mut fields, mut clear) = (Vec::new(), false);
    let mut args = rest.iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .map(String::as_str)
                .filter(|s| !s.starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag.as_str() {
            "--property" if mode == "rebuild" && !clear => fields.push((value()?, value()?)),
            "--clear-properties" if mode == "rebuild" && fields.is_empty() && !clear => {
                clear = true
            }
            "--max-graph-bytes" => once(
                &mut options,
                StoreOptions::new(value()?.parse()?)?,
                "duplicate --max-graph-bytes",
            )?,
            "--query-bytes" => once(
                &mut bytes,
                value()?.parse::<NonZeroUsize>()?.get(),
                "duplicate --query-bytes",
            )?,
            _ => return Err(format!("invalid index option: {flag}").into()),
        }
    }
    let options = options.unwrap_or_default();
    let budget = Budget::new(usize::MAX, bytes.unwrap_or(usize::MAX));
    match mode.as_str() {
        "verify" => RecordReader::open_with_options(path, options)?.verify_indexes(&budget)?,
        "rebuild" if clear || !fields.is_empty() => {
            RecordReader::replace_property_indexes(path, options, &fields, &budget)?
        }
        "rebuild" => RecordReader::rebuild_indexes(path, options, &budget)?,
        _ => return Err("expected verify or rebuild".into()),
    }
    println!("{}", json!({"operation":mode,"ok":true}));
    Ok(())
}
