"""Pinned offline checks for the optional local knowledge executable."""
import argparse
from collections import Counter
import hashlib
import json
import math
from pathlib import Path
import platform
import subprocess

import rdflib as rdf


def arguments(revision, extra=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--checkout", required=True, type=Path)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    if extra:
        extra(parser)
    args = parser.parse_args()
    if args.report.exists():
        parser.error("supply a new report path")
    args.cli = args.cli.resolve(strict=True)
    args.checkout = args.checkout.resolve(strict=True)
    git = ["git", "-C", str(args.checkout)]
    sha = subprocess.check_output(git + ["rev-parse", "HEAD"], text=True).strip()
    if sha != revision or subprocess.check_output(git + ["status", "--porcelain"]):
        parser.error(f"need clean checkout {revision}")
    if rdf.__version__ != "7.2.1":
        parser.error("install rdflib==7.2.1 in an isolated environment")
    rdf.NORMALIZE_LITERALS = False
    return args


def unique(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate candidate field")
    return obj


def finite(token):
    value = float(token)
    if not math.isfinite(value):
        raise ValueError("non-finite candidate number")
    return value


def call(cli, request):
    proc = subprocess.run([cli], input=json.dumps(request, ensure_ascii=False).encode("utf-8"),
                          capture_output=True, timeout=30)
    out = json.loads(proc.stdout.decode("utf-8"), object_pairs_hook=unique,
                     parse_constant=finite, parse_float=finite)
    if not isinstance(out, dict) or type(out.get("ok")) is not bool:
        raise ValueError("invalid candidate status")
    if proc.returncode != (0 if out["ok"] else 1):
        raise RuntimeError("exit and reply disagree")
    return out


def save(args, revision, cases, **more):
    counts = dict(Counter(c["status"] for c in cases))
    report = {"schema": 1, "revision": revision, "system": platform.system(),
              "machine": platform.machine(), "python": platform.python_version(),
              "rdflib": rdf.__version__, "cliSha256": hashlib.sha256(args.cli.read_bytes()).hexdigest(),
              "counts": counts, "total": len(cases), "cases": cases, **more}
    with args.report.open("x", encoding="utf-8") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)
    print(counts, flush=True)
    for case in [c for c in cases if c["status"] == "fail"][:12]:
        print(case, flush=True)
    return int(not counts.get("pass") or bool(counts.get("fail")))
