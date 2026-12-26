"""在关闭的单文件快照与全新工作目录之间迁移。所有数据库交互走 JSONL。"""

import argparse
from contextlib import contextmanager, suppress
import json
from pathlib import Path
import shlex
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

from bundle import (Bundle, catalog, check_row, encode, file_hash, identifier, require,
                    streams, table_name, write_bundle)


class Session:
    def __init__(self, proc):
        self.proc = proc
        self.seq = 0
        self.deadline = None

    def watchdog(self, stop):
        while not stop.wait(1):
            deadline = self.deadline
            if deadline is not None and time.monotonic() >= deadline:
                self.proc.kill()
                return

    def call(self, op, **args):
        self.seq += 1
        self.deadline = time.monotonic() + 60
        try:
            self.proc.stdin.write(encode(dict(args, id=self.seq, op=op)))
            self.proc.stdin.flush()
            line = self.proc.stdout.readline()
            if time.monotonic() >= self.deadline:
                raise TimeoutError(f"runner timed out at {op}")
        finally:
            self.deadline = None
        require(line, f"runner closed at {op}")
        response = json.loads(line)
        require(response.get("id") == self.seq, f"wrong response id for {op}")
        if response.get("ok") is not True:
            raise RuntimeError(f"{op}/{response.get('stage')}: {response.get('error')}")
        return response

    def scan(self, query):
        page = self.call("execute", query=query, pageSize=256)
        while True:
            yield from page["rows"]
            if not page["more"]:
                break
            page = self.call("fetch")

    def execute(self, query, **params):
        self.call("execute", query=query, params=params)


def runner_argv(command, *, windows=sys.platform == "win32"):
    """Parse the trusted runner command without invoking a shell."""
    if windows:
        # A shell can strip the outer quotes from a single executable path.
        if command.lower().endswith(".exe") and '"' not in command:
            try:
                if Path(command).is_file():
                    return [command]
            except OSError:
                pass  # A whole command with arguments may not be a valid path.
        # Keep shlex.join's quote grouping, but never eat Windows separators.
        lexer = shlex.shlex(command, posix=True)
        lexer.whitespace_split = True
        lexer.commenters = ""
        lexer.escape = ""
        argv = list(lexer)
    else:
        argv = shlex.split(command)
    require(argv and argv[0], "missing runner executable")
    return argv


@contextmanager
def connect(runner, path):
    with subprocess.Popen(runner_argv(runner), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as proc:
        db = Session(proc)
        stop = threading.Event()
        monitor = threading.Thread(target=db.watchdog, args=(stop,), daemon=True)
        monitor.start()
        try:
            db.info = db.call("open", path=str(path))
            yield db
            db.call("close")
        finally:
            stop.set()
            monitor.join()
            with suppress(BrokenPipeError):
                proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise
        require(proc.returncode == 0, f"runner exited {proc.returncode}")


def describe(db):
    schema = []
    for row in db.scan("CALL show_tables() RETURN *"):
        name = table_name(row[1])
        require(len(row) < 4 or row[3] != "pavodb:constraints-v1",
                f"bundle v1 cannot preserve property constraints on {name}")
        schema.append(dict(name=name, kind=row[2], pk=None, columns=[], ends=[]))
    for table in schema:
        name = table["name"]
        for row in db.scan(f"CALL table_info('{name}') RETURN *"):
            if len(row) > 3:
                require(row[3] in (None, "", "NULL"), f"default not supported in {name}")
            table["columns"].append([row[1], row[2]])
            if table["kind"] == "NODE" and row[4] is True:
                require(table["pk"] is None, f"multiple primary keys in {name}")
                table["pk"] = row[1]
        if table["kind"] == "REL":
            rows = db.scan(f"CALL show_connection('{name}') RETURN *")
            table["ends"] = sorted(row[:2] for row in rows)
    schema.sort(key=lambda x: (x["kind"], x["name"]))
    catalog(schema)
    return schema


def quote(value):
    return "`" + identifier(value) + "`"


def scan_table(db, tables, name, pair):
    if pair is None:
        query = f"MATCH (a:{quote(name)})"
        exprs = []
        var = "a"
    else:
        src, dst = pair
        query = f"MATCH (a:{quote(src)})-[e:{quote(name)}]->(b:{quote(dst)})"
        exprs = ["a." + quote(tables[src]["pk"]), "b." + quote(tables[dst]["pk"])]
        var = "e"
    exprs.extend(var + "." + quote(key) for key, _ in tables[name]["columns"])
    return db.scan(query + " RETURN " + ", ".join(exprs))


def create_table(db, table):
    defs = [f"FROM {quote(s)} TO {quote(t)}" for s, t in table["ends"]]
    defs.extend(f"{quote(key)} {kind}" for key, kind in table["columns"])
    if table["pk"]:
        defs.append(f"PRIMARY KEY({quote(table['pk'])})")
    db.execute(f"CREATE {table['kind']} TABLE {quote(table['name'])}({', '.join(defs)})")


def insert(db, tables, name, pair, row):
    params = {}
    properties = []
    values = row[2:] if pair else row
    for i, ((key, _), value) in enumerate(zip(tables[name]["columns"], values)):
        if value is None:
            expr = "NULL"
        else:
            params[f"p{i}"] = value
            expr = f"$p{i}"
        properties.append(f"{quote(key)}: {expr}")
    pattern = ":" + quote(name)
    if properties:
        pattern += " {" + ", ".join(properties) + "}"
    if pair:
        s, t = pair
        query = (f"MATCH (a:{quote(s)}), (b:{quote(t)}) "
                 f"WHERE a.{quote(tables[s]['pk'])} = $src AND "
                 f"b.{quote(tables[t]['pk'])} = $dst CREATE (a)-[{pattern}]->(b)")
        db.execute(query, src=row[0], dst=row[1], **params)
    else:
        db.execute(f"CREATE ({pattern})", **params)


def export(runner, source, root, version, size):
    require(source.is_file() and not source.is_symlink(), "need a closed single-file copy")
    for ext in (".wal", ".shadow"):
        sidecar = Path(str(source) + ext)
        require(not sidecar.exists() or sidecar.stat().st_size == 0,
                f"possible dirty snapshot {ext}")
    original = file_hash(source)
    with tempfile.TemporaryDirectory() as tmp:
        copy = Path(tmp) / "snapshot"
        shutil.copyfile(source, copy)
        require(file_hash(copy) == original, "snapshot changed during copy")
        with connect(runner, copy) as db:
            info = {"sha256": original, "version": version, "driver": {
                key: db.info[key] for key in ("engine", "packageVersion", "version")
                if key in db.info
            }}
            sha = write_bundle(root, info, describe(db),
                               lambda *args: scan_table(db, *args), size)
        require(file_hash(source) == original, "source changed during export")
        return sha


def verified_prefix(db, bundle):
    """从已提交数据本身恢复进度。仅允许完整分片构成的精确前缀。"""
    require(describe(db) == bundle.schema, "schema mismatch")
    with tempfile.TemporaryDirectory() as tmp:
        delta = sqlite3.connect(str(Path(tmp) / "delta"))
        try:
            def count(key, amount):
                delta.execute("INSERT INTO delta VALUES(?,?) ON CONFLICT(k) "
                              "DO UPDATE SET n=n+excluded.n", (encode(key), amount))

            delta.execute("CREATE TABLE delta(k BLOB PRIMARY KEY, n INTEGER)")
            remaining = 0
            for name, pair in streams(bundle.tables):
                for row in scan_table(db, bundle.tables, name, pair):
                    check_row(bundle.tables, name, pair, row)
                    count([name, pair, row], 1)
                    remaining += 1
            prefix = 0
            for index, shard in enumerate(bundle.shards):
                if remaining == 0:
                    break
                for row in bundle.read(index):
                    count([shard["table"], shard["pair"], row], -1)
                    remaining -= 1
                require(remaining >= 0, "partial shard in target")
                prefix += 1
            require(remaining == 0, "extra target rows")
            require(not delta.execute("SELECT 1 FROM delta WHERE n<>0 LIMIT 1").fetchone(),
                    "typed multiset mismatch")
            return prefix
        finally:
            delta.close()


def restore(runner, bundle, directory, resume=False):
    marker = directory / "source.sha256"
    target = directory / "graph"
    if resume:
        require(not directory.is_symlink() and not target.is_symlink()
                and not marker.is_symlink() and marker.read_text() == bundle.sha,
                "not the matching staging directory")
    else:
        directory.mkdir(mode=0o700)
        with marker.open("x") as fp:
            fp.write(bundle.sha)

    with connect(runner, target) as db:
        existing = describe(db)
        require(existing == bundle.schema[:len(existing)], "unexpected target schema")
        if len(existing) < len(bundle.schema):
            # DDL 阶段尚未开始导入数据。异常状态不得补表后继续。
            for name, pair in streams(catalog(existing)):
                rows = scan_table(db, bundle.tables, name, pair)
                require(next(rows, None) is None, "populated incomplete schema")
            for table in bundle.schema[len(existing):]:
                create_table(db, table)
        prefix = verified_prefix(db, bundle)
        for index in range(prefix, len(bundle.shards)):
            shard = bundle.shards[index]
            db.call("begin")
            try:
                for row in bundle.read(index):
                    insert(db, bundle.tables, shard["table"], shard["pair"], row)
                db.call("commit")
            except Exception:
                with suppress(Exception):
                    db.call("rollback")
                raise
    with connect(runner, target) as db:
        require(verified_prefix(db, bundle) == len(bundle.shards), "missing rows on reopen")
    return target


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    cmds = parser.add_subparsers(dest="action", required=True)
    dump = cmds.add_parser("export")
    dump.add_argument("--runner", required=True)
    dump.add_argument("--source", type=Path, required=True)
    dump.add_argument("--version", required=True, help="来源版本，由操作者核实")
    dump.add_argument("--bundle", required=True, type=Path)
    dump.add_argument("--size", type=int, default=512)
    load = cmds.add_parser("import")
    load.add_argument("--runner", required=True)
    load.add_argument("--bundle", required=True, type=Path)
    load.add_argument("--sha256", required=True)
    load.add_argument("--directory", required=True, type=Path)
    load.add_argument("--resume", action="store_true")
    args = parser.parse_args()
    if args.action == "export":
        print(export(args.runner, args.source, args.bundle, args.version, args.size))
    else:
        print(restore(args.runner, Bundle(args.bundle, args.sha256), args.directory, args.resume))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, TypeError, KeyError, IndexError, RuntimeError, OSError,
            sqlite3.Error, subprocess.SubprocessError) as error:
        sys.exit(f"migration: {error}")
