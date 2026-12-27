"""Run only the versioned semantic extension cases on a locked Rust build."""
import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import platform
import re
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/acceptance"))
from runner_cases import Difference, require, unique_pairs
from rust_cases import verify_rust

MANIFEST = Path(__file__).with_name("knowledge-v1.json")
PIN = "b19659e4b2b90ace6063179b845558e3ba3b44ab5eeb963e0ec90f2cfb0cd210"
VERSION = "knowledge-v1"
COUNT = 38
GROUPS = {"identity": 2, "journal": 7, "offline": 2, "vocabulary": 5, "shapes": 6,
          "transaction": 3, "proof": 6, "retrieval": 4, "recovery": 1, "workflow": 2}


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as reader:
        for part in iter(lambda: reader.read(1 << 20), b""):
            h.update(part)
    return h.hexdigest()


def source_hash(path):
    return hashlib.sha256(path.read_bytes().replace(b"\r\n", b"\n")).hexdigest()


def validate(manifest):
    require(manifest["suite"] == VERSION, "unknown suite")
    cases = manifest["cases"]
    require([c["id"] for c in cases] == [f"S{i:02}" for i in range(1, COUNT + 1)],
            "frozen case ids changed")
    require(Counter(c["group"] for c in cases) == GROUPS, "unexpected case grouping")
    require(len(set((c["target"], c["test"]) for c in cases)) == COUNT,
            "duplicate test target")
    sources = {"crates/pavodb-knowledge/tests/common/mod.rs", "crates/pavodb/tests/support/mod.rs"}
    for c in cases:
        require(all(re.fullmatch("[a-z][a-z0-9_]*", c[key]) for key in ("target", "test")),
                "expected an integration target and a top-level test name")
        sources.add(f"crates/pavodb-knowledge/tests/{c['target']}.rs")
    require(set(manifest["sources"]) == sources, "missing or extra assertion source")
    for path, expected in manifest["sources"].items():
        require(source_hash(ROOT / path) == expected, f"test source changed: {path}")
    return cases


def frozen():
    require(source_hash(MANIFEST) == PIN, "manifest digest mismatch")
    return validate(json.loads(MANIFEST.read_text(encoding="utf-8"), object_pairs_hook=unique_pairs))


def build(release, offline):
    cmd = ["cargo", "test", "--locked", "-p", "pavodb-knowledge", "--tests", "--no-run",
           "--message-format=json-render-diagnostics"]
    if release:
        cmd.append("--release")
    if offline:
        cmd.append("--offline")
    # Only accept binary paths from this build, never a deps-directory glob.
    raw = subprocess.check_output(cmd, cwd=ROOT, timeout=3600)
    targets = {}
    for line in raw.splitlines():
        event = json.loads(line)
        if event["reason"] != "compiler-artifact" or event["target"]["kind"] != ["test"]:
            continue
        name = event["target"]["name"]
        binary = event.get("executable")
        if binary and event["profile"]["test"]:
            require(name not in targets, f"duplicate test binary {name}")
            targets[name] = Path(binary)
    return targets


def run_case(binary, case):
    cmd = [binary, case["test"], "--exact", "--format", "pretty", "--color", "never"]
    result = subprocess.run(cmd, cwd=ROOT, timeout=180, capture_output=True, stdin=subprocess.DEVNULL)
    output = result.stdout.decode("utf-8", errors="replace")
    if result.returncode:
        # Preserve failed assertions separately from a missing executable or
        # abnormal process exit. Never attach a raw log to the JSON receipt.
        sys.stderr.buffer.write(result.stdout[-3000:] + result.stderr[-1000:])
        if "test result: FAILED" in output:
            raise Difference("test assertion failed")
        raise RuntimeError(f"test process exited {result.returncode}")
    verify_rust(output, case["test"])


def summary(rows):
    passed = sum(row["status"] == "PASS" for row in rows)
    failed = sum(row["status"] == "FAIL" for row in rows)
    ids = {r["id"] for r in rows}
    require(len(ids) == len(rows), "duplicate receipt")
    require(ids <= {f"S{i:02}" for i in range(1, COUNT + 1)}, "unexpected case id")
    require(all(row["status"] in {"PASS", "FAIL", "INCOMPLETE"} for row in rows),
            "unknown case status")
    return dict(planned=COUNT, passed=passed, failed=failed, incomplete=COUNT - passed - failed,
                status="FAIL" if failed else "PASS" if passed == COUNT else "INCOMPLETE")


def recheck_binaries(report, targets):
    # A concurrent Cargo build can replace one program shared by several cases.
    problems = {}
    for name, before in report["binaries"].items():
        try:
            if digest(targets[name]) != before:
                problems[name] = "test binary changed during the run"
        except OSError as exc:
            problems[name] = f"test binary unavailable after the run ({type(exc).__name__})"
    for row in report["cases"]:
        if row["status"] == "PASS" and row["target"] in problems:
            row.update(status="INCOMPLETE", reason=problems[row["target"]])
            print(row["id"], row["status"], row["reason"], file=sys.stderr, flush=True)


def run(report, release, offline):
    cases = frozen()
    built = build(release, offline)
    needed = {case["target"] for case in cases}
    targets = {key: path.resolve(strict=True) for key, path in built.items() if key in needed}
    report["binaries"] = {key: digest(path) for key, path in targets.items()}
    require(frozen() == cases, "assertions changed while compiling")
    for case in cases:
        start = time.monotonic()
        row = dict(case)
        try:
            if case["target"] not in targets:
                raise RuntimeError("target was not built")
            run_case(targets[case["target"]], case)
            row["status"] = "PASS"
        except Difference as exc:
            row.update(status="FAIL", reason=str(exc))
        except (OSError, subprocess.SubprocessError, RuntimeError) as exc:
            row.update(status="INCOMPLETE", reason=type(exc).__name__)
        row["milliseconds"] = round((time.monotonic() - start) * 1000, 3)
        report["cases"].append(row)
        print(case["id"], row["status"], case["test"], flush=True)
    recheck_binaries(report, targets)
    require(frozen() == cases, "assertions changed during the run")


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    report = dict(suite=VERSION, sha256=PIN, platform=platform.platform(),
                  profile="release" if args.release else "test", cases=[],
                  started=datetime.now(timezone.utc).isoformat())
    with args.report.open("x", encoding="utf-8") as out:
        try:
            report["revision"] = subprocess.check_output(
                ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True, timeout=15).strip()
            report["lockSha256"] = source_hash(ROOT / "Cargo.lock")
            run(report, args.release, args.offline)
        except (Difference, IndexError, KeyError, OSError, subprocess.SubprocessError,
                TypeError, ValueError, RuntimeError) as exc:
            report["error"] = str(exc) if isinstance(exc, Difference) else type(exc).__name__
            print(exc, file=sys.stderr)
        report.update(summary(report["cases"]))
        if "error" in report:
            report["status"] = "INCOMPLETE"
        report["ended"] = datetime.now(timezone.utc).isoformat()
        json.dump(report, out, indent=2, ensure_ascii=False)
        print(VERSION, report["status"], f"{report['passed']}/{COUNT}")
    return {"PASS": 0, "FAIL": 1, "INCOMPLETE": 2}[report["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
