"""Read, page, cancel, recover and reprice on two identical disposable catalogs."""
import argparse
import json
from pathlib import Path
from unittest.mock import patch
import shutil
import subprocess
import sys
import tempfile

from inspect_disk import inspect, table
from pavodb import DiskSession, PavoError

ALL = "MATCH (n:V) RETURN n.id AS id,n.name AS name,n.score AS score,n.active AS active"
POINT = "MATCH (n:V {id:$id}) RETURN n.score AS score"
SEED = """CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING, score INT64, active BOOLEAN);
CREATE (:V {id:1,name:'甲🦚',score:9223372036854775807,active:true}),
(:V {id:2,name:'B',score:42,active:false}),(:V {id:3,name:'C',score:30});"""
TS = Path(__file__).resolve().parents[1] / "typescript/disk_consumer.ts"


def seed(cli, file):
    subprocess.run([cli, "--create", file, "--script", "--atomic"], input=SEED.encode(),
                   check=True, timeout=30, stdout=subprocess.DEVNULL)


def rejected(fn, *args, **options):
    try:
        fn(*args, **options)
    except PavoError as e:
        return e.stage
    raise RuntimeError("request unexpectedly succeeded")


def profiles(read):
    audit = {k: v for k, v in read.info()["openAudit"].items() if not k.endswith("Ns")}
    reports = []
    with read.pages(ALL, page_size=1, on_profile=lambda *pair: reports.append(list(pair))) as pages:
        interrupted = [next(pages).rows, next(pages).rows]
    scan = read.profile(ALL, page_size=1, timing=True)
    # Each client validates its own row times. Compare only deterministic fields.
    if scan.profile.pop("timing") is None:
        raise RuntimeError("missing row timing")
    miss = read.profile(POINT, {"id": 99})
    failures = []
    for query, options in [(POINT, {}), (ALL, dict(steps=1))]:
        try:
            read.profile(query, **options)
        except PavoError as e:
            failures.append([e.stage, e.profile])
        else:
            raise RuntimeError("invalid profile succeeded")
    return dict(audit=audit, interrupted=interrupted, reports=reports, scan=vars(scan),
                miss=vars(miss), failures=failures)


def catalog(cli, path):
    updates = [{"key": 1, "value": 2**63 - 2}]
    with DiskSession(path, cli=cli, profile_open=True) as read:
        page = inspect(read, ALL, {}, 1)
        if "已截断" not in page or "甲🦚" not in page or "<script>" in table(["<script>"], [["<script>"]]):
            raise RuntimeError("unsafe or unbounded snapshot")
        result = dict(scan=vars(read.query(ALL)), denied=rejected(read.set, "V", "score", updates),
                      missing=rejected(read.query, POINT))
        with read.pages(ALL, page_size=1) as pages:
            result["pages"] = [page.rows for page in pages]
        with read.pages(ALL, page_size=1) as pages:
            result["first"] = next(pages).rows
        result.update(after=vars(read.query(POINT, {"id": 1})),
                      budget=rejected(read.query, ALL, steps=1),
                      recovered=vars(read.query(POINT, {"id": 2})),
                      plan=vars(read.query(POINT, {"id": 1}, explain=True)), profiles=profiles(read))
    with DiskSession(path, cli=cli, write=True, profile_open=True, statement_cache=True) as writer:
        # One syntax tree reused across operations, parameter values and revisions.
        result["warm"] = vars(writer.query(POINT, {"id": 2}))
        result["cachedPlan"] = vars(writer.query(POINT, {"id": 1}, explain=True))
        with writer.pinned() as revision:
            receipt = writer.set("V", "score", updates)
            if revision != 0 or writer.info()["pinnedRevision"] != revision:
                raise RuntimeError("incorrect pinned revision after commit")
            result.update(revision=receipt["revision"], changed=receipt["changed"],
                          before=vars(writer.query(POINT, {"id": 1}, pinned=True)))
            result["profiles"]["before"] = vars(writer.profile(POINT, {"id": 1}, pinned=True))
        result["now"] = vars(writer.query(POINT, {"id": 1}))
        result["profiles"]["now"] = vars(writer.profile(POINT, {"id": 1}))
        info = writer.info()
        if info["pinnedRevision"] is not None:
            raise RuntimeError("snapshot still held")
        result.update(audits=info["audits"], cache=info["statementCache"])
    return result


def discard_receipt(cli, path, target):
    """Mask exactly one real response at the decoder boundary on a disposable file."""
    replies, operations = [], []
    with DiskSession(path, cli=cli, write=True) as writer:
        send = writer._exchange

        def intercept(op, data, decode):
            def discard(frame):
                replies.append(frame)
                return decode(b"")

            operations.append(op)
            if op == "pin":
                return send(op, data, decode)
            if op != "set":
                raise RuntimeError("unexpected request while discarding set reply")
            return send(op, data, discard)

        updates = [{"key": 2, "value": 41}, {"key": target, "value": 31}]
        with patch.object(writer, "_exchange", intercept):
            try:
                with writer.pinned():
                    writer.set("V", "score", updates)
            except PavoError as error:
                stage, unknown = error.stage, error.commit_unknown
            else:
                raise RuntimeError("missing receipt treated as success")
        if writer._proc is not None or len(replies) != 1 or operations != ["pin", "set"]:
            raise RuntimeError("request repeated or connection not retired")
    # The harness can inspect the actual response. The client never received it.
    reply = json.loads(replies[0])
    with DiskSession(path, cli=cli, write=True) as recovered:
        rows = recovered.query(ALL).rows
    return dict(stage=stage, unknown=unknown, actual=reply["type"], code=reply.get("code"),
                changed=reply.get("changed"), rows=rows)


def check_snapshot(cli, path):
    """Run the standalone viewer as shipped, before either client writes."""
    viewer = Path(__file__).with_name("inspect_disk.py")
    dest = path.with_suffix(".html")
    command = [sys.executable, "-E", "-S", "-B", "-X", "utf8", viewer, path,
               "--cli", cli, "--query", POINT, "--output", dest, "--params"]
    invalid = subprocess.run([*command, r'{"id":1,"\u0069d":2}'], timeout=30, capture_output=True)
    if invalid.returncode != 2 or b"--params" not in invalid.stderr or dest.exists():
        raise RuntimeError("ambiguous snapshot parameter was not rejected")
    subprocess.run([*command, '{"id":2}'], timeout=30, check=True)
    html = dest.read_text(encoding="utf-8")
    if "<td>42</td>" not in html or "PrimaryKeySeek" not in html:
        raise RuntimeError("incorrect parameterized snapshot")


def series_input():
    # The last batch updates a node present only in the projected state.
    first = dict(sequence=1, nodes=[dict(label="V", properties={"id": 4})], edges=[])
    bad = dict(sequence=2, nodes=[dict(label="Missing", properties={"id": 4})], edges=[])
    retry = dict(sequence=2, nodes=[dict(label="V", properties={"id": 4, "score": 42})], edges=[])
    return json.dumps(dict(batches=[first, first, bad, retry])).encode()


def check(cli, *, check_import_series=False):
    if check_import_series:
        from pavodb import preview_import_series

    with tempfile.TemporaryDirectory() as tmp:
        a, b = [Path(tmp) / (s + "图🦚.pavo") for s in ("py", "ts")]
        seed(cli, a)
        check_snapshot(cli, a)
        c, d = [Path(tmp) / f"{kind}-lost.pavo" for kind in ("py", "ts")]
        for path in (b, c, d):
            shutil.copyfile(a, path)
        py = catalog(cli, a)
        py["lost"] = [discard_receipt(cli, c, key) for key in (999, 3)]
        request = dict(all=ALL, point=POINT)
        if check_import_series:
            db_path, file = Path(tmp) / "preview.pavo", Path(tmp) / "series.json"
            original, data = b.read_bytes(), series_input()
            db_path.write_bytes(original)
            file.write_bytes(data)
            request["series"] = dict(database=str(db_path), file=str(file))
            report = py["series"] = preview_import_series(db_path, "crm", file, cli=cli)
            counts = [(row["status"], row["projectedPosition"], row["inserted"], row["updated"])
                      for row in report["batches"]]
            if (report["position"] != 0 or report["projectedPosition"] != 2
                    or counts != [("ready", 1, 1, 0), ("duplicate", 1, 0, 0),
                                  ("rejected", 1, 0, 0), ("ready", 2, 0, 1)]):
                raise RuntimeError(("incorrect import series preview", report))
            if db_path.read_bytes() != original or file.read_bytes() != data:
                raise RuntimeError("Python import preview modified a file")
        raw = subprocess.check_output(["node", TS, cli, b, d], timeout=90, input=json.dumps(request).encode())
        if check_import_series and (db_path.read_bytes() != original or file.read_bytes() != data):
            raise RuntimeError("TypeScript import preview modified a file")
        ts = json.loads(raw, object_hook=lambda o: int(o["i64"]) if list(o) == ["i64"] else o)
        # Exact JSON type comparison (Python considers true == 1).
        if json.dumps(py, sort_keys=True) != json.dumps(ts, sort_keys=True):
            raise RuntimeError((py, ts))
        rows = [[1, "甲🦚", 2**63 - 1, True], [2, "B", 42, False], [3, "C", 30, None]]
        if not (py["scan"]["rows"] == rows and py["pages"] == [[row] for row in rows]
                and py["first"] == [rows[0]] and py["after"] == py["before"]
                and py["before"]["rows"] == [[2**63-1]] and py["now"]["rows"] == [[2**63-2]]
                and py["recovered"]["rows"] == [[42]] and py["plan"]["rows"]
                and py["revision"] == py["changed"] == py["audits"] == 1
                and (py["denied"], py["missing"], py["budget"]) == ("transaction", "bind", "budget")):
            raise RuntimeError(py)
        cache = py["cache"]
        if (py["warm"] != py["recovered"] or py["cachedPlan"] != py["plan"]
                or [cache[k] for k in ("entries", "misses", "hits", "evictions", "skipped")] != [1, 1, 5, 0, 0]):
            raise RuntimeError("statement cache did not preserve the per-request bindings")
        changed = [rows[0], [2, "B", 41, False], [3, "C", 31, None]]
        expected = [
            dict(stage="transport", unknown=True, actual="error", code="bind", changed=None, rows=rows),
            dict(stage="transport", unknown=True, actual="done", code=None, changed=2, rows=changed),
        ]
        if json.dumps(py["lost"], sort_keys=True) != json.dumps(expected, sort_keys=True):
            raise RuntimeError("incorrect outcome after missing write receipt")
        p = py["profiles"]
        [(cancel, revision)] = p["reports"]
        if not (p["audit"]["primaryKeys"] == 3 and p["interrupted"] == py["pages"][:2]
                and not cancel["complete"] and cancel["rows"] == cancel["batches"] == 2 and revision is None
                and p["scan"]["rows"] == rows and p["scan"]["profile"]["batches"] == 3
                and p["scan"]["profile"]["operators"][0]["actualReads"] == 3
                and p["miss"]["rows"] == [] and p["miss"]["profile"]["operators"][0]["nodeRecords"] == 0
                and [stage for stage, report in p["failures"] if not report["complete"]] == ["bind", "budget"]
                and p["before"]["rows"] == py["before"]["rows"] and p["before"]["revision"] == 0
                and p["now"]["rows"] == py["now"]["rows"] and p["now"]["revision"] == 1):
            raise RuntimeError(p)
        for path in (a, b):
            with DiskSession(path, cli=cli) as db:
                if vars(db.query(POINT, {"id": 1})) != py["now"]:
                    raise RuntimeError("reopen mismatch")
        for path in (c, d):
            with DiskSession(path, cli=cli) as db:
                if json.dumps(db.query(ALL).rows) != json.dumps(changed):
                    raise RuntimeError("lost-receipt reopen mismatch")
        return py


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--check-import-series", action="store_true")
    args = parser.parse_args()
    print(json.dumps(check(args.cli.resolve(), check_import_series=args.check_import_series), sort_keys=True))
