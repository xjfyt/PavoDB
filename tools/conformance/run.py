"""Replay M1 on isolated files. Emit independent candidate and reference evidence."""
import argparse
import hashlib
import json
import platform
import shlex
import subprocess
import sys
import tempfile
import time
from collections import Counter
from dataclasses import asdict
from pathlib import Path

from cases import CORE, REGISTRY, SCENARIOS, NULL_PARAMETERS, op
from reference import VERSIONS

BASE = Path(__file__).resolve().parent
ROOT = BASE.parents[1]
PY = sys.executable


def encoded(value):
    # JSON types distinguish booleans, integers, floats, strings and nulls.
    return json.dumps(value, allow_nan=False, sort_keys=True, separators=(",", ":"))


def equal_rows(actual, expected, ordered):
    left = [encoded(row) for row in actual]
    right = [encoded(row) for row in expected]
    return left == right if ordered else Counter(left) == Counter(right)


def compare(steps, replies, *, first_id=1):
    if len(steps) != len(replies):
        return "difference", "wrong number of replies"
    for i, (step, reply) in enumerate(zip(steps, replies), first_id):
        if (not isinstance(reply, dict) or type(reply.get("id")) is not int
                or reply["id"] != i or type(reply.get("ok")) is not bool):
            return "difference", f"malformed envelope at {i}"
        if not reply["ok"]:
            if not isinstance(reply.get("error"), str) or not reply["error"]:
                return "difference", f"missing diagnostic at {i}"
            stage = reply.get("stage")
            if stage in step.errors:
                continue
            status = "unsupported" if stage == "unsupported" else "difference"
            return status, f"step {i} {stage}: {reply['error']}"
        if step.errors:
            return "difference", f"step {i} expected rejection at {step.errors}"
        cols, rows = reply.get("columns"), reply.get("rows")
        if (reply.get("more") is not False or not isinstance(cols, list)
                or not all(isinstance(c, str) for c in cols)
                or not isinstance(rows, list)
                or not all(isinstance(r, list) and len(r) == len(cols) for r in rows)):
            return "difference", f"malformed or incomplete table at {i}"
        if step.columns:
            if cols != list(step.columns):
                return "difference", f"step {i} column mismatch"
            if not equal_rows(rows, step.rows, step.ordered):
                return "difference", f"step {i} row mismatch"
    return "pass", ""


def replay(command, steps, timeout, reference=False):
    start = time.monotonic()
    result = {}
    with tempfile.TemporaryDirectory(prefix="pavo-cases-") as tmp:
        payload = []
        for i, step in enumerate(steps, 1):
            req = dict(step.request, id=i)
            if req["op"] == "open":
                req["path"] = str(Path(tmp) / "fresh.pavo")
            payload.append(encoded(req) + "\n")
        try:
            proc = subprocess.run(command, input="".join(payload), text=True, encoding="utf-8",
                                  capture_output=True, timeout=timeout)
            if proc.returncode:
                status = "blocked" if reference and proc.returncode == 77 else "crash"
                result.update(status=status, reason=proc.stderr[-1000:], exitCode=proc.returncode)
            else:
                replies = [json.loads(line) for line in proc.stdout.splitlines()]
                status, reason = compare(steps, replies)
                result.update(status=status, reason=reason, replies=replies)
        except subprocess.TimeoutExpired:
            result["status"] = "timeout"
        except OSError as exc:
            result.update(status="blocked", reason=str(exc))
        except ValueError as exc:
            result.update(status="difference", reason=str(exc))
    result["ms"] = round((time.monotonic() - start) * 1000, 3)
    return result


def c07_observation(result):
    """Report the write and the following read even if compare stopped on the write."""
    replies = result.get("replies", [])
    stage = count = None
    if len(replies) >= 3:
        write = replies[2]
        if isinstance(write, dict) and type(write.get("id")) is int and write["id"] == 3:
            if write.get("ok") is True:
                stage = "accepted"
            elif (write.get("ok") is False and isinstance(write.get("stage"), str)
                  and isinstance(write.get("error"), str) and write["error"]):
                stage = write["stage"]
    if len(replies) >= 4:
        check = replies[3]
        if (isinstance(check, dict) and type(check.get("id")) is int and check["id"] == 4
                and check.get("ok") is True and check.get("more") is False
                and check.get("columns") == ["n"]):
            rows = check.get("rows")
            if (isinstance(rows, list) and len(rows) == 1
                    and isinstance(rows[0], list) and len(rows[0]) == 1
                    and type(rows[0][0]) is int):
                count = rows[0][0]
    return dict(write=stage, countAfter=count)


def c07_summary(row):
    check = row["parameterCheck"]
    parts = [f"缺参主键预期 {check['expected']}"]
    for key, name in (("candidate", "候选"), ("reference", "原版")):
        if key in check:
            observed = check[key]
            count = observed["countAfter"]
            parts.append(f"{name} {observed['write'] or '?'}，写后 {count if count is not None else '?'} 行")
    if (check["expected"] == "bind" and row["candidate"]["status"] == "pass"
            and check["candidate"] == dict(write="bind", countAfter=0)
            and check.get("reference") == dict(write="constraint", countAfter=0)):
        parts.append("双方均拒绝写入，差异在拒绝阶段")
    elif row["status"] != "pass":
        for key in ("candidate", "reference"):
            result = row.get(key, {})
            if result.get("status") not in ("pass", None):
                parts.append(result.get("reason") or result["status"])
    return "，".join(parts)


def direct(case, runner, reference, timeout, null_parameters=False):
    scenarios = NULL_PARAMETERS if null_parameters else SCENARIOS
    steps = [op("open"), *scenarios[case], op("close")]
    scenario = [asdict(step) for step in steps]
    result = dict(steps=scenario, sha256=hashlib.sha256(encoded(scenario).encode()).hexdigest())
    inputs = steps
    if null_parameters:
        opening = op('open')
        opening.request['missingParametersAsNull'] = True
        inputs = [opening, *steps[1:]]
        result['candidateOpen'] = opening.request
    candidate = replay([runner], inputs, timeout)
    result.update(candidate=candidate, status=candidate["status"])
    if reference:
        baseline = replay(reference, steps, timeout, reference=True)
        result["reference"] = baseline
        # Both engines must satisfy the same checks. Auxiliary DDL status text
        # and physical IDs are not projected into the compared columns.
        if result["status"] == "pass" and baseline["status"] != "pass":
            result.update(status=baseline["status"], reason="reference did not meet fixture")
    if case == "C07":
        result["parameterCheck"] = dict(expected=steps[2].errors[0],
                                        candidate=c07_observation(candidate))
        if reference:
            result["parameterCheck"]["reference"] = c07_observation(baseline)
    return result


def external(ids, path, args, timeout, results):
    if not path.is_file():
        return
    try:
        proc = subprocess.run([PY, "-X", "utf8", str(path), *args], capture_output=True,
                              timeout=timeout, encoding="utf-8")
        if proc.returncode < 0:
            raise ChildProcessError(f"terminated by signal {-proc.returncode}")
        if path.name == "test_viewer.py":
            results[ids[0]] = dict(status="pass" if proc.returncode == 0 else "difference",
                                   reason=proc.stderr[-1000:], exitCode=proc.returncode)
            return
        summary = json.loads(proc.stdout)
        for case in ids:
            if path.name == "bench.py":
                outcome = summary["cases"][case]
                if outcome["status"] in ("fail", "error"):
                    outcome.update(status="difference")
            else:
                outcome = dict(status="pass" if summary[case] is True else "blocked",
                               reason="" if summary[case] is True else proc.stderr[-1000:])
            results[case] = outcome
    except (OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired) as exc:
        reason = str(exc)
        status = "timeout" if isinstance(exc, subprocess.TimeoutExpired) else "crash"
        for case in ids:
            results[case] = dict(status=status, reason=reason)


def storage_check(name):
    exact = "tests::" + name
    command = ["cargo", "test", "--locked", "-p", "pavodb-storage",
               "--lib", exact, "--", "--exact", "--format", "pretty"]
    try:
        proc = subprocess.run(command, cwd=ROOT, capture_output=True, encoding="utf-8", timeout=180)
    except subprocess.TimeoutExpired:
        return dict(status="timeout", test=exact)
    except OSError as exc:
        return dict(status="blocked", reason=str(exc), test=exact)
    status = "difference" if proc.returncode else "blocked"
    if not proc.returncode and f"test {exact} ... ok" in proc.stdout.splitlines():
        status = "pass"
    return dict(status=status, test=exact, command=command, output=proc.stdout[-1000:],
                reason="" if status == "pass" else proc.stderr[-500:])


def run(args):
    runner = str(args.runner.resolve())
    reference = [PY, "-X", "utf8", str(BASE / "reference.py"), args.reference] if args.reference else None
    selected = set(args.cases or REGISTRY)
    results = {c: dict(status="not-run", reason="external suite needed" if c in selected
                       else "not selected") for c in REGISTRY}
    for case in SCENARIOS:
        if case in selected:
            results[case] = direct(case, runner, reference, args.timeout, args.null_parameters)
    if not args.direct_only:
        if args.storage_tests:
            for case, name in [
                ("C23", "rollback_releases_writer_and_preserves_directory"),
                ("C24", "commit_reopen_rebuilds_both_indexes_and_pins_old_readers"),
            ]:
                if case in selected:
                    results[case] = storage_check(name)
        faults = sorted(selected & {"C28", "C29", "C30"})
        if faults:
            external(faults, ROOT / "tools/bench/bench.py",
                     ["--runner", runner, "--suite", "faults", "--smoke"], 150, results)
        migration = sorted(selected & {"C31", "C32", "C33", "C34", "C35"})
        if migration and reference:
            external(migration, ROOT / "tools/migration/roundtrip.py",
                     ["--source-runner", shlex.join(reference), "--runner", shlex.join([runner])],
                     120, results)
        for case in sorted(selected & {"C36", "C37", "C38", "C39", "C40"}):
            external([case], ROOT / "prototypes/hosts/test_viewer.py",
                     ["--runner", runner, case], 45, results)
    for case, row in results.items():
        row.update(name=REGISTRY[case], core=case in CORE)
    return dict(directParameterPolicy='null' if args.null_parameters else 'strict', runner=args.runner.name, sha256=fingerprint(args.runner),
                system=platform.system(), machine=platform.machine(),
                reference=args.reference, packageVersion=VERSIONS.get(args.reference),
                cases=results, counts=dict(Counter(row["status"] for row in results.values())),
                corePassed=sum(results[case]["status"] == "pass" for case in CORE))


def fingerprint(path):
    digest = hashlib.sha256()
    with path.open("rb") as data:
        for block in iter(lambda: data.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", type=Path, required=True)
    parser.add_argument("--reference", choices=VERSIONS)
    parser.add_argument("--timeout", type=int, default=20, help="seconds per direct scenario")
    parser.add_argument("--report", type=Path, help="new JSON file")
    parser.add_argument('--null-parameters', action='store_true', help='opt in to NULL for omitted parameters on direct PavoDB scenarios')
    parser.add_argument("--direct-only", action="store_true", help="omit external suites")
    parser.add_argument("--storage-tests", action="store_true",
                        help="run route B Rust tests in this checkout for C23 and C24")
    parser.add_argument("--cases", nargs="+", choices=REGISTRY)
    args = parser.parse_args()
    if not args.runner.is_file() or args.timeout <= 0:
        parser.error("supply an existing runner and positive timeout")
    if args.storage_tests and (args.direct_only or args.runner.stem != "pavo-runner"):
        parser.error("--storage-tests requires route B pavo-runner and external suites")
    report = run(args)
    if args.report:
        with args.report.open("x", encoding="utf-8") as out:
            json.dump(report, out, indent=2, ensure_ascii=False, allow_nan=False)
    for case, row in report["cases"].items():
        detail = row.get("reason") or row.get("candidate", {}).get("reason", "")
        if "parameterCheck" in row:
            detail = c07_summary(row)
        print(case, row["name"], row["status"], detail[:200])
    print("M1", report["counts"], "core", report["corePassed"], "/ 10")
    expected = set(args.cases or REGISTRY)
    if args.direct_only and not args.cases:
        expected = set(SCENARIOS)
    return int(any(report["cases"][case]["status"] != "pass" for case in expected))


if __name__ == "__main__":
    sys.exit(main())
