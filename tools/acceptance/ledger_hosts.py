"""Verify ordinary host isolation and owner backup against a real disposable ledger."""

import argparse
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import secrets
import shlex
import subprocess
import sys
import tempfile
from threading import Timer

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "prototypes/hosts"))
from viewer import Snapshot


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def encoded(value):
    return (json.dumps(value, ensure_ascii=False) + "\n").encode("utf-8")


def knowledge(binary, database, op, **options):
    result = subprocess.run([binary], input=encoded(dict(op=op, path=str(database), **options)),
                            capture_output=True, timeout=20)
    response = json.loads(result.stdout)
    check(result.returncode == 0 and response["ok"] is True,
          f"owner operation {op} did not succeed ({response.get('stage')})")
    return response["result"]


def private_ledger(ledger, db, marker):
    origin = {"dataset": "isolated", "system": "local", "document": "restricted"}
    owner = {"principal": "author", "knownAt": 1, "validAt": 1}
    reader = dict(owner, principal="reader")
    access = {"origin": origin, "revision": 1, "audience": {"only": ["author", "reader"]}}
    text = (f'<urn:{marker}> a <urn:Small> .\n'
            '<urn:Small> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Large> .')
    rules = {"version": 1, "enabled": ["subClass"]}
    knowledge(ledger, db, "create", stream="host-isolation")
    knowledge(ledger, db, "import", id="publish", recordedAt=1, origin=origin, revision=1,
              format="ttl", text=text, access=access)

    def outputs(view):
        facts = knowledge(ledger, db, "evidence", view=view)
        proof = knowledge(ledger, db, "infer", view=view, rules=rules)
        exported = knowledge(ledger, db, "export", view=view, format="nq", acceptProjection=True)
        return [encoded(facts), encoded(proof), encoded(exported)]

    before = outputs(reader)
    check(all(marker.encode() in item for item in before), "missing positive owner evidence")
    knowledge(ledger, db, "append", batch={
        "id": "withdraw", "recordedAt": 2,
        "access": [dict(access, revision=2, audience={"only": ["author"]})],
    })
    for view in (reader, dict(reader, knownAt=2)):
        for result in outputs(view):
            check(marker.encode() not in result and b"urn:Large" not in result,
                  "withdrawn evidence was exposed")
    check(all(marker.encode() in item for item in outputs(owner)), "unrelated grant lost")


@contextmanager
def mcp(runner, db):
    args = [sys.executable, "-I", ROOT / "tools/mcp/server.py", "--runner", runner, "--database", db]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        deadline = Timer(45, proc.kill)
        deadline.start()
        try:
            def send(key, method, params):
                frame = {"jsonrpc": "2.0", "method": method, "params": params}
                if key is not None:
                    frame["id"] = key
                proc.stdin.write(encoded(frame))
                proc.stdin.flush()
                if key is not None:
                    answer = json.loads(proc.stdout.readline())
                    check(answer["id"] == key and "result" in answer, "unexpected MCP result")
                    return answer["result"]

            send(1, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                                   "clientInfo": {"name": "ledger-test", "version": "1"}})
            send(None, "notifications/initialized", {})
            yield send
            proc.stdin.close()
            check(proc.wait(timeout=5) == 0 and proc.stderr.read() == b"", "MCP shutdown failure")
        finally:
            deadline.cancel()
            deadline.join()
            if proc.poll() is None:
                proc.kill()


def ordinary_tools(runner, db, root, marker):
    with mcp(runner, db) as send:
        for number, (name, args) in enumerate([
            ("pavo_query", {"query": "MATCH (n) RETURN n", "limit": 1}),
            ("pavo_catalog", {"view": "stats"}),
            ("pavo_analyze", {"procedure": "algo.pagerank"}),
            ("pavo_evidence", {"options": {"query": "Small"}}),
            ("pavo_ontology", {"procedure": "ontology.infer", "options": {"transitive": ["Role"]}}),
        ], 2):
            result = send(number, "tools/call", {"name": name, "arguments": args})
            check(result["isError"] is True and "structuredContent" not in result
                  and marker.encode() not in encoded(result)
                  and result["content"][0]["text"].startswith("[forbidden]"), f"MCP exposed {name}")
    try:
        Snapshot(runner, db)
    except ValueError as error:
        check("forbidden" in str(error) and marker not in str(error), "viewer refusal stage")
    else:
        raise AssertionError("viewer accepted ledger")
    bundle = root / "bundle"
    result = subprocess.run([sys.executable, ROOT / "tools/migration/migrate.py", "export",
                             "--runner", shlex.join([str(runner)]), "--source", db,
                             "--bundle", bundle, "--version", "candidate"], capture_output=True, timeout=45)
    check(result.returncode and b"dedicated knowledge catalog" in result.stderr
          and marker.encode() not in result.stderr + result.stdout and not bundle.exists(),
          "logical export must refuse before creating a bundle")


def ordinary_services(server, db, root, marker):
    key = secrets.token_hex(32)
    token, policy = root / "token", root / "policy.json"
    token.write_text(key, encoding="ascii")
    grant = {"principal": "reader", "token": key, "access": "read", "procedures": ["algo.pagerank"]}
    policy.write_bytes(encoded(dict(version=1, revision=1, database="default", users=[grant])))
    for args in [["--read-token-file", token], ["bolt", "--policy", policy]]:
        result = subprocess.run([server, *args, "--database", db, "--listen", "127.0.0.1:0"],
                                capture_output=True, timeout=10)
        check(result.returncode and not result.stdout and b"dedicated or unrecognized catalog" in result.stderr
              and all(secret.encode() not in result.stderr for secret in [key, marker]),
              "ordinary service failed to refuse ledger before listening")


def exercise(directory, root):
    suffix = ".exe" if sys.platform == "win32" else ""
    ledger, runner, server = [directory / (name + suffix)
                              for name in ("pavo-knowledge", "pavo-runner", "pavodb-server")]
    db, marker = root / "ledger.pavo", "fixture-" + secrets.token_hex(8)
    private_ledger(ledger, db, marker)
    original = hashlib.sha256(db.read_bytes()).digest()
    ordinary_tools(runner, db, root, marker)
    ordinary_services(server, db, root, marker)
    check(hashlib.sha256(db.read_bytes()).digest() == original, "host changed source")
    backup = knowledge(ledger, db, "backup", directory=str(root / "backup"))
    copy = Path(backup["copy"])
    check(copy.is_file() and copy != db, "owner backup missing")
    check(knowledge(ledger, copy, "head") == knowledge(ledger, db, "head"), "owner backup mismatch")
    # Trusted local owners retain raw inspection, independently of the hosted interfaces.
    requests = [{"id": 1, "op": "open", "path": str(copy), "readOnly": True},
                {"id": 2, "op": "execute", "query": "MATCH (c:PavoKnowledgeCommit) RETURN count(*)"},
                {"id": 3, "op": "close"}]
    result = subprocess.run([runner], input=b"".join(map(encoded, requests)), capture_output=True,
                            timeout=15, check=True)
    frames = [json.loads(line) for line in result.stdout.splitlines()]
    check(len(frames) == 3 and all(frame["ok"] for frame in frames) and frames[1]["rows"] == [[2]],
          "trusted owner cannot inspect backup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="pavo-ledger-hosts-") as tmp:
        exercise(args.bin_dir.resolve(), Path(tmp).resolve())
    print("Ledger hosts: evidence, inference, export, MCP, viewer, migration, HTTP, Bolt and backup passed")
