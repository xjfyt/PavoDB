"""Inspect versioned glibc imports in the five x86-64 Linux test artifacts."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

ARTIFACTS = ("pavo", "pavo-runner", "pavodb-server", "pavo-knowledge", "libpavodb_ffi.so")


def version(text):
    if not re.fullmatch(r"[0-9]+\.[0-9]+(?:\.[0-9]+)?", text):
        raise ValueError(f"unknown glibc requirement {text!r}")
    parts = tuple(map(int, text.split(".")))
    return parts if len(parts) == 3 else (*parts, 0)


def requirements(output):
    """Read only version *needs*, never count versions provided by a library."""
    entries = re.split(r"(?m)^Version needs section '[^']+' contains (\d+) entr(?:y|ies):",
                       output)
    if len(entries) != 3:
        raise ValueError("expected one version needs section")
    section = re.split(r"(?m)^Version \w+ section ", entries[2], maxsplit=1)[0]
    records = re.findall(r"\bFile:\s*(\S+)\s+Cnt:\s*(\d+)", section)
    names = re.findall(r"\bName:\s*(\S+)", section)
    if len(records) != int(entries[1]) or len(names) != sum(int(n) for _, n in records):
        raise ValueError("incomplete version needs section")
    imported = {n[len("GLIBC_"):] for n in names if n.startswith("GLIBC_")}
    if not imported:
        raise ValueError("no versioned glibc symbols")
    return sorted(imported, key=version)


def inspect(path, maximum):
    h = hashlib.sha256()
    with path.open("rb") as file:
        header = file.read(20)
        # EI_CLASS=64, EI_DATA=little endian, e_machine=EM_X86_64.
        if not header.startswith(b"\x7fELF\x02\x01") or header[18:20] != b"\x3e\x00":
            raise ValueError("expected an x86-64 ELF")
        h.update(header)
        for block in iter(lambda: file.read(1 << 20), b""):
            h.update(block)
    result = subprocess.run(["readelf", "--version-info", "--wide", str(path.resolve())],
                            env=dict(os.environ, LC_ALL="C"), timeout=30,
                            capture_output=True, check=True, text=True, encoding="utf-8")
    if result.stderr:
        raise ValueError("readelf produced diagnostics")
    names = requirements(result.stdout)
    return dict(sha256=h.hexdigest(), required=names, highest=names[-1],
                status="PASS" if version(names[-1]) <= version(maximum) else "FAIL")


def check(directory, maximum):
    files = {}
    for name in ARTIFACTS:
        try:
            files[name] = inspect(directory / name, maximum)
        except (OSError, subprocess.SubprocessError, ValueError) as error:
            files[name] = dict(status="INCOMPLETE", reason=str(error) if isinstance(error, ValueError)
                               else type(error).__name__)
    statuses = {r["status"] for r in files.values()}
    status = "FAIL" if "FAIL" in statuses else "INCOMPLETE" if "INCOMPLETE" in statuses else "PASS"
    return dict(format=1, utc=datetime.now(timezone.utc).isoformat(), inspection="x86_64-glibc-needs",
                maximum=maximum, artifacts=files, status=status)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--maximum", default="2.28")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    try:
        version(args.maximum)
        data = check(args.bin_dir, args.maximum)
        with args.report.open("x", encoding="utf-8") as file:
            json.dump(data, file, indent=2)
            file.write("\n")
    except (ValueError, OSError) as error:
        print(error, file=sys.stderr)
        return 2
    for name, record in data["artifacts"].items():
        print(name, record["status"], record.get("highest", record.get("reason")))
    return {"PASS": 0, "FAIL": 1, "INCOMPLETE": 2}[data["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
