"""Generate a local, read-only snapshot of a disk query and its plan."""
import argparse
from html import escape
import json
import os
from pathlib import Path

from pavodb import DiskSession, _load_frame, _params


def parse_params(text):
    # Decode before converting to a parameter mapping, while duplicate names
    # (including escaped ones in nested objects) are still observable.
    try:
        params = _load_frame(text.encode("utf-8"))
        if not isinstance(params, dict):
            raise ValueError("expected an object")
        _params(params)
        # JSON escapes can create a lone surrogate even in valid UTF-8 input.
        json.dumps(params, ensure_ascii=False).encode("utf-8")
        return params
    except (ValueError, TypeError, RecursionError, OverflowError) as exc:
        raise argparse.ArgumentTypeError(
            "expected a UTF-8 JSON object with unique keys and valid parameter values"
        ) from exc


def table(columns, rows):
    headings = "".join("<th>" + escape(c) + "</th>" for c in columns)
    cells = "".join("<tr>" + "".join(
        "<td>" + escape(json.dumps(v, ensure_ascii=False)) + "</td>" for v in row
    ) + "</tr>" for row in rows)
    return f"<div><table><thead><tr>{headings}</tr></thead><tbody>{cells}</tbody></table></div>"


def inspect(db, query, params, limit):
    if not 1 <= limit <= 1000:
        raise ValueError("use 1 to 1000 rows")
    info = db.info()
    plan = db.query(query, params, explain=True)
    columns, rows = [], []
    with db.pages(query, params, page_size=min(64, limit + 1)) as pages:
        for page in pages:
            columns = page.columns
            rows.extend(page.rows)
            if len(rows) > limit:
                break
    title = f"前 {limit} 行 · 已截断" if len(rows) > limit else f"{len(rows)} 行"
    return f"""<!doctype html><html lang="zh"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<title>PavoDB · 查询快照</title><style>
body{{font:16px/1.65 system-ui;color:#183748;background:#f2f6f6;max-width:1080px;margin:5vh auto;padding:0 4vw}}
h1{{font-size:24px}}header{{color:#00695c;font-weight:bold}}pre,td{{font:14px/1.6 monospace}}
pre,details{{padding:18px;background:white;border-radius:10px}}pre{{white-space:pre-wrap;overflow-wrap:anywhere}}
summary{{cursor:pointer}}div{{overflow:auto;margin-top:12px;max-height:60vh}}
table{{width:100%;border-collapse:collapse;background:white}}th,td{{text-align:left;padding:10px 16px;white-space:nowrap}}
th{{background:#155451;color:white;position:sticky;top:0}}tr:nth-child(even){{background:#e8eeee}}
</style><header>PavoDB　/　只读快照</header><h1>查询结果 · {title}</h1>
<p>{info['nodes']:,} 节点　{info['edges']:,} 边　开库 {info['openMs']:.1f} ms</p>
<pre>{escape(query)}</pre>
<details open><summary>执行计划</summary>{table(plan.columns, plan.rows)}</details>
{table(columns, rows[:limit])}</html>"""


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", type=Path)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--query", required=True)
    parser.add_argument("--params", type=parse_params, default={})
    parser.add_argument("--limit", type=int, default=100)
    parser.add_argument("--max-graph-bytes", type=int)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)
    with DiskSession(args.file, cli=args.cli, max_graph_bytes=args.max_graph_bytes) as session:
        html = inspect(session, args.query, args.params, args.limit)
    with open(args.output, "x", encoding="utf-8", opener=lambda p, f: os.open(p, f, 0o600)) as out:
        out.write(html)


if __name__ == "__main__":
    main()
