"""Exercise local, native PavoDB binaries on disposable data; no external service."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
SYSTEM = platform.system()
PYTHON = sys.executable
MANUAL = ["filesystem", "capacity", "process-memory", "foreign-host", "power-loss"]
FULL_CHECKS = {"docs", "platform-tests", "ffi-tests", "format", "lint", "workspace", "minimal",
               "build", "cli-paths", "c-abi", "exports", "http", "python", "viewer", "jsonl",
               "commit-crash"}


def digest(file):
    h = hashlib.sha256()
    with file.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def binaries(directory, system):
    suffix = ".exe" if system == "Windows" else ""
    lib = {"Windows": "pavodb_ffi.dll", "Darwin": "libpavodb_ffi.dylib",
           "Linux": "libpavodb_ffi.so"}[system]
    return {**{name: directory / (name + suffix)
               for name in ("pavo", "pavo-runner", "pavodb-server")},
            "ffi": directory / lib}


def cargo_target():
    return Path(os.environ.get("CARGO_TARGET_DIR") or "target").resolve()


def preservation_path(path):
    if path.exists() or path.is_symlink():
        raise FileExistsError(f"preservation directory already exists: {path}")
    path = path.resolve()
    target = cargo_target()
    if path.is_relative_to(target) or target.is_relative_to(path):
        raise ValueError("preservation directory must be separate from CARGO_TARGET_DIR")
    return path


def preserve_binaries(path, report, report_text):
    checks = report["checks"]
    if (report["smokeOnly"] or report["automated"] != "PASS" or outcome(checks) != "PASS"
            or report["profile"] not in ("debug", "release") or len(checks) != len(FULL_CHECKS)
            or {row["id"] for row in checks} != FULL_CHECKS):
        raise ValueError("expected a complete passing platform check")
    path = preservation_path(path)
    source = cargo_target() / report["profile"]
    if source.resolve() != source:
        raise ValueError("expected a direct profile directory in CARGO_TARGET_DIR")
    tested = {}
    for key, src in binaries(source, SYSTEM).items():
        artifact = report["artifacts"].get(key, {})
        if artifact.get("name") != src.name:
            raise ValueError(f"missing or unexpected platform artifact: {key}")
        tested[src.name] = artifact.get("sha256")
    extras = (["pavo-knowledge.exe", "pavodb_ffi.dll.lib"] if SYSTEM == "Windows"
              else ["pavo-knowledge"])
    companions = {}
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent, prefix=".pavo-staging-") as temp:
        stage = Path(temp)
        for name in [*tested, *extras]:
            src = source / name
            if src.is_symlink() or not src.is_file():
                raise ValueError(f"expected a regular file: {src}")
            expected = tested.get(name)
            if name in extras:
                expected = companions[name] = digest(src)
            saved = stage / name
            shutil.copy2(src, saved)
            if digest(saved) != expected:
                raise ValueError(f"preserved file digest mismatch: {name}")

        # Reserve exclusively even if another process claimed the name during the checks.
        # Expose the complete profile directory last, after both reports are in place.
        manifest = json.dumps({"platformChecked": False, "sha256": companions}, indent=2) + "\n"
        path.mkdir(mode=0o700)
        created = []
        try:
            for name, data in (("companions.json", manifest), ("platform.json", report_text)):
                dest = path / name
                with dest.open("x", encoding="utf-8") as out:
                    created.append(dest)
                    out.write(data)
            stage.rename(path / report["profile"])
        except BaseException:
            # Never recursively delete files another process may have added.
            for dest in created:
                dest.unlink(missing_ok=True)
            if not any(path.iterdir()):
                path.rmdir()
            raise


def clean(value, replacements):
    for literal, alias in replacements:
        if literal:
            value = value.replace(literal, alias)
    value = re.sub(r"(?i)\b(https?://)[^/\s]+@", r"\1<redacted>@", value)
    value = re.sub(r"(?i)\b(?:bearer\s+|(?:token|password|secret)\s*[:=]\s*)\S+",
                   "<redacted>", value)
    return value


def short_output(cmd):
    try:
        result = subprocess.run(cmd, cwd=ROOT, stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=15, check=True, env=environment())
        return result.stdout.decode("utf-8", "replace").strip()[:512]
    except (OSError, subprocess.SubprocessError):
        return None


def environment():
    env = dict(os.environ, PYTHONUTF8="1", PYTHONDONTWRITEBYTECODE="1",
               RUSTUP_AUTO_INSTALL="0")
    # Several native clients rely on Python assertions.
    env.pop("PYTHONOPTIMIZE", None)
    return env


def machine():
    git = short_output(["git", "rev-parse", "HEAD"])
    changes = short_output(["git", "status", "--porcelain"])
    return {"system": SYSTEM, "osVersion": platform.version(), "release": platform.release(),
            "machine": platform.machine(), "libc": platform.libc_ver() if SYSTEM == "Linux" else None,
            "python": platform.python_version(), "rustc": short_output(["rustc", "-vV"]),
            "cargo": short_output(["cargo", "--version"]), "commit": git,
            "dirty": None if changes is None else bool(changes),
            "lockSha256": digest(ROOT / "Cargo.lock")}


def terminate(proc):
    # Limit cleanup to this child and its descendants. Windows HTTP smoke needs
    # a real inherited console and manages its server's console group itself.
    if proc.poll() is not None:
        return
    try:
        if os.name == "nt":
            subprocess.run(["taskkill.exe", "/PID", str(proc.pid), "/T", "/F"],
                           capture_output=True, timeout=10)
        else:
            os.killpg(proc.pid, signal.SIGKILL)
    except (OSError, subprocess.SubprocessError):
        pass
    if proc.poll() is None:
        proc.kill()
    proc.wait(timeout=10)


def failed_rust_tests(stream):
    """Keep early test names when later successful targets displace the failure."""
    stream.seek(0)
    found = []
    for raw in iter(lambda: stream.readline(4096), b""):
        match = re.fullmatch(rb"test ([A-Za-z0-9_:]{1,180}) \.\.\. FAILED\r?\n?", raw)
        if match:
            found.append(match[1].decode("ascii"))
            if len(found) == 4:
                break
    return "\nFailed Rust tests: " + ", ".join(found) if found else ""


def execute(cmd, env, timeout):
    with tempfile.TemporaryFile() as out:
        proc = subprocess.Popen(cmd, cwd=ROOT, stdin=subprocess.DEVNULL, env=env,
                                stdout=out, stderr=subprocess.STDOUT,
                                start_new_session=os.name == "posix")
        try:
            code = proc.wait(timeout=timeout)
        finally:
            if proc.poll() is None:
                terminate(proc)
        out.seek(max(out.tell() - 8192, 0))
        tail = out.read().decode("utf-8", "replace").strip()
        if code and list(cmd[:2]) == ["cargo", "test"]:
            tail += failed_rust_tests(out)
        return code, tail


def cli_check(call, cli, work):
    db = work / "图 数据.pavo"
    script = work / "输入 脚本.cypher"
    script.write_bytes(("CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING);\r\n"
                        "// comment\rCREATE (:V {id:7,name:'北京 🦚'});").encode())
    read = ["--format", "json", "-c", "MATCH (v:V) RETURN v.id,v.name ORDER BY v.id"]
    call([cli, "--create", db, "--atomic", "-f", script])
    before = digest(db)
    call([cli, "--create", db, "-c", "RETURN 1"], expect=1)
    if before != digest(db):
        raise ValueError("exclusive create changed an existing database")
    script.write_bytes(b"CREATE (:V {id:8});\r\nCREATE (:V {id:7});")
    failure = call([cli, "--existing", db, "--atomic", "-f", script], expect=1)
    if "transaction rolled back" not in failure:
        raise ValueError("missing rollback confirmation")
    before = digest(db)
    copy = work / "副本"
    call([cli, "--copy", db, copy])
    for path in (db, copy / "graph.pavo"):
        reply = call([cli, "--read-only", path, *read])
        if json.loads(reply)["rows"] != [[7, "北京 🦚"]]:
            raise ValueError("unexpected Unicode, partial transaction, or copy mismatch")
        page = call([cli, "--disk-query", path, "--params", '{"k":7}', "--format", "json",
                     "-c", "MATCH (v:V {id:$k}) RETURN v.id,v.name ORDER BY v.id LIMIT 1"])
        if json.loads(page) != json.loads(reply):
            raise ValueError("disk primary-key lookup differs from full query")
    call([cli, "--disk-query", db, "-c", "CREATE (:V {id:9})"], expect=1)
    meta = json.loads(call([cli, "--records", "info", db]))
    if meta["hasIndexes"] is not True:
        raise ValueError("new v2 database missing persistent indexes")
    if meta["nodes"] != 1 or meta["edges"] != 0:
        raise ValueError("unexpected v2 record counts")
    node = json.loads(call([cli, "--records", "nodes", db, "--limit", "1"]))
    if node["id"] != 7 or node["name"] != "北京 🦚":
        raise ValueError("v2 streaming read changed the record")
    if call([cli, "--records", "nodes", db, "--after", node["_id"]]):
        raise ValueError("duplicate record on resume")
    rejected = call([cli, "--records", "info", db, "--max-graph-bytes", "1"], expect=1)
    if "max_graph_bytes" not in rejected:
        raise ValueError("tiny v2 size limit did not trigger a capacity error")
    if before != digest(db):
        raise ValueError("read-only query or copy changed the source")
    missing = work / "absent.pavo"
    call([cli, "--existing", missing, *read], expect=1)
    if missing.exists():
        raise ValueError("open-existing created a missing database")


class Blocked(Exception):
    pass


def require_tools(names):
    missing = [name for name in names if not shutil.which(name)]
    if missing:
        raise Blocked("missing: " + ", ".join(missing))


def outcome(checks):
    states = {row["status"] for row in checks}
    if "FAIL" in states:
        return "FAIL"
    if states != {"PASS"}:
        return "INCOMPLETE"
    return "PASS"


def probe_summary(name, output):
    report = json.loads(output)
    if name == "commit-crash":
        if report["status"] == "inconclusive":
            raise Blocked("no unconfirmed commit observed, retry the probe")
        if report["status"] != "pass" or not report["cases"]:
            raise ValueError("commit recovery failed")
        return {"cases": len(report["cases"]), "unconfirmed": report["unconfirmed"]}
    if report["failed"] or not report["cases"]:
        raise ValueError("JSONL smoke failed")
    return {"cases": len(report["cases"])}


def run(args, work):
    profile = "release" if args.release else "debug"
    target = cargo_target()
    directory = target / profile
    files = binaries(directory, SYSTEM)
    env = environment()
    env["PAVO_RUNNER"] = str(files["pavo-runner"])
    env["PAVO_CLI"] = str(files["pavo"])
    if args.offline:
        env["CARGO_NET_OFFLINE"] = "true"
    checks = []
    report = {"format": 1, "utc": datetime.now(timezone.utc).isoformat(),
              "platform": machine(), "profile": profile, "smokeOnly": args.smoke_only,
              "offline": env.get("CARGO_NET_OFFLINE") == "true", "checks": checks,
              "manual": {name: "NOT_RUN" for name in MANUAL}, "artifacts": {}}
    replacements = [(str(work), "$TMP"), (str(target), "$TARGET"), (str(ROOT), "$ROOT"),
                    (PYTHON, "python"), (str(Path.home()), "$HOME")]

    def step(name, action, tools=(), artifacts=()):
        row = {"id": name, "commands": []}
        start = time.monotonic()

        def call(argv, expect=0, timeout=180):
            cmd = list(map(str, argv))
            item = {"argv": [clean(arg, replacements) for arg in cmd], "expected": expect}
            row["commands"].append(item)
            code, text = execute(cmd, env, timeout)
            item["exit"] = code
            if code != expect:
                if name == "commit-crash" and code == 1:
                    try:
                        probe_summary(name, text)
                    except (KeyError, ValueError):
                        pass
                raise ValueError(f"exit {code}, expected {expect}\n{text[-2048:]}")
            return text

        print(f"[{name}]", end=" ", flush=True)
        try:
            require_tools(tools)
            if artifacts and not built:
                raise Blocked("build failed, refusing stale artifacts")
            for key in artifacts:
                if key not in report["artifacts"]:
                    raise Blocked("missing artifact: " + str(files[key]))
            details = action(call)
            if isinstance(details, dict):
                row["details"] = details
            row["status"] = "PASS"
        except (Blocked, FileNotFoundError) as error:
            row.update(status="BLOCKED", reason=clean(str(error), replacements))
        except (OSError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as error:
            row.update(status="FAIL", reason=clean(str(error), replacements))
        row["seconds"] = round(time.monotonic() - start, 3)
        checks.append(row)
        print(row["status"], row.get("reason", "")[-600:].encode("ascii", "backslashreplace").decode())
        return row["status"] == "PASS"

    built = True
    if not args.smoke_only:
        flags = ["--locked", *(["--release"] if args.release else [])]
        step("docs", lambda c: c([PYTHON, "scripts/check-docs.py"]))
        step("platform-tests", lambda c: c([PYTHON, "scripts/test_check_platform.py"]))
        step("ffi-tests", lambda c: c([PYTHON, "-m", "unittest", "discover",
                                        "-s", "crates/pavodb-ffi/tests"]))
        step("format", lambda c: c(["cargo", "fmt", "--all", "--check"]),
             ["cargo", "rustfmt"])
        step("lint", lambda c: c(["cargo", "clippy", *flags, "--workspace", "--all-targets",
                                   "--", "-D", "warnings"], timeout=1800), ["cargo", "cargo-clippy"])
        step("workspace", lambda c: c(["cargo", "test", *flags, "--workspace", "--no-fail-fast"],
                                       timeout=3600), ["cargo", "rustc"])
        step("minimal", lambda c: c(["cargo", "test", *flags, "--no-default-features",
                                     "-p", "pavodb", "-p", "pavodb-ffi", "-p", "pavodb-server"],
                                    timeout=1800), ["cargo", "rustc"])
        # Build last so the CLI and runner are the requested default feature set.
        built = step("build", lambda c: c(["cargo", "build", *flags, "--workspace",
                                           "--target-dir", target], timeout=3600), ["cargo", "rustc"])

    if built:
        for key, path in files.items():
            if path.is_file():
                report["artifacts"][key] = {"name": path.name, "sha256": digest(path)}
    runner = files["pavo-runner"]
    step("cli-paths", lambda c: cli_check(c, files["pavo"], work), artifacts=["pavo"])
    cc = ["cl"] if SYSTEM == "Windows" else [os.environ.get("CC", "cc")]
    inspect = {"Windows": ["dumpbin"], "Darwin": ["nm", "otool"], "Linux": ["nm"]}[SYSTEM]
    step("c-abi", lambda c: c([PYTHON, "crates/pavodb-ffi/tests/smoke.py", directory]),
         cc, ["ffi"])
    step("exports", lambda c: c([PYTHON, "crates/pavodb-ffi/tests/coexist.py", directory]),
         cc + inspect, ["ffi"])
    step("http", lambda c: c([PYTHON, "crates/pavodb-server/tests/smoke.py",
                              files["pavodb-server"]]), artifacts=["pavodb-server"])
    step("python", lambda c: c([PYTHON, "-m", "unittest", "discover", "-s", "tools/python"]),
         ["rustc"], ["pavo-runner", "pavo"])
    def viewer(call):
        call([PYTHON, "prototypes/hosts/test_viewer_transport.py"])
        call([PYTHON, "prototypes/hosts/test_viewer.py", "--runner", runner])

    step("viewer", viewer, artifacts=["pavo-runner"])

    for name, script, options in [("jsonl", "bench", ["--smoke"]),
                                  ("commit-crash", "commit_crash", [])]:
        def probe(call):
            path = work / (name + ".json")
            call([PYTHON, f"tools/bench/{script}.py", "--runner", runner, *options,
                  "--report", path], timeout=360)
            return probe_summary(name, path.read_text(encoding="utf-8"))

        step(name, probe, artifacts=["pavo-runner"])
    report["automated"] = outcome(checks)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", action="store_true", help="select the release profile")
    parser.add_argument("--offline", action="store_true", help="use cached Cargo dependencies")
    parser.add_argument("--smoke-only", action="store_true", help="use existing native artifacts")
    parser.add_argument("--preserve-binaries", metavar="DIR", type=Path,
                        help="after a full pass, save binaries and reports in a new directory")
    args = parser.parse_args()
    if SYSTEM not in ("Windows", "Darwin", "Linux"):
        parser.error("expected Windows, macOS or Linux")
    if not args.smoke_only and os.environ.get("CARGO_BUILD_TARGET"):
        parser.error("unset CARGO_BUILD_TARGET for native builds")
    preserve = args.preserve_binaries
    if preserve is not None:
        if args.smoke_only:
            parser.error("--preserve-binaries requires a full check")
        preserve = preserve.absolute()
    os.chdir(ROOT)
    if preserve is not None:
        try:
            preserve = preservation_path(preserve)
        except (OSError, ValueError) as error:
            parser.error(str(error))
    destination = ROOT / "artifacts/platform"
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="pavo-check-") as temp:
        report = run(args, Path(temp).resolve())
    report_text = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    with tempfile.NamedTemporaryFile("w", dir=destination, prefix=f"{SYSTEM}-{platform.machine()}-",
                                     suffix=".json", encoding="utf-8", delete=False) as out:
        out.write(report_text)
    if preserve is not None and report["automated"] == "PASS":
        try:
            preserve_binaries(preserve, report, report_text)
        except (OSError, ValueError) as error:
            print(f"Cannot preserve binaries: {error} (report: {out.name})", file=sys.stderr)
            return 1
        print("Preserved", preserve / report["profile"])
    print(report["automated"], Path(out.name).relative_to(ROOT))
    return {"PASS": 0, "FAIL": 1, "INCOMPLETE": 2}[report["automated"]]


if __name__ == "__main__":
    sys.exit(main())
