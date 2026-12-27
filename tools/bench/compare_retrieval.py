"""Check one trusted in-memory CLI, or compare two distinct builds byte for byte."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import platform
import subprocess
import sys

from bench import Failure, fingerprint, require
from result_json import read_object
from workload_report import exact

TOP = (1, 5, 31, 127, 128, 129, 160, 250)
TIE = {"query": "tie", "fields": ["title"]}
VECTOR = {"vector": [1, 0]}
MIX = dict(VECTOR, query="alpha", rrfK=7)
# The third field is the number of eligible hits before topK for this fixture.
MODES = (
    ("ties", TIE, 160), ("lexical", {"query": "alpha beta"}, 128),
    ("vector", VECTOR, 147), ("threshold", dict(VECTOR, minCosine=0.5), 104),
    ("mixed", MIX, 155), ("diverse", dict(MIX, maxPerSource=1), 17),
    ("quota", dict(TIE, maxPerSource=2), 28),
    ("overrides", dict(MIX, vectors={"1": [1, 0], "7": [-1, 0]}), 155),
)
COLUMNS = {
    "search": "nodeId label score bm25 cosine snippet source",
    "context": "nodeId label seedId hops score snippet nodeIds edgeIds evidence source",
    "global": "communityId size matchCount score converged matches evidence",
}


def graph():
    yield "CREATE NODE TABLE D(id INT64 PRIMARY KEY, title STRING, text STRING, source STRING, embedding STRING)"
    yield "CREATE REL TABLE R(FROM D TO D, evidence STRING, w DOUBLE, neg DOUBLE)"
    docs = []
    for i in range(160):
        body = ("alpha beta", "alpha", "beta", "other", "alpha alpha")[i % 5]
        vec = ("[1,0]", "[0,1]", "[1,1]", "[1e308,-1e308]", "[1e-307,0]", "[-1,0]", " [2,3] ")[i % 7]
        src = "null" if i % 23 == 22 else repr("s" + str(i % 11))
        docs.append(f"{{id:{i+1},t:'{body}',s:{src},v:{repr(vec) if i % 13 else 'null'}}}")
    yield ("UNWIND [" + ",".join(docs) + "] AS d CREATE (:D "
           "{id:d.id,title:'tie',text:d.t,source:d.s,embedding:d.v})")
    for i in range(1, 161, 20):
        yield (f"MATCH (a:D {{id:{i}}}), (b:D) WHERE b.id > {i} AND b.id < {i+20} "
               f"CREATE (a)-[:R {{evidence:'group{i}',w:1.0,neg:-1.0}}]->(b)")


def successes(proc):
    extra = {"search": {}, "context": {"maxNodes": 160, "hops": 2, "maxChars": 65536},
             "global": {"perCommunity": 5, "maxEvidence": 2, "maxChars": 65536}}[proc]
    for _, mode, _ in MODES:
        for k in TOP:
            yield dict(mode, topK=k, directed=False, weight="w", **extra)


def failures():
    for value, message in [
        ("[1,0] extra", "invalid embedding JSON"), ("[false,0,1] x", "invalid embedding JSON"),
        ("[1e999,0]", "invalid embedding JSON"), ("[1,", "invalid embedding JSON"),
        ("{}", "expected 1..4096 vector components"), ("null", "expected 1..4096 vector components"),
        ("[]", "expected 1..4096 vector components"),
        ("[false]", "vector dimension mismatch"), ("[1,2,3]", "vector dimension mismatch"),
        ("[[1],2]", "non-numeric vector component"), ("[0,0]", "zero vector has no direction"),
    ]:
        yield {"vector": [1, 0], "topK": 1}, message, value
    for key in ("neg", "evidence", "missing"):
        yield {"query": "alpha", "weight": key}, "edge 161 needs finite nonnegative " + key, None


def context_paths(rows, seeds, tag):
    # Each component is a 20-node star. Between any two nodes its only simple
    # path uses the center, even if traversal goes against the stored edge.
    scores = {r[0]: r[2] for r in seeds}
    exact([[r[0], r[2], r[4]] for r in rows if r[3] == 0],
          [[r[0], r[0], r[2]] for r in seeds], tag + " seeds")
    require(len(rows) == 20 * len({(s - 1) // 20 for s in scores}), tag + " coverage")
    for node, label, seed, hops, score, _, nodes, edges, evidence, _ in rows:
        star = (node - 1) // 20
        center = 20 * star + 1
        require(label == "D" and type(seed) is int and seed in scores
                and (seed - 1) // 20 == star, tag + " seed group")
        path = [seed]
        if seed != node:
            if seed != center and node != center:
                path.append(center)
            path.append(node)
        facts = []
        for start, end in zip(path, path[1:]):
            leaf = max(start, end)
            facts.append(dict(edgeId=159 + leaf - star, label="R", source=center,
                              target=leaf, text=f"group{center}"))
        exact([hops, score, nodes, edges, evidence],
              [len(facts), scores[seed], path, [f["edgeId"] for f in facts], facts], tag + " path")


def check(proc, results, hits):
    columns = COLUMNS[proc].split()
    for i, raw in enumerate(results):
        item = read_object(raw)
        block, offset = divmod(i, len(TOP))
        mode, _, total = MODES[block]
        k = TOP[offset]
        tag = f"rag.{proc} mode {mode} topK {k}"
        rows = item["rows"]
        require(set(item) == {"rows", "columns"} and item["columns"] == columns
                and type(rows) is list and rows and all(type(r) is list and len(r) == len(columns)
                and type(r[0]) is int and 1 <= r[0] <= 160 for r in rows)
                and len({r[0] for r in rows}) == len(rows), tag + " schema or IDs")
        if proc == "search":
            require(len(rows) == min(total, k) and all(type(r[2]) is float for r in rows)
                    and rows == sorted(rows, key=lambda r: (-r[2], r[0])), tag + " ranking")
            if mode in ("ties", "quota"):
                # The first 22 exhaust 11 sources twice. Null sources stay independent.
                ids = [j + 1 for j in range(160) if mode == "ties" or j < 22 or j % 23 == 22]
                require([r[0] for r in rows] == ids[:k] and len({r[2] for r in rows}) == 1, tag + " tie")
            if mode == "diverse":
                known = [r[-1] for r in rows if r[-1] is not None]
                require(len(known) == len(set(known)), tag + " source quota")
            if offset:
                exact(hits[-1], rows[:len(hits[-1])], tag + " prefix")
            hits.append(rows)
        elif proc == "context":
            context_paths(rows, hits[i], tag)
        else:
            # Every star is a separate community. Global ranking uses all hits before topK.
            groups = {}
            for hit in hits[(block + 1) * len(TOP) - 1]:
                groups.setdefault((hit[0]-1)//20*20+1, []).append(hit[0])
            require(len(rows) == min(k, len(groups)), tag + " community count")
            for group, size, n, score, stable, matches, evidence in rows:
                require(size == 20 and stable is True and n == len(groups[group])
                        and type(score) is float and 1 <= len(evidence) <= 2, tag + " community")
                exact([m["nodeId"] for m in matches], groups[group][:5], tag + " members")


def invoke(exes, proc, options, digest, error="", bad=None):
    params = {f"q{i}": opt for i, opt in enumerate(options)}
    setup = list(graph())
    if bad is not None:
        setup.append("MATCH (d:D {id:160}) SET d.embedding=$bad")
        params["bad"] = bad
    calls = [f"CALL rag.{proc}($q{i}) RETURN *" for i in range(len(options))]
    data = ("\n".join(setup + calls) + "\n").encode()
    expected = f"pavo: line {len(setup)+1}: bind: {error}\n".encode() if error else b""
    tag = f"rag.{proc} {bad or error or 'success'}"
    reference = None
    for side, exe in exes.items():
        p = subprocess.run([exe, "--params", json.dumps(params, separators=(",", ":"))],
                           input=data, capture_output=True, timeout=30)
        actual = (p.returncode, p.stdout, p.stderr)
        if reference is not None and actual != reference:
            streams = ("exit", "stdout", "stderr")
            changed = [s for s, a, b in zip(streams, reference, actual) if a != b]
            raise Failure("fail", tag + " differs between builds: " + ", ".join(changed))
        reference = actual
        require(p.returncode == int(bool(error)) and p.stderr == expected, f"{side} {tag} exit or stderr")
    lines = p.stdout.split(b"\n")
    require(lines.pop() == b"" and len(lines) == len(setup) + (0 if error else len(options))
            and all(read_object(s) == dict(columns=[], rows=[]) for s in lines[:len(setup)]),
            tag + " setup or line count")
    for stream in (bytes([p.returncode]), p.stdout, p.stderr):
        digest.update(len(stream).to_bytes(8, "big") + stream)
    return lines[len(setup):]


def run(args, report):
    exes = {"cli": args.cli} if args.cli else {"baseline": args.baseline, "candidate": args.candidate}
    exes = {side: exe.resolve(strict=True) for side, exe in exes.items()}
    require(all(exe.is_file() for exe in exes.values()), "expected regular CLI files")
    hashes = {side: fingerprint(exe) for side, exe in exes.items()}
    report.update(cliSha256=hashes, verified=0, procedures={})
    require(len(set(hashes.values())) == len(hashes), "identical CLI bytes; use --cli for a single check")
    hits = []
    for proc in COLUMNS:
        digest = hashlib.sha256()
        queries, errors = list(successes(proc)), list(failures())
        check(proc, invoke(exes, proc, queries, digest), hits)
        for query, error, bad in errors:
            invoke(exes, proc, [query], digest, error, bad)
        report["procedures"][proc] = dict(success=len(queries), expectedErrors=len(errors),
                                          outputSha256=digest.hexdigest())
        report["verified"] += len(queries) + len(errors)
    for side, exe in exes.items():
        require(fingerprint(exe) == hashes[side], side + " executable changed during check")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for flag in ("cli", "baseline", "candidate"):
        parser.add_argument("--" + flag, type=Path)
    parser.add_argument("--report", type=Path, required=True, help="new JSON file")
    args = parser.parse_args(argv)
    if bool(args.cli) == bool(args.baseline) or bool(args.baseline) != bool(args.candidate):
        parser.error("supply --cli or both --baseline and --candidate")
    report = dict(format=1, status="FAIL", mode="single" if args.cli else "compare",
                  utc=datetime.now(timezone.utc).isoformat(), os=platform.system(),
                  arch=platform.machine(), driverSha256=fingerprint(Path(__file__)))
    try:
        with args.report.open("x", encoding="utf-8") as out:
            try:
                run(args, report)
                report["status"] = "PASS"
            except (OSError, subprocess.TimeoutExpired) as exc:
                report["error"] = type(exc).__name__
            except (Failure, ValueError, KeyError, TypeError, OverflowError) as exc:
                report["error"] = str(exc)
            json.dump(report, out, indent=2, allow_nan=False)
            out.write("\n")
    except OSError as exc:
        print("cannot write report:", exc, file=sys.stderr)
        return 1
    print(report["status"], report.get("error", report.get("verified")))
    return int(report["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
