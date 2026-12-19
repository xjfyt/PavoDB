"""Exercise in-flight read cancellation, slow streams and admission churn on real local sockets."""

from http.client import HTTPConnection
import json
from pathlib import Path
import secrets
import select
import socket
import sys
import tempfile
import time

from bolt_smoke import (FAILURE, RECORD, SUCCESS, Fixture, closed, connect, execute, expect,
                        message, pull, run, user, writer_ready)
from smoke import listening, request


READ = "UNWIND range(1,1000) AS i UNWIND range(1,1000) AS j RETURN count(*) AS n"
COUNT = "MATCH (v:V) RETURN count(*)"
RESET = message(0x0f)
BEGIN = message(0x11, {})


def long_read(conn):
    conn.sendall(run(READ))
    # The interleaving must actually be observed. A completed query cannot count.
    assert not select.select([conn], [], [], 0.005)[0], "read already finished"


def pending_write(conn):
    conn.sendall(BEGIN)
    expect(conn, SUCCESS)
    execute(conn, "CREATE (:V {id:2,team:'A'})")


def interrupt(addr, owner, control):
    with connect(addr, owner) as conn:
        conn.sendall(run(READ, tx_timeout=10))
        assert b"TimedOut" in expect(conn, FAILURE)
        conn.sendall(RESET)
        expect(conn, SUCCESS)
        pending_write(conn)
        long_read(conn)
        conn.sendall(RESET)
        assert b"TimedOut" in expect(conn, FAILURE)
        expect(conn, SUCCESS)
        writer_ready(control)
        execute(conn, COUNT, 1)
    with connect(addr, owner) as conn:
        pending_write(conn)
        long_read(conn)
        # Close without RESET or transaction acknowledgement.
    writer_ready(control)
    execute(control, COUNT, 1)


def slow_consumer(addr, owner, control):
    with connect(addr, owner) as conn:
        conn.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        pending_write(conn)
        text = "x" * 200
        conn.sendall(run(f"UNWIND range(1,30000) AS i RETURN '{text}' AS body"))
        expect(conn, SUCCESS)
        conn.sendall(pull())
        assert text.encode() in expect(conn, RECORD)
        # Stop draining a multi-MiB stream. A partial response may force
        # connection closure; the private writer must still be released.
        conn.sendall(RESET)
        writer_ready(control)
        execute(control, COUNT, 1)


def scope_change(addr, reader, owner):
    with connect(addr, reader) as conn:
        execute(conn, COUNT, 1)
        owner.sendall(BEGIN)
        expect(owner, SUCCESS)
        execute(owner, "MATCH (v:V {id:1}) SET v.team='B'")
        conn.sendall(BEGIN)
        expect(conn, SUCCESS)
        long_read(conn)
        owner.sendall(message(0x12))
        expect(owner, SUCCESS)
        assert b"AuthorizationExpired" in expect(conn, FAILURE)
        closed(conn)
    with connect(addr, reader) as fresh:
        execute(fresh, COUNT, 0)
    execute(owner, COUNT, 1)


def rotate(addr, owner, fixture):
    replacement = user("replacement", "write")
    with connect(addr, owner) as conn:
        pending_write(conn)
        long_read(conn)
        fixture.data.update(revision=2, users=[replacement])
        fixture.replace()
        closed(conn)
    # The periodic reload may still be waiting for the next tick. Only a
    # successful authenticated connection can prove admission resumed.
    until = time.monotonic() + 5
    while True:
        try:
            with connect(addr, replacement) as writer:
                writer_ready(writer)
                execute(writer, COUNT, 1)
                return
        except (ConnectionError, EOFError):
            assert time.monotonic() < until, "replacement never admitted"
            time.sleep(0.02)


def bolt(binary, root):
    owner = user("owner", "write")
    reader = user("scoped", "projected", scope=[
        {"table": "V", "fields": ["id"], "equals": [{"field": "team", "value": "A"}]},
    ])
    fixture = Fixture(binary, root, [owner, reader])
    with fixture.server("--create", "--workers", "4") as addr:
        with connect(addr, owner) as control:
            execute(control, "CREATE NODE TABLE V(id INT64 PRIMARY KEY, team STRING)")
            execute(control, "CREATE (:V {id:1,team:'A'})")
            interrupt(addr, owner, control)
            slow_consumer(addr, owner, control)
            scope_change(addr, reader, control)
        rotate(addr, owner, fixture)


def http(binary, root):
    read, write = secrets.token_hex(32), secrets.token_hex(32)
    r, w = root / "r", root / "w"
    r.write_text(read, encoding="ascii")
    w.write_text(write, encoding="ascii")
    args = [binary, "--database", root / "http.pavo", "--read-token-file", r,
            "--write-token-file", w, "--listen", "127.0.0.1:0", "--workers", "1", "--create"]
    tx = "/v1/transaction"
    insert = {"query": "CREATE (:V {id:2})"}
    with listening(args) as addr:
        request(addr, tx, write, {"readOnly": False, "statements": [
            {"query": "CREATE NODE TABLE V(id INT64 PRIMARY KEY)"}]})
        assert request(addr, "/v1/status", read)["available"] == 1
        stalled = HTTPConnection(*addr, timeout=5)
        try:
            body = json.dumps({"readOnly": False, "statements": [insert, {"query": READ}]})
            stalled.request("POST", tx, body, {"Authorization": "Bearer " + write,
                                              "Content-Type": "application/json"})
            until = time.monotonic() + 2
            while request(addr, "/v1/status", read)["available"] != 0:
                assert time.monotonic() < until, "no active HTTP worker observed"
        finally:
            stalled.close()
        until = time.monotonic() + 2
        while request(addr, "/v1/status", read)["available"] != 1:
            assert time.monotonic() < until, "HTTP worker not released"
            time.sleep(0.01)
        assert request(addr, "/v1/query", read, {"query": COUNT})["results"][0]["rows"] == [[0]]
        request(addr, tx, write, {"readOnly": False, "statements": [insert]})
        assert request(addr, "/v1/query", read, {"query": COUNT})["results"][0]["rows"] == [[1]]


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O")
    server = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="pavo-lifecycle-") as tmp:
        bolt(server, Path(tmp))
        http(server, Path(tmp))
    print("Bolt and HTTP in-flight lifecycle checks passed")
