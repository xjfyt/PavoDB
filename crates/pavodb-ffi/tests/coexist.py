"""Check C export ownership and optional same-process dynamic coexistence.

Use only the pinned local wheels. Never use application files or open a file
from one engine with another. These checks do not test static archives.
"""
import argparse
import ctypes as c
import importlib
from importlib.metadata import version
import itertools
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from smoke import ROOT, Reply, ID, SIZE, PTR, U32, check_native, library_path

WHEELS = {"kuzu": "0.11.1", "ladybug": "0.21.2"}
ENGINES = ("pavo", *WHEELS)


def require(condition, reason):
    if not condition:
        raise AssertionError(reason)


def output(*cmd):
    # MSVC diagnostics, paths and headings may use the local code page.
    # Only ASCII symbol names and the macOS install name are compared.
    return subprocess.check_output(cmd, timeout=15).decode("ascii", errors="replace")


def windows_exports(table):
    # dumpbin /exports rows start with decimal ordinal, hex hint and hex RVA.
    # Never filter by the desired prefix: bundled vendor exports must fail.
    names = set()
    for line in table.splitlines():
        fields = line.split()
        if not fields or not fields[0].isdecimal():
            continue
        require("[NONAME]" not in fields, f"unnamed DLL export: {line}")
        if len(fields) < 2 or not re.fullmatch(r"[0-9a-fA-F]+", fields[1]):
            continue
        require(len(fields) >= 4 and re.fullmatch(r"[0-9a-fA-F]{8}", fields[2]),
                f"unexpected DLL export or forwarder: {line}")
        require(fields[3] not in names, f"duplicate DLL export: {line}")
        names.add(fields[3])
    return names


def audit(lib):
    header = (ROOT / "include/pavodb.h").read_text(encoding="utf-8")
    api = set(re.findall(r"\b(pavodb_v1_\w+)\s*\(", re.sub(r"/\*.*?\*/", "", header, flags=re.S)))
    require("pavodb_v1_version" in api, "missing ABI version in header")
    if sys.platform == "darwin":
        ident = output("otool", "-D", lib).splitlines()[1:]
        require(ident == ["@rpath/" + lib.name], f"non-relocatable install name: {ident}")
        table = output("nm", "-gU", lib)
        names = {row.split()[-1].removeprefix("_") for row in table.splitlines() if row.strip()}
    elif sys.platform.startswith("linux"):
        table = output("nm", "-D", "--defined-only", lib)
        names = {row.split()[-1] for row in table.splitlines() if row.strip()}
    elif sys.platform == "win32":
        names = windows_exports(output("dumpbin.exe", "/NOLOGO", "/EXPORTS", lib))
    else:
        raise SystemExit(f"unsupported export check platform: {sys.platform}")
    require(names == api, f"missing exports: {api-names}, unowned exports: {names-api}")
    print(f"{len(api)} versioned exports, no extra definitions", flush=True)


class Embedded:
    def __init__(self, path):
        lib = (c.CDLL(str(path)) if sys.platform == "win32"
               else c.CDLL(str(path), mode=c.RTLD_GLOBAL))

        def symbol(name, *args, result=Reply):
            f = getattr(lib, "pavodb_v1_" + name)
            f.argtypes, f.restype = list(args), result
            return f

        self.release = symbol("release", ID, result=U32)
        self.copy = symbol("copy_json", ID, PTR, SIZE, result=SIZE)
        self.query = symbol("query", ID, PTR, SIZE, PTR, SIZE)
        self.begin = symbol("begin", ID, U32)
        self.commit = symbol("commit", ID)
        self.db = self.ok(symbol("open", PTR, SIZE, U32)(None, 0, 0))
        self.session = self.ok(symbol("session", ID)(self.db))

    def document(self, handle):
        try:
            n = self.copy(handle, None, 0)
            require(n > 0, "invalid JSON handle")
            data = c.create_string_buffer(n)
            require(self.copy(handle, data, n) == n, "truncated JSON")
            return json.loads(data.value)
        finally:
            self.release(handle)

    def ok(self, reply):
        if reply.status:
            raise RuntimeError(self.document(reply.handle) if reply.handle else "internal failure")
        return reply.handle

    def execute(self, query):
        self.ok(self.begin(self.session, 0))
        data = query.encode()
        out = self.document(self.ok(self.query(self.session, data, len(data), None, 0)))
        self.ok(self.commit(self.session))
        return out["rows"]

    def close(self):
        self.release(self.session)
        self.release(self.db)


class Wheel:
    def __init__(self, name, path):
        require(version(name) == WHEELS[name], f"expected {name} {WHEELS[name]}")
        api = importlib.import_module(name)
        try:
            actual = api.Database.get_version()
        except RuntimeError:
            # Ladybug may mask a pybind registration error by falling back
            # to a separately installed C API. Surface the original error.
            if name == "ladybug":
                importlib.import_module("ladybug._lbug")
            raise
        require(str(actual).lstrip("v") == WHEELS[name], "engine mismatch")
        self.db = api.Database(str(path), buffer_pool_size=128 << 20, max_num_threads=2)
        self.conn = api.Connection(self.db)

    def execute(self, query):
        rows = []
        cursor = self.conn.execute(query)
        try:
            while cursor.has_next():
                rows.append(cursor.get_next())
            return rows
        finally:
            cursor.close()

    def close(self):
        self.conn.close()
        self.db.close()


def run_order(lib, order):
    live = []
    with tempfile.TemporaryDirectory() as d:
        try:
            for name in order:
                db = Embedded(lib) if name == "pavo" else Wheel(name, Path(d) / name)
                live.append(db)
                db.execute("CREATE NODE TABLE T(id INT64 PRIMARY KEY)")
                db.execute(f"CREATE (:T {{id:{len(live)}}})")
            for i, db in enumerate(live, 1):
                db.execute(f"CREATE (:T {{id:{i+10}}})")
            for i, db in enumerate(live, 1):
                rows = db.execute("MATCH (v:T) RETURN v.id ORDER BY v.id")
                require(rows == [[i], [i+10]], f"unexpected {order[i-1]} result: {rows}")
        finally:
            for db in reversed(live):
                db.close()
    print(" + ".join(order), "passed", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--wheels", action="store_true",
                        help="test each pinned wheel with PavoDB in both orders")
    parser.add_argument("--triple", action="store_true",
                        help="also require both third-party wheels to coexist")
    parser.add_argument("--order", nargs="+", choices=ENGINES, help=argparse.SUPPRESS)
    args = parser.parse_args()
    lib = library_path(args.directory.resolve(strict=True))
    if args.order:
        run_order(lib, args.order)
        return
    audit(lib)
    with tempfile.TemporaryDirectory() as temp:
        dest = Path(temp)
        check_native(lib.parent, dest)
        print("C client ran with relocated library", flush=True)
        if args.wheels or args.triple:
            orders = [pair for wheel in WHEELS for pair in (("pavo", wheel), (wheel, "pavo"))]
            if args.triple:
                # Check the two native extensions alone before adding PavoDB.
                orders.extend(itertools.permutations(WHEELS))
                orders.extend(itertools.permutations(ENGINES))
            for order in orders:
                subprocess.run([sys.executable, str(Path(__file__).resolve()), str(dest),
                                "--order", *order], check=True, timeout=45)


if __name__ == "__main__":
    main()
