"""Start the real binary on loopback and exercise its JSON protocol."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit


@contextmanager
def listening(args):
    with subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True) as child:
        try:
            line = child.stdout.readline()
            if not line.startswith("listening http://127.0.0.1:"):
                raise RuntimeError(child.stderr.read(2048))
            address = urlsplit(line.split()[1])
            yield address.hostname, address.port
        finally:
            child.terminate()
            try:
                child.wait(timeout=15)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
        assert child.returncode == 0, child.stderr.read(2048)


def request(addr, path, token, payload=None, expected=200, **headers):
    conn = HTTPConnection(*addr, timeout=10)
    try:
        headers.setdefault("Content-Type", "application/json")
        if token:
            headers["Authorization"] = "Bearer " + token
        conn.request("POST" if payload is not None else "GET", path,
                     None if payload is None else json.dumps(payload), headers)
        resp = conn.getresponse()
        data = json.loads(resp.read())
        assert resp.status == expected, (resp.status, str(data)[:150])
        assert data["ok"] == (expected == 200)
        assert resp.getheader("Cache-Control") == "no-store"
        if expected == 401:
            assert resp.getheader("WWW-Authenticate") == "Bearer"
        if expected == 405:
            assert resp.getheader("Allow") == ("GET" if payload is not None else "POST")
        return data
    finally:
        conn.close()


def check_framing(addr, token):
    for header, value, status in [
            ("Content-Length", str(2 * 1024 * 1024 + 1), 413),
            ("Content-Type", "text/plain", 415),
            ("Authorization", "Bearer " + token, 401)]:
        conn = HTTPConnection(*addr, timeout=10)
        try:
            conn.putrequest("POST", "/v1/query")
            conn.putheader("Authorization", "Bearer " + token)
            conn.putheader("Content-Type", "application/json")
            conn.putheader(header, value)
            # The server must reject the size from the headers alone.
            conn.endheaders()
            response = conn.getresponse()
            assert response.status == status, response.status
            assert not json.loads(response.read())["ok"]
        finally:
            conn.close()


def check(binary, root):
    read, write = secrets.token_hex(32), secrets.token_hex(32)
    db, r, w = (root / name for name in ("db.pavo", "read", "write"))
    r.write_text(read + "\n")
    w.write_text(write)
    base = [binary, "--database", db, "--read-token-file", r]
    rw = [*base, "--write-token-file", w]
    port = ["--listen", "127.0.0.1:0"]

    def refused(args):
        result = subprocess.run(args, capture_output=True, text=True, timeout=5)
        assert result.returncode != 0
        for key in (read, write):
            assert key not in result.stderr + result.stdout

    refused([*rw, *port])
    refused([*base, *port, "--create"])
    refused([*rw, "--listen", "0.0.0.0:0", "--create"])
    refused([*base, "--write-token-file", r, *port, "--create"])
    assert not db.exists()
    query, tx = "/v1/query", "/v1/transaction"
    count = {"query": "MATCH (v:V) RETURN count(*) AS n"}
    insert = {"query": "CREATE (:V {id:$id})", "params": {"id": 1}}
    ddl = {"query": "CREATE NODE TABLE V(id INT64 PRIMARY KEY)"}
    with listening([*rw, *port, "--create"]) as addr:
        request(addr, "/healthz", None)
        request(addr, "/healthz", None, {}, 405)
        request(addr, "/v1/status", read, {}, 405)
        request(addr, query, read, expected=405)
        check_framing(addr, read)
        request(addr, "/v1/status", None, expected=401)
        request(addr, query, "bad", count, 401)
        status = request(addr, "/v1/status", read)
        assert not status["writable"] and str(root) not in str(status)
        assert request(addr, "/v1/status", write)["writable"]
        request(addr, query + "?bad", read, count, 403)
        request(addr, query, read, count, 403, Origin="https://example.org")
        request(addr, query, read, count, 415, **{"Content-Type": "text/plain"})
        request(addr, query, read, dict(count, extra=True), 400)
        request(addr, query, read, dict(count, params=[]), 400)
        request(addr, query, read, dict(count, params=None), 400)
        request(addr, query, read, ["RETURN 1", {}], 400)
        request(addr, tx, write, [False, [ddl]], 400)
        request(addr, tx, write, {"readOnly": False, "statements": [[ddl["query"], {}]]}, 400)
        too_long = {"query": "x" * (1024 * 1024 + 1)}
        assert request(addr, query, read, too_long, 413)["statementIndex"] == 0
        request(addr, tx, write, {"statements": []}, 400)
        request(addr, tx, write, {"statements": [count] * 129}, 400)
        request(addr, tx, read, {"readOnly": False, "statements": [ddl]}, 403)
        request(addr, tx, write, {"statements": [ddl]}, 403)
        request(addr, query, write, ddl, 403)
        request(addr, "/v1/explain", read, ddl)
        request(addr, query, read, count, 422)
        ok = request(addr, tx, write, {"readOnly": False, "statements": [ddl, insert, count]})
        assert ok["results"][-1] == {"columns": ["n"], "rows": [[1]]}
        plan = request(addr, "/v1/explain", read, count)
        assert plan["results"][0]["rows"][0][1] == "NodeCount"
        second = dict(insert, params={"id": 2})
        for bad, status, stage in [(insert, 409, "constraint"), ({"query": "!"}, 422, "parse"),
                                   (too_long, 413, "budget")]:
            failure = request(addr, tx, write, {"readOnly": False, "statements": [second, bad]}, status)
            assert failure["statementIndex"] == 1 and failure["stage"] == stage, failure
            assert request(addr, query, read, count)["results"][0]["rows"] == [[1]]
        # Each result fits. Combined output must be rejected before commit.
        large = {"query": "RETURN $x AS x", "params": {"x": "x" * 200000}}
        request(addr, tx, write, {"readOnly": False, "statements": [second, large]}, 200)
        # Obtain expansion from a small input without exceeding the request cap.
        big = dict(large, query="UNWIND [1,2,3,4,5,6,7,8] AS i RETURN $x AS x")
        third = dict(insert, params={"id": 3})
        failure = request(addr, tx, write, {"readOnly": False, "statements": [third] + [big]*6}, 413)
        assert failure["statementIndex"] == 6 and failure["stage"] == "budget", failure

        def reader(_):
            assert request(addr, query, read, count)["results"][0]["rows"] == [[2]]

        with ThreadPoolExecutor(max_workers=3) as pool:
            list(pool.map(reader, range(18)))
        status = request(addr, "/v1/status", read)
        assert status["completed"] >= 21 and status["errors"] >= 8
    refused([*rw, *port, "--create"])
    with listening([*base, *port]) as addr:
        request(addr, query, write, count, 401)
        request(addr, tx, read, {"readOnly": False, "statements": [insert]}, 403)
        reader(0)
    with listening([*rw, *port]) as addr:
        reader(0)
        request(addr, tx, write, {"readOnly": False, "statements": [third]})
    print("HTTP smoke passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        check(str(Path(sys.argv[1]).resolve()), Path(temp))
