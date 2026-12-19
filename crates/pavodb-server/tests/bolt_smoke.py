"""Exercise the real Bolt listener with explicit messages and disposable files."""
from contextlib import contextmanager
import json
from pathlib import Path
import secrets
import socket
import struct
import subprocess
import sys
import tempfile
import time

from smoke import listening

MAGIC = bytes.fromhex("6060b017")
OFFER = bytes.fromhex("000001ff000808050002040400000003")
VERSION = bytes.fromhex("00000405")
LOOPBACK = ["--listen", "127.0.0.1:0"]
SUCCESS, RECORD, IGNORED, FAILURE = 0x70, 0x71, 0x7e, 0x7f


def user(name, access, **options):
    return dict(principal=name, token=secrets.token_hex(32), access=access,
                procedures=[], **options)


class Fixture:
    def __init__(self, binary, root, users):
        self.file = root / "policy.json"
        self.args = [binary, "bolt", "--database", root / "图谱.pavo", "--policy", self.file]
        self.data = dict(version=1, revision=1, database="pavotest", users=users)
        self.replace()

    def replace(self):
        temp = self.file.with_suffix(".tmp")
        with temp.open("x", encoding="utf-8") as output:
            json.dump(self.data, output)
        temp.replace(self.file)

    def server(self, *extra):
        return listening([*self.args, *LOOPBACK, *extra], scheme="bolt")


def pack(v):
    if isinstance(v, str):
        b = v.encode()
        marker = bytes([0x80 + len(b)]) if len(b) < 16 else bytes([0xd0, len(b)])
        return marker + b
    if isinstance(v, dict):
        return bytes([0xa0 + len(v)]) + b"".join(pack(k) + pack(x) for k, x in v.items())
    if -16 <= v <= 127:
        return bytes([v % 256])
    return b"\xc9" + struct.pack(">h", v)


def message(tag, *args, split=False):
    body = bytes([0xb0 + len(args), tag]) + b"".join(map(pack, args))
    chunks = (body[:1], body[1:]) if split else (body,)
    return b"".join(struct.pack(">H", len(c)) + c for c in chunks) + b"\0\0"


def read_exact(conn, n):
    data = bytearray()
    while len(data) < n:
        block = conn.recv(n - len(data))
        if not block:
            raise EOFError("listener closed")
        data.extend(block)
    return bytes(data)


def expect(conn, *tags):
    reply = bytearray()
    while (size := int.from_bytes(read_exact(conn, 2), "big")):
        reply.extend(read_exact(conn, size))
        assert len(reply) <= 8 * 1024 * 1024
    assert len(reply) >= 2 and reply[1] in tags, (tags, reply[1:2].hex())
    return bytes(reply)


def closed(conn):
    try:
        assert not conn.recv(1)
    except (ConnectionResetError, ConnectionAbortedError):
        pass


def login(user):
    return message(0x6a, dict(scheme="basic", principal=user["principal"],
                              credentials=user["token"]))


@contextmanager
def connect(addr, account=None):
    with socket.create_connection(addr, timeout=5) as conn:
        conn.sendall(MAGIC + OFFER)
        assert read_exact(conn, 4) == VERSION
        conn.sendall(message(1, {"user_agent": "PavoDB test",
                                 "bolt_agent": {"product": "PavoDB/test"}}, split=True))
        assert b"PavoDB/" in expect(conn, SUCCESS)
        if account:
            conn.sendall(login(account))
            expect(conn, SUCCESS)
        yield conn


def run(query, **options):
    return message(0x10, query, {}, options)


def pull(n=-1):
    return message(0x3f, {"n": n})


def execute(conn, query, *rows):
    conn.sendall(run(query) + pull())
    expect(conn, SUCCESS)
    for n in rows:
        assert expect(conn, RECORD) == b"\xb1\x71\x91" + pack(n)
    expect(conn, SUCCESS)


def writer_ready(conn):
    until = time.monotonic() + 2
    while True:
        conn.sendall(message(0x11, {}))
        response = expect(conn, SUCCESS, FAILURE)
        if response[1] == SUCCESS:
            conn.sendall(message(0x13))
            expect(conn, SUCCESS)
            return
        assert b"TransactionStartFailed" in response and time.monotonic() < until
        conn.sendall(message(0x0f))
        expect(conn, SUCCESS)
        time.sleep(0.01)


def authentication(addr, writer, reader):
    with socket.create_connection(addr, timeout=5) as conn:
        conn.sendall(MAGIC + bytes.fromhex("00000305") + bytes(12))
        assert read_exact(conn, 4) == bytes(4)
        closed(conn)
    with connect(addr) as conn:
        conn.sendall(run("RETURN 1"))
        expect(conn, FAILURE)
        closed(conn)
    with connect(addr) as conn:
        conn.sendall(login(dict(writer, token=reader["token"])))
        assert b"Unauthorized" in expect(conn, FAILURE)
        closed(conn)
    with connect(addr, writer) as conn:
        conn.sendall(message(0x6b) + login(reader))
        expect(conn, SUCCESS)
        expect(conn, SUCCESS)
        for q in (run("CREATE (:V {id:9})"), run("CALL pavo.stats()"),
                  run("RETURN 1", db="other"), run("RETURN 1", imp_user="writer")):
            conn.sendall(q + pull())
            assert b"Forbidden" in expect(conn, FAILURE)
            expect(conn, IGNORED)
            conn.sendall(message(0x0f))
            expect(conn, SUCCESS)
        execute(conn, "RETURN 7", 7)


def interrupted(addr, writer, probe):
    count = "MATCH (v:V) RETURN count(*)"
    with connect(addr, writer) as other:
        other.sendall(run("UNWIND [1,2] AS k CREATE (v:V {id:k}) RETURN v.id") + pull(1))
        expect(other, SUCCESS)
        expect(other, RECORD)
        assert b"has_more" in expect(other, SUCCESS)
        execute(probe, count, 0)
    writer_ready(probe)
    execute(probe, count, 0)
    with connect(addr, writer) as other:
        other.sendall(message(0x11, {"tx_timeout": 300}))
        expect(other, SUCCESS)
        execute(other, "CREATE (:V {id:5})")
        time.sleep(0.45)
        writer_ready(probe)
        other.sendall(message(0x12))
        assert b"TimedOut" in expect(other, FAILURE)
        other.sendall(message(0x0f))
        expect(other, SUCCESS)
        execute(other, count, 0)
        other.sendall(message(0x11, {}))
        expect(other, SUCCESS)
        execute(other, "CREATE (:V {id:6})")
        # Interrupt may win before RUN starts, while it runs, or after its error.
        other.sendall(run("UNWIND range(1,1000) AS i UNWIND range(1,1000) AS j RETURN i,j")
                      + message(0x0f))
        expect(other, IGNORED, FAILURE, SUCCESS)
        expect(other, SUCCESS)
        writer_ready(probe)
        execute(other, count, 0)
        other.sendall(message(0x11, {}))
        expect(other, SUCCESS)
        execute(other, "CREATE (:V {id:7})")
        other.sendall(message(0x02))
        closed(other)
    writer_ready(probe)
    execute(probe, count, 0)


def revoked(addr, f, writer, reader):
    with connect(addr, reader) as paged, connect(addr, writer) as pending:
        paged.sendall(run("UNWIND [1,2] AS i RETURN i") + pull(1))
        expect(paged, SUCCESS)
        expect(paged, RECORD)
        expect(paged, SUCCESS)
        pending.sendall(message(0x11, {}))
        expect(pending, SUCCESS)
        execute(pending, "CREATE (:V {id:99})")
        new = user("replacement", "write")
        f.data.update(revision=2, users=[new])
        f.replace()
        closed(paged)
        closed(pending)
    with connect(addr) as conn:
        conn.sendall(login(reader))
        expect(conn, FAILURE)
    with connect(addr, new) as conn:
        writer_ready(conn)
        execute(conn, "MATCH (v:V) RETURN v.id ORDER BY v.id", 1, 2)


def check(binary, root):
    writer, reader = user("writer", "write"), user("reader", "read")
    f = Fixture(binary, root, [writer, reader])
    for args in [LOOPBACK, ["--listen", "0.0.0.0:0","--create"],
                 [*LOOPBACK, "--create","--allow-network"], [*LOOPBACK, "--workers","0"]]:
        result = subprocess.run([*f.args, *args], capture_output=True, timeout=10)
        assert result.returncode and all(
            u["token"].encode() not in result.stderr + result.stdout for u in (reader, writer))
    with f.server("--create") as addr:
        with connect(addr, writer) as conn:
            execute(conn, "CREATE NODE TABLE V(id INT64 PRIMARY KEY)")
            for name in ("PavoKnowledgeCommit", "PavoKnowledgeMeta"):
                conn.sendall(run(f"CREATE NODE TABLE {name}(id INT64 PRIMARY KEY)"))
                assert b"Forbidden" in expect(conn, FAILURE)
                conn.sendall(message(0x0f))
                expect(conn, SUCCESS)
            authentication(addr, writer, reader)
            interrupted(addr, writer, conn)
            execute(conn, "UNWIND [1,2] AS i CREATE (:V {id:i})")
        revoked(addr, f, writer, reader)
    f.data.update(revision=3, users=[reader])
    f.replace()
    with f.server() as addr, connect(addr, reader) as conn:
        execute(conn, "MATCH (v:V) RETURN v.id ORDER BY v.id", 1, 2)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="pavo-bolt-") as directory:
        check(sys.argv[1], Path(directory))
    print("Bolt 5.4 loopback smoke passed")
