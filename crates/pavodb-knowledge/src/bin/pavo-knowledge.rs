//! One bounded JSON request per process. For a trusted local owner only.
#![forbid(unsafe_code)]
use pavodb_knowledge::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Request {
    Validate {
        shapes: String,
        data: String,
        shape_base: Option<String>,
        data_base: Option<String>,
    },
    Parse {
        format: Format,
        text: String,
        base: Option<String>,
    },
    Create {
        path: PathBuf,
        stream: String,
    },
    Preview {
        path: PathBuf,
        batch: Batch,
    },
    Append {
        path: PathBuf,
        batch: Batch,
    },
    Import {
        path: PathBuf,
        id: String,
        recorded_at: i64,
        origin: Origin,
        revision: u64,
        format: Format,
        text: String,
        base: Option<String>,
        access: Option<Access>,
    },
    Head {
        path: PathBuf,
    },
    Changes {
        path: PathBuf,
        after: Checkpoint,
        limit: usize,
    },
    Replay {
        path: PathBuf,
        change: Commit,
    },
    Backup {
        path: PathBuf,
        directory: PathBuf,
    },
    Infer {
        path: PathBuf,
        view: View,
        rules: RuleSet,
    },
    Evidence {
        path: PathBuf,
        view: View,
    },
    Vocabulary {
        path: PathBuf,
        view: View,
        graph: Option<String>,
    },
    Export {
        path: PathBuf,
        view: View,
        format: Format,
        #[serde(default)]
        accept_projection: bool,
    },
}

fn execute(req: Request, b: &Budget) -> Result<Value> {
    let read = |p: PathBuf| Knowledge::open_read_only(p, b);
    let write = |p: PathBuf| Knowledge::open_existing(p, b);
    Ok(match req {
        Request::Validate {
            shapes,
            data,
            shape_base,
            data_base,
        } => {
            let s =
                Document::parse_rdf(Format::Turtle, shapes.as_bytes(), shape_base.as_deref(), b)?;
            let d = Document::parse_rdf(Format::Turtle, data.as_bytes(), data_base.as_deref(), b)?;
            let checks = Shapes::compile(s.assertions.iter().map(|a| &a.fact), b)?;
            json!(checks.validate(d.assertions.iter().map(|a| &a.fact), b)?)
        }
        Request::Parse { format, text, base } => {
            let doc = Document::parse_rdf(format, text.as_bytes(), base.as_deref(), b)?;
            let mut out = String::new();
            for a in &doc.assertions {
                let line = a.fact.nquad();
                b.charge(line.len())?;
                out.push_str(&line);
            }
            json!({"nquads":out,"statements":doc.assertions.len()})
        }
        Request::Create { path, stream } => json!(Knowledge::create_new(path, &stream)?.head()),
        Request::Preview { path, batch } => json!(read(path)?.preview(&batch, b)?),
        Request::Append { path, batch } => json!(write(path)?.append(batch, b)?),
        Request::Import {
            path,
            id,
            recorded_at,
            origin,
            revision,
            format,
            text,
            base,
            access,
        } => {
            let doc = Document::parse_rdf(format, text.as_bytes(), base.as_deref(), b)?;
            let mut batch = Batch::new(id, recorded_at);
            if let Some(a) = access {
                if a.origin != origin {
                    return Err(Error::new(
                        "knowledge",
                        "grant must refer to imported document",
                    ));
                }
                batch.access.push(a);
            }
            batch.revisions.push(Revision {
                origin,
                revision,
                body: Some(doc),
            });
            json!(write(path)?.append(batch, b)?)
        }
        Request::Head { path } => {
            let k = read(path)?;
            json!({"start":k.origin_cursor(),"head":k.head()})
        }
        Request::Backup { path, directory } => json!({"copy":read(path)?.copy_to(directory)?}),
        Request::Changes { path, after, limit } => {
            let k = read(path)?;
            let page = k.changes(&after, limit)?;
            for c in page {
                let n = serde_json::to_vec(c)
                    .map_err(|e| Error::new("json", e.to_string()))?
                    .len();
                b.charge(n.saturating_mul(4))?;
            }
            json!(page)
        }
        Request::Replay { path, change } => json!(write(path)?.replay(&change, b)?),
        Request::Infer { path, view, rules } => json!(read(path)?.infer(&view, &rules, b)?),
        Request::Evidence { path, view } => json!(read(path)?.evidence(&view, b)?),
        Request::Vocabulary { path, view, graph } => {
            json!(read(path)?.vocabulary(&view, graph.as_deref(), b)?)
        }
        Request::Export {
            path,
            view,
            format,
            accept_projection,
        } => {
            let rdf = read(path)?.rdf_export(&view, b)?;
            let text = if accept_projection {
                Some(rdf.render(format, true, b)?)
            } else {
                None
            };
            json!({"report":rdf.report(),"text":text})
        }
    })
}
fn request() -> Result<Value> {
    const MAX: u64 = 8 * 1024 * 1024;
    if std::env::args_os().len() != 1 {
        return Err(Error::new(
            "usage",
            "supply one UTF-8 JSON request on stdin",
        ));
    }
    let mut bytes = vec![];
    std::io::stdin()
        .lock()
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::new("io", e.to_string()))?;
    if bytes.len() as u64 > MAX {
        return Err(Error::new("limit", "request exceeds 8 MiB"));
    }
    let req = serde_json::from_slice(&bytes).map_err(|e| Error::new("request", e.to_string()))?;
    execute(req, &Budget::default())
}
fn main() -> ExitCode {
    let (out, status) = match request() {
        Ok(result) => (json!({"ok":true,"result":result}), ExitCode::SUCCESS),
        Err(e) => (
            json!({"ok":false,"stage":e.stage,"message":e.message}),
            ExitCode::FAILURE,
        ),
    };
    if writeln!(std::io::stdout().lock(), "{out}").is_err() {
        return ExitCode::FAILURE;
    }
    status
}
