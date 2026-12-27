"""Replay JSON integer boundaries and duplicate-field rejection on native preview hosts."""
import argparse
import ctypes
from http.client import HTTPConnection
import json
from pathlib import Path
import runpy
import secrets
import subprocess
import sys
import tempfile

from cases import Step, ids, op, sql
from run import encoded, replay

CRATES = Path(__file__).resolve().parents[2] / "crates"
DDL = "CREATE NODE TABLE V(id INT64 PRIMARY KEY)"
INSERT = "CREATE (:V {id:1})"
READ = "MATCH (v:V) RETURN v.id AS id"
RETURN = "RETURN $x AS x"
LOW, HIGH, WIDE = -(2**63) - 1, 2**64, 2**63
# Keep both keys on the wire. A dictionary would erase the case we are testing.
DUPLICATE = r'{"x":[{"k":1,"\u006b":2}]}'


def duplicate_query(**fields):
    return encoded(fields)[:-1] + ',"params":' + DUPLICATE + '}'


def expect(actual, expected):
    if encoded(actual) != encoded(expected):
        raise ValueError(f"expected {expected!r}, got {str(actual)[:200]}")


def invoke(*command, data="", status=0, diagnostic=None):
    proc = subprocess.run(command, input=data.encode(), capture_output=True, timeout=30)
    if proc.returncode != status:
        raise RuntimeError(f"exit {proc.returncode}: {proc.stderr[:200]}")
    if diagnostic is not None:
        expect(proc.stdout.decode(), "")
        if diagnostic not in proc.stderr:
            raise ValueError(f"expected {diagnostic!r}, got {proc.stderr[:200]}")
    return proc.stdout


def cli(binary, root):
    command = [binary, ":memory:", "--format", "json", "-c", RETURN]
    path = root / "params.json"
    controls = [-WIDE, WIDE - 1, str(HIGH), float(HIGH)]
    for value, reason in [(controls, None), ([LOW], b"JSON integer"),
                          ([HIGH], b"JSON integer"), ([WIDE], b"bind:")]:
        params = encoded({"x": value})
        path.write_text(params, encoding="utf-8")
        for option, arg in [("--params", params), ("--params-file", path)]:
            if reason:
                invoke(*command, option, arg, status=1, diagnostic=reason)
            else:
                expect(json.loads(invoke(*command, option, arg))["rows"], [[controls]])
    path.write_text(DUPLICATE, encoding="utf-8")
    for option, arg in [("--params", DUPLICATE), ("--params-file", path)]:
        invoke(*command, option, arg, status=1, diagnostic=b"duplicate JSON field")


def runner(binary):
    steps = [op("open"), sql(DDL), op("begin"), sql(INSERT),
             sql(RETURN, params={"x": HIGH}, errors=("protocol",)), op("commit"),
             op("begin"), sql("CREATE (:V {id:2})"),
             sql(RETURN, params={"x": [WIDE]}, errors=("bind",)),
             Step({"op": "commit"}, errors=("transaction",)), op("rollback"),
             op("close"), op("open"), ids(1)]
    result = replay([binary], steps, 30)
    if result["status"] != "pass":
        raise ValueError(result.get("reason") or result["status"])

    # Send the raw frame between begin and commit without passing it through a dict.
    lines = [encoded(dict(id=1, op="open", path=":memory:")), encoded(dict(id=2, op="begin")),
             duplicate_query(id=3, op="execute", query=RETURN),
             encoded(dict(id=4, op="execute", query=RETURN, params={"x": 7})),
             encoded(dict(id=5, op="commit"))]
    raw = invoke(binary, data="\n".join(lines) + "\n")
    opened, begun, bad, good, committed = map(json.loads, raw.splitlines())
    expect([(r["id"], r["ok"], r["inTransaction"]) for r in (opened, begun, good, committed)],
           [(1, True, False), (2, True, True), (4, True, True), (5, True, False)])
    expect([bad["id"], bad["ok"], bad["stage"], "unique fields" in bad["error"]],
           [None, False, "protocol", True])
    expect(good["rows"], [[7]])


def disk(binary, root):
    path = root / "disk.pavo"
    invoke(binary, "--create", path, "--script", "--atomic", data=f"{DDL};{INSERT};")
    query = "MATCH (v:V {id:$x}) RETURN v.id AS id"
    lines = [duplicate_query(op="query", query=query)]
    lines.extend(encoded(dict(op="query", query=query, params={"x": x})) for x in (LOW, WIDE, 1))
    lines.append(encoded(dict(op="next")))
    raw = invoke(binary, "--disk-session", path, data="\n".join(lines) + "\n")
    bad, first, second, batch, end = map(json.loads, raw.splitlines())
    expect([bad["type"], bad["code"], "unique fields" in bad["message"]],
           ["error", "protocol", True])
    expect([(r["type"], r["code"]) for r in (first, second)],
           [("error", "protocol"), ("error", "bind")])
    expect(batch, dict(type="batch", columns=["id"], rows=[[1]]))
    expect(end, dict(type="done", revision=0))


def knowledge(binary, root):
    request = dict(op="catchUp", source=str(root / "source"), path=str(root / "dest"), limit=HIGH)
    result = json.loads(invoke(binary, data=encoded(request), status=1))
    expect([result["ok"], result["stage"], "JSON integer" in result["message"]],
           [False, "request", True])

    path = root / "ledger.pavo"
    create = encoded(dict(op="create", path=str(path), stream="wire"))
    head = json.loads(invoke(binary, data=create))["result"]
    expect(head["seq"], 0)
    before = path.read_bytes()
    fact = dict(subject="<urn:s>", predicate="<urn:p>", object="<urn:o>")
    claim = dict(id="claim", fact=fact, locator="line-1", qualifiers={"k": "first"})
    origin = dict(dataset="test", system="local", document="doc")
    revision = dict(origin=origin, revision=1, body=dict(assertions=[claim]))
    batch = dict(id="batch", recordedAt=1, revisions=[revision])
    valid = encoded(dict(op="append", path=str(path), batch=batch))
    expect(valid.count('"k":"first"'), 1)
    duplicate = valid.replace('"k":"first"', r'"k":"first","\u006b":"second"')
    bad = json.loads(invoke(binary, data=duplicate, status=1))
    expect([bad["ok"], bad["stage"], "duplicate JSON field" in bad["message"]],
           [False, "request", True])
    expect(path.read_bytes() == before, True)
    current = json.loads(invoke(binary, data=encoded(dict(op="head", path=str(path)))))
    expect(current["result"]["head"], head)
    receipt = json.loads(invoke(binary, data=valid))["result"]
    expect([receipt["written"], receipt["checkpoint"]["seq"]], [True, 1])


def native(directory):
    sys.path.insert(0, str(CRATES / "pavodb-ffi/tests"))
    try:
        from coexist import Embedded, ID, Reply, library_path
    finally:
        sys.path.pop(0)
    lib = library_path(directory)
    rollback = ctypes.CDLL(str(lib)).pavodb_v1_rollback
    rollback.argtypes, rollback.restype = [ID], Reply
    db = Embedded(lib)

    def send(query, params=b""):
        data = query.encode()
        return db.query(db.session, data, len(data), params, len(params))

    try:
        db.execute(DDL)
        for params, stage in [(encoded({"x": HIGH}), "ffi"), (encoded({"x": WIDE}), "bind"),
                              (DUPLICATE, "ffi")]:
            db.ok(db.begin(db.session, 0))
            db.document(db.ok(send(INSERT)))
            bad = send(RETURN, params.encode())
            expect([bad.status, db.document(bad.handle)["stage"]], [1, stage])
            commit = db.commit(db.session)
            expect([commit.status, db.document(commit.handle)["stage"]], [1, "transaction"])
            db.ok(rollback(db.session))
            expect(db.execute(READ), [])
        db.execute(INSERT)
        expect(db.execute(READ), [[1]])
    finally:
        db.close()


def http(binary, root):
    # Reuse the server test's loopback startup and shutdown. Check HTTP status even under -O.
    listening = runpy.run_path(str(CRATES / "pavodb-server/tests/smoke.py"))["listening"]
    read, write = root / "read", root / "write"
    token = secrets.token_hex(32)
    read.write_text(secrets.token_hex(32), encoding="ascii")
    write.write_text(token, encoding="ascii")

    def post(addr, statements, status=200):
        return post_raw(addr, encoded(dict(readOnly=False, statements=statements)), status)

    def post_raw(addr, body, status):
        conn = HTTPConnection(*addr, timeout=10)
        try:
            conn.request("POST", "/v1/transaction", body,
                         {"Content-Type": "application/json", "Authorization": "Bearer " + token})
            response = conn.getresponse()
            obj = json.loads(response.read())
            expect([response.status, obj["ok"]], [status, status == 200])
            return obj
        finally:
            conn.close()

    with listening([binary, "--database", root / "server.pavo", "--create", "--listen",
                    "127.0.0.1:0", "--read-token-file", read, "--write-token-file", write]) as addr:
        post(addr, [dict(query=DDL)])
        for x, status, stage in [(LOW, 400, "protocol"), (WIDE, 422, "bind")]:
            bad = dict(query=RETURN, params={"x": x})
            error = post(addr, [dict(query=INSERT), bad], status)
            expect([error["stage"], error.get("statementIndex")],
                   [stage, 1 if stage == "bind" else None])
            expect(post(addr, [dict(query=READ)])["results"][0]["rows"], [])
        body = ('{"readOnly":false,"statements":[' + encoded(dict(query=INSERT))
                + ',' + duplicate_query(query=RETURN) + ']}')
        error = post_raw(addr, body, 400)
        expect([error["stage"], error.get("statementIndex")], ["protocol", None])
        expect(post(addr, [dict(query=READ)])["results"][0]["rows"], [])
        result = post(addr, [dict(query=INSERT), dict(query=READ)])
        expect(result["results"][-1]["rows"], [[1]])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    directory = parser.parse_args().bin_dir.resolve()
    suffix = ".exe" if sys.platform == "win32" else ""
    with tempfile.TemporaryDirectory(prefix="pavo-integers-") as tmp:
        root = Path(tmp)
        pavo = directory / ("pavo" + suffix)
        checks = [(cli, pavo, root), (runner, directory / ("pavo-runner" + suffix)),
                  (disk, pavo, root), (knowledge, directory / ("pavo-knowledge" + suffix), root),
                  (native, directory), (http, directory / ("pavodb-server" + suffix), root)]
        for check, *args in checks:
            try:
                check(*args)
            except Exception as error:
                raise SystemExit(f"{check.__name__} FAIL: {error}") from error
            print(check.__name__, "PASS")


if __name__ == "__main__":
    main()
