"""Record official-driver reference behavior on an empty local Neo4j test instance."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import sys

from bolt_reference import CASES, DATABASE
from run import BASE, fingerprint

WORKER = BASE / "bolt_reference.py"


def observe(port, password):
    if not password or not 1 <= port <= 65535:
        return dict(status="blocked", reason="need local port and PAVO_NEO4J_TEST_PASSWORD")
    command = [sys.executable, str(WORKER), "--neo4j-local", str(port)]
    try:
        proc = subprocess.run(command, input=password.encode("utf-8"),
                              capture_output=True, timeout=120)
        if not proc.returncode:
            result = json.loads(proc.stdout)
            if isinstance(result, dict) and result.get("status") in (
                    "blocked", "complete", "difference"):
                return result
    except subprocess.TimeoutExpired:
        return dict(status="timeout", reason="driver exceeded 120s")
    except (OSError, ValueError):
        pass
    return dict(status="blocked", reason="local worker failed")


def inspect(port, password):
    report = dict(format=1, utc=datetime.now(timezone.utc).isoformat(),
                  workerSha256=fingerprint(WORKER), pavodb=dict(status="unsupported"))
    ref = report["neo4j"] = observe(port, password)
    cases = ref.get("cases")
    report["referencePassed"] = (
        ref.get("status") == "complete" and ref.get("database") == DATABASE
        and all(isinstance(ref.get(k), str) and ref[k] for k in ("driver", "server", "protocol"))
        and isinstance(cases, dict) and set(cases) == set(CASES)
        and all(isinstance(case, dict) and case.get("status") == "pass"
                for case in cases.values()))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--neo4j-local", action="store_true", required=True,
                        help="allow synthetic writes and a net-zero commit on disposable pavotest")
    parser.add_argument("--neo4j-port", type=int, default=7687)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    password = os.environ.pop("PAVO_NEO4J_TEST_PASSWORD", None)
    with args.report.open("x", encoding="utf-8") as output:
        report = inspect(args.neo4j_port, password)
        json.dump(report, output, indent=2, allow_nan=False)
    print("Neo4j reference passed:", report["referencePassed"], "PavoDB Bolt: unsupported")
    return int(not report["referencePassed"])


if __name__ == "__main__":
    sys.exit(main())
