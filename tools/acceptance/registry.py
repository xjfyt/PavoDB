"""验收清单及冻结源核对。此模块不会重新生成或改写清单。"""

import hashlib
import importlib
import json
from pathlib import Path
import re

from runner_cases import require, unique_pairs
from rust_cases import ROOT, rust_source
from scenarios import GROUPS


MANIFEST = Path(__file__).with_name("core-v1.json")
PIN = "913eb6f93f6831611dcdec92abb7ea3b9e5e6a89a9683942cdcdbeae2b9820ae"
MODULES = ["catalog_cases", "read_cases", "write_cases", "path_cases",
           "recovery_cases", "migration_cases", "host_cases"]
IDS = [f"{group}{n:02d}" for group, (_, count) in GROUPS.items() for n in range(1, count + 1)]


def file_hash(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def text_hash(path):
    return hashlib.sha256(path.read_bytes().replace(b"\r\n", b"\n")).hexdigest()


def assertion_files(case):
    """锁定复用的外部断言。被测实现、驱动与候选二进制独立记录。"""
    kind, spec = case.kind, case.spec
    if kind == "runner":
        return []
    if kind == "rust":
        return [rust_source(spec)]
    if kind == "unittest":
        if spec["directory"] == "prototypes/hosts":
            return ["prototypes/hosts/test_viewer.py"]
        return [f"{spec['directory']}/{spec['name'].split('.')[0]}.py"]
    if kind == "typescript":
        return ["tools/typescript/pavodb.test.ts"]
    if kind == "fault":
        return ["tools/bench/bench.py"]
    if kind == "interrupted":
        return ["tools/bench/bench.py", "tools/bench/commit_crash.py"]
    if kind == "roundtrip":
        return ["tools/migration/roundtrip.py", "tools/conformance/reference.py"]
    if kind == "native":
        return sorted({spec["script"], "crates/pavodb-ffi/tests/smoke.py", "crates/pavodb-ffi/tests/embed.c"})
    if kind == "server":
        return sorted({spec["script"], "crates/pavodb-server/tests/smoke.py"})
    if kind == "driver":
        return [spec["script"], "tools/conformance/bolt_reference.py",
                "crates/pavodb-server/tests/bolt_smoke.py", "crates/pavodb-server/tests/smoke.py"]
    raise ValueError(f"unknown scenario type {kind}")


def descriptor(case):
    return {"id": case.id, "title": case.title, "kind": case.kind,
            "sha256": case.fingerprint(), "sources": assertion_files(case)}


def implementations():
    result = {}
    for module in MODULES:
        for case in importlib.import_module(module).CASES:
            require(case.id not in result, f"duplicate scenario {case.id}")
            result[case.id] = case
    return result


def validate(document):
    require(document["suite"] == "core-v1", "unknown core suite")
    require(document["groups"] == {k: list(v) for k, v in GROUPS.items()}, "group counts changed")
    cases = document["cases"]
    require([c["id"] for c in cases] == IDS and len(IDS) == 200, "expected the 200 ordered identifiers")
    for field in ("title", "sha256"):
        require(len({c[field] for c in cases}) == 200, f"duplicate {field}")
    require(set(document["sources"]) == {path for c in cases for path in c["sources"]},
            "incomplete assertion file list")
    for value in [c["sha256"] for c in cases] + list(document["sources"].values()):
        require(re.fullmatch("[a-f0-9]{64}", value), "invalid SHA-256")


def frozen():
    require(text_hash(MANIFEST) == PIN, "core-v1 manifest digest mismatch")
    document = json.loads(MANIFEST.read_text(encoding="utf-8"), object_pairs_hook=unique_pairs)
    validate(document)
    return document


def audit(document, cases):
    bad_sources = {}
    for path, expected in document["sources"].items():
        try:
            if text_hash(ROOT / path) != expected:
                bad_sources[path] = "changed assertion file"
        except OSError:
            bad_sources[path] = "missing assertion file"
    issues = {}
    require(not set(cases).difference(IDS), "extra scenario outside frozen denominator")
    for item in document["cases"]:
        key = item["id"]
        if key not in cases:
            issues[key] = "missing scenario"
        elif descriptor(cases[key]) != item:
            issues[key] = "changed inputs, title, owner or expectation"
        else:
            for path in item["sources"]:
                if path in bad_sources:
                    issues[key] = f"{bad_sources[path]}: {path}"
                    break
    return issues
