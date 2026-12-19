"""Load an already-built cdylib, exercise both native C and ctypes clients."""
import argparse
import ctypes as c
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
ID, U32, SIZE, PTR = c.c_uint64, c.c_uint32, c.c_size_t, c.c_char_p


class Reply(c.Structure):
    _fields_ = [("status", U32), ("reserved", U32), ("handle", ID)]


def library_path(directory):
    if sys.platform == "win32":
        return directory / "pavodb_ffi.dll"
    if sys.platform == "darwin":
        return directory / "libpavodb_ffi.dylib"
    if sys.platform.startswith("linux"):
        return directory / "libpavodb_ffi.so"
    raise SystemExit(f"unsupported native client platform: {sys.platform}")


def compile_command(library, exe):
    include = ROOT / "include"
    source = ROOT / "tests/embed.c"
    if sys.platform == "win32":
        # Cargo's MSVC cdylib emits an import library alongside the DLL.
        imports = library.with_name(library.name + ".lib")
        return ["cl.exe", "/nologo", "/std:c11", "/utf-8", "/TC", "/W4", "/WX",
                f"/I{include}", source, f"/Fe{exe}", "/link", imports]
    origin = "@loader_path" if sys.platform == "darwin" else "$ORIGIN"
    return [os.environ.get("CC", "cc"), "-std=c11", "-Wall", "-Wextra", "-Werror",
            "-I", include, source, "-L", library.parent, "-lpavodb_ffi",
            f"-Wl,-rpath,{origin}", "-o", exe]


def check_native(directory, tmp):
    library = library_path(directory)
    exe = tmp / ("pavodb-embed.exe" if sys.platform == "win32" else "pavodb-embed")
    if not library.is_file():
        raise FileNotFoundError(library)
    # Keep MSVC's object and linker byproducts outside the source tree. Link
    # with the build directory first, then deploy just the runtime library.
    subprocess.run(compile_command(library, exe), cwd=tmp, check=True, timeout=90)
    shutil.copy2(library, tmp / library.name)
    env = os.environ.copy()
    for key in ("DYLD_LIBRARY_PATH", "LD_LIBRARY_PATH"):
        env.pop(key, None)
    result = subprocess.check_output([exe], cwd=tmp, env=env, timeout=30)
    if json.loads(result) != {"columns": ["n"], "rows": [[2**63 - 1]]}:
        raise AssertionError("unexpected C client result")


def check_python(directory, tmp):
    assert c.sizeof(Reply) == 16 and Reply.handle.offset == 8
    engine = c.CDLL(str(library_path(directory)))

    def fn(name, *args, out=Reply):
        f = getattr(engine, "pavodb_v1_" + name)
        f.argtypes, f.restype = list(args), out
        return f

    assert fn("version", out=U32)() == 1
    open_db = fn("open", PTR, SIZE, U32)
    session = fn("session", ID)
    begin = fn("begin", ID, U32)
    commit, rollback, cancel = [fn(name, ID) for name in ("commit", "rollback", "cancel")]
    prepare = fn("prepare", ID, PTR, SIZE)
    run = fn("run", ID, ID, PTR, SIZE)
    execute = fn("query", ID, PTR, SIZE, PTR, SIZE)
    release = fn("release", ID, out=U32)
    copy = fn("copy_json", ID, c.c_void_p, SIZE, out=SIZE)

    def drop(h):
        assert release(h) == 0
        assert release(h) == 1

    def document(h):
        n = copy(h, None, 0)
        assert n > 1
        buffer = c.create_string_buffer(n)
        assert copy(h, buffer, n) == n and buffer.raw[-1] == 0
        drop(h)
        return json.loads(buffer.raw[:-1])

    def ok(response):
        assert response.reserved == 0
        if response.status:
            raise AssertionError(document(response.handle) if response.handle else "internal")
        return response.handle

    def error(reply, stage):
        assert reply.status == 1 and reply.reserved == 0
        body = document(reply.handle)
        assert body["stage"] == stage and body["error"], body
        return body["error"]

    def query(s, text, params=b""):
        encoded = text.encode()
        return execute(s, encoded, len(encoded), params, len(params))

    error(open_db(None, 1, 1), "ffi")
    error(open_db(None, 0, 42), "ffi")
    path = tmp / "离线.pavo"
    encoded = str(path).encode("utf-8")
    error(open_db(encoded, len(encoded), 1), "storage")
    error(open_db(encoded, len(encoded), 4), "storage")
    assert not path.exists()
    db = ok(open_db(encoded, len(encoded), 3))
    writer, reader = ok(session(db)), ok(session(db))
    assert copy(db, None, 0) == 0
    error(session(reader), "ffi")
    drop(db)
    error(session(db), "ffi")
    error(execute(writer, b"\xff", 1, None, 0), "ffi")
    ddl = "CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING)"
    error(query(writer, ddl), "transaction")
    ok(begin(writer, 0))
    document(ok(query(writer, ddl)))
    ok(commit(writer))
    create = b"CREATE (:V {id:$id,name:$name})"
    plan = ok(prepare(writer, create, len(create)))
    params = json.dumps({"id": 1, "name": "资料 ' $x"}, ensure_ascii=False).encode()
    read = "MATCH (v:V) RETURN v.name AS name"
    # A multi-statement prepare must reject the whole input. Unlike a
    # query error, it must not poison an active transaction.
    batch = b"CREATE (:V {id:7}); RETURN 8"
    ok(begin(writer, 0))
    error(prepare(writer, batch, len(batch)), "parse")
    ok(commit(writer))
    ok(begin(writer, 0))
    document(ok(query(writer, "CREATE (:V {id:6})")))
    error(query(writer, batch.decode()), "parse")
    error(commit(writer), "transaction")
    ok(rollback(writer))
    assert document(ok(query(reader, "RETURN ';' AS s; // trailing ;")))["rows"] == [[";"]]
    ok(begin(reader, 1))
    ok(begin(writer, 0))
    document(ok(run(writer, plan, params, len(params))))
    ok(commit(writer))
    assert not document(ok(query(reader, read)))["rows"]
    ok(commit(reader))
    assert document(ok(query(reader, read)))["rows"] == [["资料 ' $x"]]
    ok(begin(writer, 0))
    document(ok(query(writer, "MATCH (n:V) SET n.name='discard'")))
    error(query(writer, read, b"[]"), "ffi")
    error(commit(writer), "transaction")
    ok(rollback(writer))
    # A successful mutation producing >16 MiB of JSON must not commit.
    # Keep the input and working set within the independent query limits.
    ok(begin(writer, 0))
    huge = json.dumps({"s": "a" * 1_000_000}).encode()
    projection = ",".join(f"$s AS c{i}" for i in range(17))
    message = error(query(writer, "MATCH (n:V) SET n.name='oversize' RETURN " + projection,
                          huge), "budget")
    assert "16 MiB" in message
    # The first session is still rollback-only, but its private update and
    # the writer lease must both be gone before the host sends rollback.
    ok(begin(reader, 0))
    assert document(ok(query(reader, read)))["rows"] == [["资料 ' $x"]]
    ok(commit(reader))
    error(commit(writer), "transaction")
    ok(rollback(writer))
    assert document(ok(query(reader, read)))["rows"] == [["资料 ' $x"]]
    ok(cancel(writer))  # an idle cancellation cannot affect the next request
    ok(begin(writer, 0))
    error(run(writer, plan, params, len(params)), "constraint")
    error(commit(writer), "transaction")
    ok(rollback(writer))
    ok(begin(writer, 0))
    document(ok(query(writer, "MATCH (n:V) SET n.name='also discarded'")))
    drop(writer)
    drop(reader)
    before = path.read_bytes()
    error(open_db(encoded, len(encoded), 3), "storage")
    assert path.read_bytes() == before
    drop(ok(open_db(encoded, len(encoded), 2)))  # original open-or-create mode
    db = ok(open_db(encoded, len(encoded), 4))
    reader = ok(session(db))
    assert document(ok(query(reader, read)))["rows"] == [["资料 ' $x"]]
    drop(reader)
    drop(db)
    before = path.read_bytes()
    db = ok(open_db(encoded, len(encoded), 1))
    reader = ok(session(db))
    error(begin(reader, 0), "transaction")
    assert document(ok(query(reader, read)))["rows"] == [["资料 ' $x"]]
    drop(reader)
    drop(db)
    drop(plan)
    assert path.read_bytes() == before


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to enable checks")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("directory", type=Path)
    args = cli.parse_args()
    directory = args.directory.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="pavodb ffi-") as scratch:
        check_native(directory, Path(scratch))
        check_python(directory, Path(scratch))
    print("PavoDB C ABI v1: C11 and Python ctypes passed")
