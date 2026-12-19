"""Observe HTTP token withdrawal without replacing the running process."""

from http.client import HTTPConnection, RemoteDisconnected
import json
from pathlib import Path
import secrets
import sys
import tempfile
import time

from lifecycle import COUNT, READ
from smoke import listening, request


STATUS = "/v1/status"
TX = "/v1/transaction"
INSERT = {"query": "CREATE (:V {id:2})"}


def replace(path, value):
    temporary = path.with_suffix(".next")
    temporary.write_bytes(value.encode("ascii"))
    temporary.replace(path)


def stopped(addr, *tokens):
    for token in tokens:
        assert request(addr, STATUS, token, expected=401)["stage"] == "unauthorized"
        request(addr, TX, token, {"readOnly": False, "statements": [INSERT]}, 401)
    assert request(addr, "/healthz", None) == {"ok": True}


def interrupted(conn):
    try:
        reply = conn.getresponse()
        assert reply.status == 401, reply.status
        assert json.loads(reply.read())["stage"] == "unauthorized"
    except (RemoteDisconnected, ConnectionError):
        pass  # Revocation may interrupt an open connection immediately.


def active(addr, token):
    until = time.monotonic() + 2
    while request(addr, STATUS, token)["available"] != 0:
        assert time.monotonic() < until, "no active HTTP worker observed"


def check(binary, root):
    read, write, new = (secrets.token_hex(32) for _ in range(3))
    r, w = root / "reader", root / "writer"
    replace(r, read)
    replace(w, write)
    args = [binary, "--database", root / "ordinary.pavo", "--read-token-file", r,
            "--write-token-file", w, "--listen", "127.0.0.1:0", "--workers", "1"]
    with listening([*args, "--create"]) as addr:
        request(addr, TX, write, {"readOnly": False, "statements": [
            {"query": "CREATE NODE TABLE V(id INT64 PRIMARY KEY)"}]})
        replace(r, read + "\r\n")
        assert not request(addr, STATUS, read)["writable"]
        assert request(addr, STATUS, write)["writable"]
        conn = HTTPConnection(*addr, timeout=3)
        try:
            body = json.dumps({"readOnly": False, "statements": [INSERT, {"query": READ}]})
            conn.request("POST", TX, body, {"Authorization": "Bearer " + write,
                                          "Content-Type": "application/json"})
            active(addr, read)
            replace(w, new)
            interrupted(conn)
        finally:
            conn.close()
        stopped(addr, read, write, new)
        replace(w, write)
        stopped(addr, read, write, new)

    # Only an explicit restart activates the replacement credential.
    replace(w, new)
    with listening(args) as addr:
        assert request(addr, STATUS, new)["writable"]
        request(addr, STATUS, write, expected=401)
        assert request(addr, "/v1/query", read, {"query": COUNT})["results"][0]["rows"] == [[0]]
        request(addr, TX, new, {"readOnly": False, "statements": [INSERT]})
        # An admitted client holding back the request body must be interrupted
        # even when no fresh request is polling the token files.
        conn = HTTPConnection(*addr, timeout=3)
        try:
            conn.putrequest("POST", "/v1/query")
            conn.putheader("Authorization", "Bearer " + read)
            conn.putheader("Content-Type", "application/json")
            conn.putheader("Content-Length", "256")
            conn.endheaders()
            active(addr, new)
            r.unlink()
            interrupted(conn)
        finally:
            conn.close()
        replace(r, read)
        stopped(addr, read, new)

    with listening(args) as addr:
        assert request(addr, "/v1/query", read, {"query": COUNT})["results"][0]["rows"] == [[1]]
        replace(w, "invalid")
        stopped(addr, read, new)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O")
    with tempfile.TemporaryDirectory(prefix="pavo-http-rotation-") as tmp:
        check(Path(sys.argv[1]).resolve(strict=True), Path(tmp))
    print("HTTP withdrawal and restart checks passed")
