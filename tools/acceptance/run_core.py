"""Run the frozen PavoDB core-v1 corpus. Only a complete 200/200 run may succeed."""

import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import importlib.metadata
import json
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time

from python_cases import Blocked, check_python
from registry import GROUPS, IDS, MANIFEST, PIN, ROOT, audit, file_hash, frozen, implementations, text_hash
from runner_cases import Difference, Inconclusive, check_runner, unique_pairs
from rust_cases import check_rust


def utc():
    return datetime.now(timezone.utc).isoformat()


def version(args):
    try:
        output = subprocess.run(args, capture_output=True, timeout=15, cwd=ROOT, check=True).stdout
        return output.decode("utf-8", "replace").strip().splitlines()[0]
    except (OSError, IndexError, subprocess.SubprocessError):
        return None


def package(name):
    try:
        return importlib.metadata.version(name)
    except importlib.metadata.PackageNotFoundError:
        return None


def identity(binary):
    try:
        return file_hash(binary)
    except OSError:
        return None


def metadata(executor):
    git = (ROOT / ".git").exists()
    return {
        "suite": "core-v1", "format": 1, "startedUtc": utc(), "expectedManifestSha256": PIN,
        "platform": platform.system(), "release": platform.release(), "machine": platform.machine(),
        "python": platform.python_version(), "node": version(["node", "--version"]),
        "cargo": version(["cargo", "--version"]), "rustc": version(["rustc", "--version"]),
        "packages": {name: package(name) for name in ["kuzu", "ladybug", "neo4j"]},
        "head": version(["git", "rev-parse", "HEAD"]) if git else None,
        "revision": version(["git", "describe", "--always", "--dirty"]) if git else None,
        "cargoProfile": "release" if executor.release else "test",
        "cargoLockSha256": identity(ROOT / "Cargo.lock"),
        "harnessSha256": {p.name: text_hash(p) for p in sorted(MANIFEST.parent.glob("*.py"))},
        "binarySha256": executor.digests(),
    }


def tools_for(kind):
    if kind in ("runner", "unittest", "typescript", "fault", "interrupted", "roundtrip"):
        return ["runner"]
    if kind in ("server", "driver"):
        return ["server"]
    if kind == "native":
        return ["ffi"]
    return []


class Executor:
    def __init__(self, directory):
        self.directory = directory.resolve()
        self.release = self.directory.name == "release"
        suffix = ".exe" if sys.platform == "win32" else ""
        library = {"win32": "pavodb_ffi.dll", "darwin": "libpavodb_ffi.dylib"}
        self.files = {
            "runner": self.directory / ("pavo-runner" + suffix),
            "server": self.directory / ("pavodb-server" + suffix),
            "ffi": self.directory / library.get(sys.platform, "libpavodb_ffi.so"),
        }
        self.rounds = None

    def digests(self):
        return {key: identity(path) for key, path in self.files.items()}

    def run(self, case):
        kind, spec = case.kind, case.spec
        for key in tools_for(kind):
            if not self.files[key].is_file():
                raise Blocked(f"missing {self.files[key].name}")
        runner = self.files["runner"]
        if kind == "runner":
            return check_runner(runner, spec)
        if kind == "rust":
            return check_rust(spec, self.release)
        if kind == "unittest":
            return check_python(runner, spec)
        if kind in ("fault", "interrupted"):
            from recovery_cases import check_fault, check_interrupted
            return (check_fault if kind == "fault" else check_interrupted)(runner, spec)
        if kind == "roundtrip":
            from migration_cases import RoundTrips
            if self.rounds is None:
                self.rounds = RoundTrips(runner)
            return self.rounds.check(spec)
        from host_cases import check_driver, check_smoke, check_ts
        if kind == "typescript":
            return check_ts(runner, spec)
        if kind in ("server", "native"):
            return check_smoke(self.files["server"] if kind == "server" else self.directory, spec)
        if kind == "driver":
            return check_driver(self.files["server"], spec)
        raise Blocked(f"unknown scenario type {kind}")


def diagnostic(error):
    # 日志、令牌、命令行和用户目录不进报告。
    text = str(error)
    for root in (ROOT, Path(tempfile.gettempdir()), Path.home()):
        text = text.replace(str(root), "<local>").replace(root.as_posix(), "<local>")
    return text[:500]


def measure(executor, case):
    started = time.monotonic()
    try:
        evidence = executor.run(case)
        if not evidence:
            raise Inconclusive("no evidence returned")
        result = {"status": "pass", "evidence": evidence}
    except (Blocked, Difference, Inconclusive) as exc:
        status = "blocked" if isinstance(exc, Blocked) else (
            "difference" if isinstance(exc, Difference) else "inconclusive")
        result = {"status": status, "reason": diagnostic(exc)}
    except (TimeoutError, subprocess.TimeoutExpired):
        result = {"status": "timeout", "reason": "worker deadline exceeded"}
    except subprocess.CalledProcessError as exc:
        result = {"status": "error", "reason": f"worker exit {exc.returncode}"}
    except (FileNotFoundError, PermissionError, ImportError) as exc:
        result = {"status": "blocked", "reason": type(exc).__name__}
    except Exception as exc:
        # 失败不得中止其他独立场景。记录异常类供按编号复验，避免复制外部进程输出。
        result = {"status": "error", "reason": type(exc).__name__}
    result["seconds"] = round(time.monotonic() - started, 6)
    return result


# Format 1 of scripts/check-platform.py. The full run includes every smoke check.
SMOKE_CHECKS = {"cli-paths", "c-abi", "exports", "http", "python", "viewer", "jsonl", "commit-crash"}
FULL_CHECKS = SMOKE_CHECKS | {"docs", "platform-tests", "ffi-tests", "format", "lint", "workspace",
                              "minimal", "build"}


def invalid_constant(_):
    raise ValueError("invalid JSON number")


def check_platform_identity(path, executor, report):
    """Match the three programs used by core-v1 to a trusted local platform report."""
    try:
        raw = path.read_bytes()
        report["platformReportSha256"] = hashlib.sha256(raw).hexdigest()
        doc = json.loads(raw, object_pairs_hook=unique_pairs, parse_constant=invalid_constant)
    except (Difference, OSError, ValueError, RecursionError):
        return "invalid or unreadable platform report"
    if (not isinstance(doc, dict) or type(doc.get("format")) is not int or doc["format"] != 1
            or type(doc.get("smokeOnly")) is not bool or doc.get("automated") != "PASS"):
        return "expected a passing format-1 platform report"
    smoke = doc["smokeOnly"]
    checks = doc.get("checks")
    expected = SMOKE_CHECKS if smoke else FULL_CHECKS
    if (not isinstance(checks, list) or len(checks) != len(expected)
            or any(not isinstance(x, dict) or x.get("status") != "PASS"
                   or not isinstance(x.get("id"), str) for x in checks)
            or {x["id"] for x in checks} != expected):
        return "incomplete platform checks"
    header = doc.get("platform")
    if (not isinstance(header, dict) or header.get("dirty") is not False
            or not report["head"] or not report["revision"] or report["revision"].endswith("-dirty")
            or header.get("commit") != report["head"] or not report["cargoLockSha256"]
            or header.get("lockSha256") != report["cargoLockSha256"]):
        return "platform source or lock mismatch"
    if (header.get("system") != report["platform"] or header.get("machine") != report["machine"]
            or doc.get("profile") != ("release" if executor.release else "debug")):
        return "platform or build profile mismatch"
    artifacts = doc.get("artifacts")
    for key, label in [("runner", "pavo-runner"), ("server", "pavodb-server"), ("ffi", "ffi")]:
        entry = artifacts.get(label) if isinstance(artifacts, dict) else None
        actual = report["binarySha256"][key]
        if (not isinstance(entry, dict) or entry.get("name") != executor.files[key].name
                or not actual or entry.get("sha256") != actual):
            return f"platform binary mismatch: {label}"
    report["platformSmokeOnly"] = smoke
    return None


def verify_identity(report, after):
    before = report["binarySha256"]
    if before == after:
        return
    report["finalBinarySha256"] = after
    for item in report["cases"]:
        if item["status"] == "pass" and any(before[k] != after[k] for k in tools_for(item["kind"])):
            item.update(status="inconclusive", reason="candidate identity changed during run")


def summarize(report):
    cases = report["cases"]
    all_ids = [case["id"] for case in cases]
    counts = Counter(case["status"] for case in cases)
    groups = {}
    for key, (name, total) in GROUPS.items():
        detail = Counter(case["status"] for case in cases if case["id"].startswith(key))
        groups[key] = {"name": name, "total": total, "counts": dict(detail)}
    if (all_ids != IDS or report.get("interrupted") or report.get("manifestError")
            or report.get("platformError")):
        status = "fail"
    elif counts["pass"] == 200:
        status = "pass"
    elif counts["not-run"] and counts["pass"] + counts["not-run"] == 200:
        status = "partial"
    else:
        status = "fail"
    report.update(status=status, total=200, passed=counts["pass"], groups=groups,
                  counts=dict(counts), finishedUtc=utc())
    return {"pass": 0, "partial": 2, "fail": 1}[status]


def run(executor, selected, platform_report=None):
    started = time.monotonic()
    report = metadata(executor)
    try:
        report["manifestSha256"] = text_hash(MANIFEST)
        doc = frozen()
        cases = implementations()
        issues = audit(doc, cases)
        entries = doc["cases"]
    except (Difference, OSError, ImportError, ValueError, KeyError, TypeError) as exc:
        report["manifestError"] = diagnostic(exc)
        entries = [{"id": key} for key in IDS]
        cases, issues = {}, dict.fromkeys(IDS, "invalid or unavailable acceptance registry")
    if platform_report is not None:
        error = check_platform_identity(platform_report, executor, report)
        if error:
            report["platformError"] = error
            issues = dict.fromkeys(IDS, error)
    report["cases"] = records = []
    for entry in entries:
        key = entry["id"]
        record = {**entry, "status": "not-run"}
        if key not in selected:
            record["reason"] = "not selected"
        elif key in issues:
            record.update(status="blocked", reason=issues[key])
        elif report.get("interrupted"):
            record["reason"] = "run interrupted"
        else:
            try:
                record.update(measure(executor, cases[key]))
            except KeyboardInterrupt:
                report["interrupted"] = True
                record.update(status="inconclusive", reason="interrupted")
        records.append(record)
        if record["status"] not in ("pass", "not-run"):
            print(key, record["status"], record["reason"], file=sys.stderr, flush=True)
        if int(key[1:]) == GROUPS[key[0]][1]:
            passed = sum(r["status"] == "pass" for r in records if r["id"][0] == key[0])
            print(f"{key[0]} {passed}/{GROUPS[key[0]][1]}", flush=True)
    verify_identity(report, executor.digests())
    report["seconds"] = round(time.monotonic() - started, 6)
    return report, summarize(report)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--platform-report", type=Path,
                        help="require matching binaries, source and profile from check-platform.py")
    selector = parser.add_mutually_exclusive_group()
    selector.add_argument("--group", nargs="+", choices=list(GROUPS))
    selector.add_argument("--ids", nargs="+", choices=IDS)
    args = parser.parse_args(argv)
    selected = set(args.ids or [key for key in IDS if key[0] in (args.group or GROUPS)])
    try:
        output = args.report.open("x", encoding="utf-8")
    except OSError:
        parser.error("report must be a new file in an existing writable directory")
    with output:
        report, code = run(Executor(args.bin_dir), selected, args.platform_report)
        json.dump(report, output, indent=2, ensure_ascii=False, allow_nan=False)
        output.write("\n")
    print(f"core-v1 {report['status']}: {report['passed']}/200 in {report['seconds']:.2f}s")
    return code


if __name__ == "__main__":
    sys.exit(main())
