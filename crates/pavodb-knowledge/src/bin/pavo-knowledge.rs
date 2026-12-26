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
        #[serde(default)]
        complex_paths: bool,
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
    Index {
        path: PathBuf,
        view: View,
        rules: RuleSet,
        directory: PathBuf,
    },
    Search {
        path: PathBuf,
        view: View,
        request: Search,
        rules: Option<RuleSet>,
        directory: Option<PathBuf>,
        required: Option<Checkpoint>,
    },
    Communities {
        path: PathBuf,
        view: View,
        rules: RuleSet,
        required: Option<Checkpoint>,
    },
    CatchUp {
        path: PathBuf,
        source: PathBuf,
        limit: usize,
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
            complex_paths,
        } => {
            let s =
                Document::parse_rdf(Format::Turtle, shapes.as_bytes(), shape_base.as_deref(), b)?;
            let d = Document::parse_rdf(Format::Turtle, data.as_bytes(), data_base.as_deref(), b)?;
            let shapes = s.assertions.iter().map(|a| &a.fact);
            let data = d.assertions.iter().map(|a| &a.fact);
            if complex_paths {
                json!(Shapes::validate_with_paths(shapes, data, b)?)
            } else {
                json!(Shapes::compile(shapes, b)?.validate(data, b)?)
            }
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
        Request::Index {
            path,
            view,
            rules,
            directory,
        } => {
            let k = read(path)?;
            let idx = k.build_index(&view, &rules, b)?;
            idx.save_new(&k, &view, &rules, directory, b)?;
            json!(idx.coverage())
        }
        Request::Search {
            path,
            view,
            request,
            rules,
            directory,
            required,
        } => {
            let k = read(path)?;
            if let Some(cursor) = required {
                k.require_head(&cursor)?;
            }
            let rows = match (directory, rules) {
                (None, None) => k.search_exact(&view, &request, b)?,
                (Some(path), Some(rules)) => k
                    .open_index(&view, &rules, path, b)?
                    .search(&k, &view, &rules, &request, b)?,
                _ => {
                    return Err(Error::new(
                        "request",
                        "indexed search requires both directory and rules",
                    ));
                }
            };
            json!({"checkpoint":k.head(),"hits":rows})
        }
        Request::Communities {
            path,
            view,
            rules,
            required,
        } => {
            let k = read(path)?;
            if let Some(cursor) = required {
                k.require_head(&cursor)?;
            }
            let index = k.build_index(&view, &rules, b)?;
            json!({"coverage":index.coverage(),"communities":index.communities(&k,&view,&rules)?})
        }
        Request::CatchUp {
            path,
            source,
            limit,
        } => {
            let k = read(source)?;
            let mut target = write(path)?;
            let applied = target.catch_up(&k, limit, b)?;
            json!({"applied":applied,"checkpoint":target.head(),"current":target.head()==k.head()})
        }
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
    execute(decode_request(&bytes)?, &Budget::default())
}

fn decode_request(bytes: &[u8]) -> Result<Request> {
    pavodb::check_json_integers(bytes).map_err(|e| Error::new("request", e))?;
    serde_json::from_slice(bytes).map_err(|e| Error::new("request", e.to_string()))
}

#[cfg(test)]
#[test]
fn oversized_integer_in_request_is_rejected_before_dispatch() {
    let raw = br#"{"op":"catchUp","path":"dest","source":"source","limit":18446744073709551616}"#;
    let err = decode_request(raw).err().unwrap();
    assert_eq!(err.stage, "request");
    assert!(err.message.contains("JSON integer"));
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
