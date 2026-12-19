"""Generate a separate, disposable PavoDB consumer. No git, network, or builds."""
import argparse
import json
from pathlib import Path

RUST = '''use pavodb::{Database, Params, Result, json};

fn main() -> Result<()> {
    let db = Database::memory();
    let mut s = db.session();
    s.begin(false)?;
    s.execute("CREATE NODE TABLE T(id INT64 PRIMARY KEY, name STRING)", Params::new())?;
    let insert = s.prepare("CREATE (:T {id:$id, name:$name})")?;
    s.run(&insert, Params::from_iter([("id".into(), json!(7)), ("name".into(), json!("树冠覆盖"))]))?;
    s.commit()?;
    let hits = s.call("rag.search", Params::from_iter([("query".into(), json!("树冠"))]))?;
    assert_eq!(hits.rows.len(), 1);
    println!("{}", json!({"columns":hits.columns, "rows":hits.rows}));
    Ok(())
}
'''

PYTHON = '''from pathlib import Path
import sys

root = Path(ROOT_PATH)
sys.path.insert(0, str(root / "tools" / "python"))
from pavodb import Session

with Session(runner=root / "target" / "debug" / "pavo-runner") as db:
    with db.transaction(read_only=False):
        db.query("CREATE NODE TABLE T(id INT64 PRIMARY KEY, name STRING)")
        db.query("CREATE (:T {id:$id, name:$name})", {"id": 7, "name": "树冠覆盖"})
    hits = db.call("rag.search", {"query": "树冠"})
    assert len(hits.rows) == 1
    print(list(hits.records()))
'''


TYPESCRIPT = """import { Session } from MODULE_URL;

const db = await Session.open({ runner: RUNNER_PATH });
try {
  await db.write(async tx => {
    await tx.query("CREATE NODE TABLE Topic(id INT64 PRIMARY KEY, name STRING)");
    await tx.query("CREATE (:Topic {id:$id,name:$name})", {id: 7, name: "树冠覆盖"});
  });
  const hits = await db.call("rag.search", {query: "树冠"});
  if (hits.rows.length !== 1) throw new Error("expected one hit");
  console.log(hits.rows);
} finally {
  await db.close();
}
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--language", choices=["rust", "python", "typescript"], required=True)
    args = parser.parse_args()
    root = args.root.resolve(strict=True)
    crate = root / "crates" / "pavodb"
    required = {"rust": crate / "Cargo.toml", "python": root / "tools/python/pavodb.py",
                "typescript": root / "tools/typescript/pavodb.ts"}[args.language]
    if args.language == "typescript" and not required.with_name("wire.ts").is_file():
        parser.error("missing wire.ts")
    if not required.is_file():
        parser.error(f"missing {args.language} client at {required}")
    out = args.output
    if out.is_symlink() or out.exists():
        parser.error("--output must be a new directory")
    out.mkdir(mode=0o700)
    if args.language == "rust":
        manifest = ('[package]\nname = "pavo-consumer"\nversion = "0.1.0"\n'
                    'edition = "2024"\npublish = false\n\n[workspace]\n\n'
                    '[dependencies]\npavodb = { path = '
                    + json.dumps(str(crate), ensure_ascii=False) + ' }\n')
        (out / "Cargo.toml").write_text(manifest, encoding="utf-8")
        (out / "src").mkdir()
        (out / "src" / "main.rs").write_text(RUST, encoding="utf-8")
    elif args.language == "typescript":
        script = TYPESCRIPT.replace("RUNNER_PATH", json.dumps(str(root / "target/debug/pavo-runner")))
        script = script.replace("MODULE_URL", json.dumps(required.as_uri()), 1)
        (out / "main.mts").write_text(script, encoding="utf-8")
    else:
        (out / "main.py").write_text(PYTHON.replace("ROOT_PATH", repr(str(root))), encoding="utf-8")
    print(out.resolve())


if __name__ == "__main__":
    main()
