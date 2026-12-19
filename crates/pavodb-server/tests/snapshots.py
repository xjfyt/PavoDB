"""Exercise pinned reads, revocation and shared transaction limits on local services."""

from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
import json
from pathlib import Path
import secrets
import socket
import sys
import tempfile
import threading
import time

from bolt_smoke import (FAILURE, MAGIC, OFFER, RECORD, SUCCESS, Fixture, closed, connect, execute, expect,
                        message, pack, pull, run, user, writer_ready)
from lifecycle import BEGIN, COUNT, READ, RESET
from smoke import listening, request


COMMIT = message(0x12)
IDS = "MATCH (v:V) RETURN v.id ORDER BY v.id"
PENDING = "CREATE (:V {id:4,team:'A'})"


def first(conn):
    conn.sendall(BEGIN)
    expect(conn, SUCCESS)
    conn.sendall(run(IDS) + pull(1))
    expect(conn, SUCCESS)
    assert expect(conn, RECORD) == b"\xb1\x71\x91" + pack(1)
    assert b"has_more" in expect(conn, SUCCESS)


def snapshots(addr, control, reader, scoped):
    with connect(addr, reader) as full, connect(addr, scoped) as view:
        first(full)
        first(view)
        control.sendall(BEGIN)
        expect(control, SUCCESS)
        execute(control, "MATCH (v:V {id:1}) SET v.team='B'")
        execute(control, "CREATE (:V {id:3,team:'A'})")
        execute(control, IDS, 1, 2, 3)
        # Uncommitted changes do not affect either snapshot.
        with connect(addr, scoped) as fresh:
            execute(fresh, IDS, 1, 2)
        control.sendall(COMMIT)
        expect(control, SUCCESS)
        # The full reader keeps its original transaction across the commit.
        full.sendall(pull())
        assert expect(full, RECORD) == b"\xb1\x71\x91" + pack(2)
        expect(full, SUCCESS)
        execute(full, IDS, 1, 2)
        full.sendall(COMMIT)
        expect(full, SUCCESS)
        execute(full, IDS, 1, 2, 3)
        # A row-filtered reader must not receive even the old second page.
        view.sendall(pull())
        assert b"AuthorizationExpired" in expect(view, FAILURE)
        closed(view)
    with connect(addr, scoped) as fresh:
        execute(fresh, IDS, 2, 3)


def parallel_reads(addr, scoped):
    start = threading.Barrier(6, timeout=5)

    def worker(_):
        with connect(addr, scoped) as conn:
            start.wait()
            for _ in range(80):
                execute(conn, IDS, 2, 3)

    with ThreadPoolExecutor(max_workers=6) as pool:
        list(pool.map(worker, range(6)))


def partial_commit(addr, control, owner):
    with connect(addr, owner) as other:
        other.sendall(message(0x11, {"tx_timeout": 300}))
        expect(other, SUCCESS)
        execute(other, PENDING)
        # An incomplete COMMIT must not extend a transaction up to the
        # connection idle timeout or the frame read timeout.
        other.sendall(COMMIT[:1])
        writer_ready(control)
        other.sendall(COMMIT[1:])
        assert b"TimedOut" in expect(other, FAILURE)
        other.sendall(RESET)
        expect(other, SUCCESS)
        execute(other, IDS, 1, 2, 3)


def cumulative(addr, control, limited):
    with connect(addr, limited) as conn:
        conn.sendall(BEGIN)
        expect(conn, SUCCESS)
        execute(conn, PENDING)
        for index in range(127):
            conn.sendall(run("RETURN 1 AS k"))
            outcome = expect(conn, SUCCESS, FAILURE)
            if outcome[1] == FAILURE:
                assert b"budget exceeded" in outcome and 0 < index < 126, (limited["principal"], index)
                break
            conn.sendall(pull())
            expect(conn, RECORD)
            expect(conn, SUCCESS)
        else:
            raise AssertionError("transaction limit reset on each statement")
        writer_ready(control)
        execute(control, COUNT, 3)
        conn.sendall(RESET)
        expect(conn, SUCCESS)
        execute(conn, "RETURN 1", 1)


def retired_policy(addr, fixture, owner, reader):
    with connect(addr, owner) as writer, connect(addr, reader) as observer:
        writer.sendall(BEGIN)
        expect(writer, SUCCESS)
        execute(writer, PENDING)
        bad = fixture.file.with_suffix(".invalid")
        bad.write_bytes(b"{}")
        bad.replace(fixture.file)
        # A connection or the periodic monitor must observe the change.
        try:
            observer.sendall(run(COUNT))
        except ConnectionError:
            pass
        closed(observer)
        fixture.replace()
        closed(writer)
    time.sleep(0.25)
    with socket.create_connection(addr, timeout=5) as conn:
        try:
            conn.sendall(MAGIC + OFFER)
        except ConnectionError:
            pass
        closed(conn)
    fixture.data.update(revision=2)
    fixture.replace()
    time.sleep(0.35)
    with connect(addr, owner) as fresh:
        writer_ready(fresh)
        execute(fresh, IDS, 1, 2, 3)


def bolt(binary, root):
    owner = user("owner", "write")
    reader = user("reader", "read")
    scoped = user("filtered", "projected", scope=[
        dict(table="V", fields=["id"], equals=[dict(field="team", value="A")])])
    limited = [user("output", "write", maxOutput=256),
               user("work", "write", maxSteps=128),
               user("memory", "write", maxBytes=4096)]
    fixture = Fixture(binary, root, [owner, reader, scoped, *limited])
    with fixture.server("--create") as addr:
        with connect(addr, owner) as control:
            execute(control, "CREATE NODE TABLE V(id INT64 PRIMARY KEY,team STRING)")
            execute(control, "UNWIND [1,2] AS i CREATE (:V {id:i,team:'A'})")
            snapshots(addr, control, reader, scoped)
            parallel_reads(addr, scoped)
            partial_commit(addr, control, owner)
            for grant in limited:
                cumulative(addr, control, grant)
        retired_policy(addr, fixture, owner, reader)


def http(binary, root):
    read, write = secrets.token_hex(32), secrets.token_hex(32)
    r, w = root / "read", root / "write"
    r.write_text(read, encoding="ascii")
    w.write_text(write, encoding="ascii")
    args = [binary, "--database", root / "http.pavo", "--listen", "127.0.0.1:0",
            "--read-token-file", r, "--write-token-file", w, "--workers", "1"]
    tx = "/v1/transaction"
    insert = {"query": "CREATE (:V {id:4})"}
    with listening([*args, "--create"]) as addr:
        request(addr, tx, write, {"readOnly": False, "statements": [
            {"query": "CREATE NODE TABLE V(id INT64 PRIMARY KEY)"}]})
    with listening([*args, "--timeout-ms", "20"]) as addr:
        response = request(addr, tx, write, {"readOnly": False,
                           "statements": [insert, {"query": READ}]}, 504)
        assert response["stage"] == "cancelled"
        assert request(addr, "/v1/status", read)["available"] == 1
        assert request(addr, "/v1/query", read, {"query": COUNT})["results"][0]["rows"] == [[0]]
        request(addr, tx, write, {"readOnly": False, "statements": [insert]})
    with listening(args) as addr:
        assert request(addr, "/v1/query", read, {"query": COUNT})["results"][0]["rows"] == [[1]]
        conn = HTTPConnection(*addr, timeout=8)
        try:
            conn.putrequest("POST", tx)
            conn.putheader("Authorization", "Bearer " + write)
            conn.putheader("Content-Type", "application/json")
            conn.putheader("Content-Length", "100")
            conn.endheaders()
            deadline = time.monotonic() + 2
            while request(addr, "/v1/status", read)["available"]:
                assert time.monotonic() < deadline, "body reader never acquired the slot"
            request(addr, "/v1/query", read, {"query": COUNT}, 503)
            reply = conn.getresponse()
            assert reply.status == 408 and json.loads(reply.read())["stage"] == "timeout"
        finally:
            conn.close()
        assert request(addr, "/v1/status", read)["available"] == 1
        assert request(addr, "/v1/query", read, {"query": COUNT})["results"][0]["rows"] == [[1]]


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O")
    server = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="pavo-snapshots-") as tmp:
        bolt(server, Path(tmp))
        http(server, Path(tmp))
    print("Bolt snapshots, transaction limits and HTTP timeout checks passed")
