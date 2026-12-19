"""Exercise rollback after acknowledged writes. Only creates synthetic private data."""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time

from bench import Failure, fingerprint, require
import portable as graph

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "semantics"))
import portable_book as journal

MARKER = "cutover-1"


def copy_graph(cli, source, directory):
    """Open a new target with the CLI. Never get a source path from the operator."""
    result = subprocess.run([cli, *graph.CAP, "--copy", source, directory],
                            capture_output=True, timeout=graph.TIMEOUT)
    file = directory / "graph.pavo"
    require(result.returncode == 0 and file.is_file() and not file.is_symlink(),
            "CLI did not create a verified copy")
    info, = graph.invoke(cli, "--records", "info", file)
    graph.exact(info["propertyIndexes"], [], "copy should only include base indexes")
    return file


def graph_drill(cli, root):
    source = root / "切换前.pavo"
    active = root / "切换后.pavo"
    old = graph.create(cli, source)["sha256"]
    # mark() writes one atomic batch to a new file and verifies its acknowledgment.
    current = graph.mark(cli, source, old, active, MARKER)
    start = time.perf_counter_ns()
    # The retained source has no post-cutover marker. Replaying MARK is safe only
    # in a fresh copy with this exact predecessor, never on an uncertain target.
    graph.assert_digest(source, old)
    restored = copy_graph(cli, source, root / "回退")
    graph.invoke(cli, "--existing", restored, "--script", "--atomic", *graph.params(MARKER),
                 script=graph.MARK)
    graph.invoke(cli, "--indexes", "rebuild", restored,
                 "--property", "V", "title", "--property", "V", "score")
    evidence = graph.verify(cli, restored, graph.digest(restored), MARKER)
    for field in ("nodes", "edges", "logicalBytes", "plans", "diskChecks", "marker"):
        graph.exact(evidence[field], current[field], "replayed " + field)
    graph.assert_digest(source, old)
    graph.assert_digest(active, current["sha256"])
    return dict(elapsedNs=time.perf_counter_ns() - start, acknowledged=1, replayed=1,
                before=old, active=current["sha256"], recovered=evidence)


def catch_up(target, changes, head):
    """Validate a partial tail before publishing the new location to readers."""
    for event in changes:
        require(target.call("replay", change=event)["written"] is True, "missing write")
        require(target.call("replay", change=event)["written"] is False, "duplicate applied")
    require(target.call("head")["head"] == head, "incomplete recovery or divergent source")


def journal_drill(cli, root):
    original = journal.seed(cli, root)
    source = journal.advance(original, root)
    head = source.verify(5)
    cursor = original.head(2)
    old, latest = journal.sha(original.file), journal.sha(source.file)
    start = time.perf_counter_ns()
    target = original.copy(root / "恢复")
    # A lost external cursor cannot authorize reads on an obsolete replica.
    checkpoint = target.call("head")["head"]
    require(checkpoint == cursor, "backup did not retain the checkpoint")
    query = dict(view=journal.EDITOR, request=dict(query="Gamma", topK=2), required=head)
    target.call("search", **query, reject="stale")
    changes = source.call("changes", after=checkpoint, limit=3)
    require(len(changes) == 3, "expected correction, access change and withdrawal")
    catch_up(target, changes, head)
    require(target.verify(5) == head, "current or historical view differs")
    index = dict(directory=str(root / "新索引"), rules=journal.RULES)
    target.call("index", view=journal.EDITOR, **index)
    hits = target.call("search", **query, **index)["hits"]
    require(len(hits) == 1 and hits[0]["origin"] == journal.A and hits[0]["revision"] == 2,
            "restored index did not find the corrected source")
    require(old == journal.sha(original.file) and latest == journal.sha(source.file),
            "recovery changed a source file")
    return dict(elapsedNs=time.perf_counter_ns() - start, acknowledged=3, replayed=3,
                deduplicated=3, before=cursor, recovered=head, rebuiltHits=len(hits))


def run(exercises, rounds, target_seconds):
    samples = []
    for iteration in range(1, rounds + 1):
        for name, exercise, cli in exercises:
            sample = dict(name=name, iteration=iteration, status="fail")
            samples.append(sample)
            try:
                with tempfile.TemporaryDirectory(prefix="pavo-drill-") as d:
                    result = exercise(cli, Path(d).resolve())
                    require(result["replayed"] == result["acknowledged"], "missing changes")
                    sample.update(result, withinTarget=result["elapsedNs"] <= target_seconds * 10**9)
                sample["status"] = "pass"
            except (Failure, OSError, ValueError, subprocess.SubprocessError, KeyError, TypeError) as e:
                sample["error"] = str(e)[:240]
    failed = sum(item["status"] != "pass" for item in samples)
    late = sum(item.get("withinTarget") is False for item in samples)
    return dict(samples=samples, failed=failed, overTarget=late,
                status="fail" if failed else "late" if late else "pass")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--target-seconds", type=int, default=60)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args(argv)
    if not 1 <= args.rounds <= 12 or not 1 <= args.target_seconds <= 3600:
        parser.error("use 1..12 rounds and a target of 1..3600 seconds")
    if os.path.lexists(args.report) or not args.report.parent.is_dir():
        parser.error("report must be a new path under an existing directory")
    suffix = ".exe" if os.name == "nt" else ""
    directory = args.bin_dir.resolve()
    exercises = [("graph", graph_drill, directory / ("pavo" + suffix)),
                 ("journal", journal_drill, directory / ("pavo-knowledge" + suffix))]
    if not all(p.is_file() and os.access(p, os.X_OK) for _, _, p in exercises):
        parser.error("need pavo and pavo-knowledge binaries")
    report = dict(format=1, started=datetime.now(timezone.utc).isoformat(),
                  platform=platform.platform(), python=platform.python_version(),
                  binarySha256={p.name: fingerprint(p) for _, _, p in exercises},
                  rounds=args.rounds, targetSeconds=args.target_seconds)
    report.update(run(exercises, args.rounds, args.target_seconds))
    report["finished"] = datetime.now(timezone.utc).isoformat()
    report["sameBinaries"] = all(fingerprint(p) == report["binarySha256"][p.name]
                                 for _, _, p in exercises)
    if not report["sameBinaries"]:
        report["status"] = "fail"
    with args.report.open("x", encoding="utf-8") as dest:
        print(json.dumps(report, indent=2, ensure_ascii=False), file=dest)
    print(report["status"], "failed", report["failed"], "over target", report["overTarget"])
    return {"pass": 0, "fail": 1, "late": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
