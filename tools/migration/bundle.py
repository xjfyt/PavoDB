"""PavoDB v1 逻辑分片。每条边由分片序号与行号标识，保留完全相同的平行边。"""

import hashlib
import json
import math
from pathlib import Path
import re

TYPES = {"INT64": int, "STRING": str, "BOOL": bool, "DOUBLE": float}
MANIFEST = "manifest.json"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def encode(value):
    return (json.dumps(value, ensure_ascii=False, allow_nan=False,
                       sort_keys=True, separators=(",", ":")) + "\n").encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_hash(path):
    result = hashlib.sha256()
    with path.open("rb") as fp:
        for block in iter(lambda: fp.read(1024 * 1024), b""):
            result.update(block)
    return result.hexdigest()


def identifier(value):
    require(isinstance(value, str) and re.fullmatch(r"[a-zA-Z][a-zA-Z_0-9]*", value),
            f"unsupported identifier {value!r}")
    return value


def table_name(value):
    name = identifier(value)
    require(name.lower() not in {"pavoknowledgemeta", "pavoknowledgecommit"},
            "dedicated knowledge catalog requires the ledger API")
    return name


def catalog(schema):
    tables = {}
    for table in schema:
        require(set(table) == {"name", "kind", "columns", "ends", "pk"}, "schema fields")
        name = table_name(table["name"])
        require(name not in tables, f"duplicate table {name}")
        columns = {}
        for key, kind in table["columns"]:
            identifier(key)
            require(kind in TYPES and key not in columns, f"unsupported column {name}.{key}")
            columns[key] = kind
        ends = table["ends"]
        if table["kind"] == "NODE":
            require(columns.get(table["pk"]) in ("INT64", "STRING") and ends == [],
                    f"invalid primary key {name}")
        else:
            require(table["kind"] == "REL" and table["pk"] is None and ends,
                    f"invalid relationship {name}")
            require(len(ends) == len(set(map(tuple, ends))), "duplicate endpoint")
            for src, dst in ends:
                for label in (src, dst):
                    require(label in tables and tables[label]["kind"] == "NODE",
                            f"unknown node table {label}")
        tables[name] = table
    return tables


def streams(tables):
    """节点流在前。关系表按有向端点对切分，包括空流。"""
    for name, table in tables.items():
        for pair in table["ends"] or [None]:
            yield name, pair


def check_row(tables, name, pair, row):
    table = tables[name]
    columns = table["columns"]
    pk = table["pk"]
    if pair:
        columns = [[tables[k]["pk"], dict(tables[k]["columns"])[tables[k]["pk"]]]
                   for k in pair] + columns
    require(type(row) is list and len(row) == len(columns), f"row width mismatch {name}")
    for i, ((key, kind), value) in enumerate(zip(columns, row)):
        if value is None:
            require(key != pk and not (pair and i < 2), f"null primary key {name}.{key}")
            continue
        require(type(value) is TYPES[kind], f"type mismatch {name}.{key}")
        if kind == "INT64":
            require(-(2**63) <= value < 2**63, f"integer out of range {name}.{key}")
        if kind == "DOUBLE":
            require(math.isfinite(value), f"nonfinite double {name}.{key}")


def part_path(root, index):
    return root / f"{index:08d}.jsonl"


def write_bundle(root, source, schema, scan, size):
    require(size > 0, "non-positive shard size")
    tables = catalog(schema)
    root.mkdir(mode=0o700)
    shards = []

    def flush(rows):
        data = b"".join(rows)
        with part_path(root, len(shards)).open("xb") as fp:
            fp.write(data)
        shards.append({"table": name, "pair": pair, "count": len(rows), "sha256": digest(data)})

    for name, pair in streams(tables):
        rows = []
        for row in scan(tables, name, pair):
            check_row(tables, name, pair, row)
            rows.append(encode(row))
            if len(rows) == size:
                flush(rows)
                rows = []
        if rows:
            flush(rows)
    raw = encode({"format": 1, "source": source, "schema": schema, "shards": shards})
    # 清单最后才创建。调用方另存其摘要，导入前从独立渠道核对。
    with (root / MANIFEST).open("xb") as fp:
        fp.write(raw)
    return digest(raw)


class Bundle:
    def __init__(self, root, expected):
        self.root = Path(root)
        path = self.root / MANIFEST
        require(not path.is_symlink(), "linked manifest")
        raw = path.read_bytes()
        self.sha = digest(raw)
        require(expected == self.sha, "wrong manifest digest")
        meta = json.loads(raw)
        require(meta["format"] == 1 and encode(meta) == raw, "unknown bundle format")
        self.source = meta["source"]
        self.schema = meta["schema"]
        self.tables = catalog(self.schema)
        self.shards = meta["shards"]
        order = {encode(key): i for i, key in enumerate(streams(self.tables))}
        last = -1
        for i, shard in enumerate(self.shards):
            key = encode([shard["table"], shard["pair"]])
            require(key in order and order[key] >= last, f"bad stream order {i}")
            last = order[key]
            # 开始写入前检查全部数据。在真正使用每个分片前再次检查。
            self.read(i)

    def read(self, index):
        path = part_path(self.root, index)
        shard = self.shards[index]
        require(not path.is_symlink(), f"linked shard {index}")
        data = path.read_bytes()
        require(digest(data) == shard["sha256"], f"damaged shard {index}")
        rows = [json.loads(line) for line in data.splitlines()]
        require(len(rows) == shard["count"] > 0, f"wrong row count {index}")
        for row in rows:
            check_row(self.tables, shard["table"], shard["pair"], row)
        return rows
