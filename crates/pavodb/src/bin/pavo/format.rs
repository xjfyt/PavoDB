use pavodb::{Output, Value};
use std::io::{self, Write};

#[derive(Clone, Copy)]
pub(super) enum Format {
    Json,
    Csv,
    Table,
}

impl Format {
    pub(super) fn write(self, out: &mut dyn Write, result: Output) -> io::Result<()> {
        match self {
            Self::Json => {
                // Move the materialized rows instead of cloning all graph values.
                write!(
                    out,
                    "{{\"columns\":{},\"rows\":[",
                    Value::from(result.columns)
                )?;
                for (i, row) in result.rows.into_iter().enumerate() {
                    if i != 0 {
                        out.write_all(b",")?;
                    }
                    write!(out, "{}", Value::Array(row))?;
                }
                writeln!(out, "]}}")
            }
            Self::Csv if result.columns.is_empty() => Ok(()),
            Self::Csv => {
                csv_record(out, result.columns.into_iter().map(Value::String))?;
                for row in result.rows {
                    csv_record(out, row)?;
                }
                Ok(())
            }
            Self::Table => table(out, result),
        }
    }
}

fn csv_record(out: &mut dyn Write, values: impl IntoIterator<Item = Value>) -> io::Result<()> {
    for (i, value) in values.into_iter().enumerate() {
        if i != 0 {
            out.write_all(b",")?;
        }
        let text = match value {
            Value::Null => continue,
            Value::String(s) => s,
            other => other.to_string(),
        };
        if text.is_empty() || text.contains([',', '\n', '\r', '"']) {
            write!(out, "\"{}\"", text.replace('"', "\"\""))?;
        } else {
            out.write_all(text.as_bytes())?;
        }
    }
    out.write_all(b"\r\n")
}

// Approximate terminal widths for CJK text. Avoid allocating a rectangular
// copy of the table; only column widths are retained between passes.
fn width(s: &str) -> usize {
    s.chars()
        .map(|ch| match ch as u32 {
            0x300..=0x36f | 0xfe00..=0xfe0f | 0x200d => 0,
            0x1100..=0x115f
            | 0x2e80..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xff01..=0xff60
            | 0x1f300..=0x1faff
            | 0x20000..=0x3fffd => 2,
            _ => 1,
        })
        .sum()
}

fn display(v: &Value) -> String {
    let s: std::borrow::Cow<'_, str> = match v {
        Value::Null => return "NULL".into(),
        Value::String(s) if s.is_empty() => return "\"\"".into(),
        Value::String(s) => std::borrow::Cow::Borrowed(s),
        other => std::borrow::Cow::Owned(other.to_string()),
    };
    let mut text = String::new();
    for ch in s.chars() {
        if text.len() >= 120 {
            text.push('…');
            break;
        }
        if ch.is_control() {
            text.extend(ch.escape_default())
        } else {
            text.push(ch)
        }
    }
    text
}

fn table(out: &mut dyn Write, result: Output) -> io::Result<()> {
    if result.columns.is_empty() {
        return writeln!(out, "OK");
    }
    let columns: Vec<_> = result.columns.into_iter().map(Value::String).collect();
    let mut widths = vec![0; columns.len()];
    for row in std::iter::once(&columns).chain(&result.rows) {
        for (value, w) in row.iter().zip(&mut widths) {
            *w = (*w).max(width(&display(value)));
        }
    }
    for (i, row) in std::iter::once(&columns).chain(&result.rows).enumerate() {
        for (value, &w) in row.iter().zip(&widths) {
            let text = display(value);
            write!(
                out,
                "| {text}{} ",
                " ".repeat(w.saturating_sub(width(&text)))
            )?;
        }
        writeln!(out, "|")?;
        if i == 0 {
            for w in &widths {
                write!(out, "+{}", "-".repeat(*w + 2))?;
            }
            writeln!(out, "+")?;
        }
    }
    writeln!(out, "{} row(s)", result.rows.len())
}
