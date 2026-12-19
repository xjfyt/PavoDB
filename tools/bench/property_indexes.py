"""Measure opt-in property index I/O and verify a real older v2 writer."""
import argparse
import json
from pathlib import Path
import platform
import shutil
import tempfile

from bench import fingerprint, require
from workload_process import execute


def exact(actual, expected, operation):
    require(json.dumps(actual, sort_keys=True) == json.dumps(expected, sort_keys=True),
            f"{operation}: unexpected result {str(actual)[:200]}")


def check_state(invoke, path, generation, count, logical, current, indexed):
    digest = fingerprint(path)
    info, = invoke(generation + "Info", "--records", "info", path)
    expected = [{"table": "V", "field": "score", "nonNull": count, "distinct": count}]
    exact(info["propertyIndexes"], expected if indexed else [], generation)
    exact([info["logicalBytes"], info["nodes"], info["edges"]], [logical, count, 0], generation)
    if indexed:
        require(info["hasIndexes"] is True, "missing primary index")
    query = "MATCH (v:V) WHERE v.score=$score RETURN v.id AS id, v.score AS score"
    for offset, rows in ((0, [[count, current]]), (-1, [])):
        key = generation + ("Present" if offset == 0 else "Absent")
        args = ("--disk-query", path, "--params", json.dumps({"score": current + offset}),
                "-c", query)
        plan, = invoke(key + "Plan", *args, "--explain")
        exact(plan["rows"][0][0], "PropertySeek" if indexed else "NodeScan", key)
        limits = ["--query-steps", "32", "--query-bytes", "4096"] if indexed else []
        value, = invoke(key, *args, *limits)
        exact(value, {"columns": ["id", "score"], "rows": rows}, key)
    require(fingerprint(path) == digest, f"{generation}: read changed file")
    return info


def exercise(cli, baseline, root, nodes, updates):
    require(1 <= nodes <= 100_000 and 1 <= updates <= 100, "invalid nodes or updates")
    report = {"cli": fingerprint(cli), "baseline": fingerprint(baseline),
              "platform": platform.platform(), "nodes": nodes, "updates": updates}
    require(report["cli"] != report["baseline"], "supply an older v2 binary")
    seed = root / "old.pavo"
    script = ("CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64);\n"
              f"UNWIND range(1,{nodes}) AS i CREATE (:V {{id:i,score:i+1000000}});")
    metrics, _, err = execute([baseline, "--create", seed, "--atomic", "--script"],
                              root, script=script)
    require(metrics["exit"] == 0, f"seed: {err}")
    report.update(seed=metrics, seedFileBytes=seed.stat().st_size, seedSha256=fingerprint(seed))

    for mode in ("primary", "property"):
        indexed = mode == "property"
        path = root / f"{mode}.pavo"
        shutil.copyfile(seed, path)
        observations = {}
        variant = report[mode] = {"observations": observations}

        def invoke(name, *args, binary=cli):
            before = path.stat().st_size
            metric, out, diagnostic = execute([binary, *args], root)
            require(metric["exit"] == 0, f"{mode}/{name}: {diagnostic}")
            observations[name] = dict(metric, fileBytes=path.stat().st_size,
                                      growthBytes=path.stat().st_size - before)
            return [json.loads(row) for row in out.splitlines()]

        original, = invoke("oldInfo", "--records", "info", path)
        exact(original["propertyIndexes"], [], mode)
        logical = variant["logicalBytes"] = original["logicalBytes"]
        properties = ["--property", "V", "score"] if indexed else ["--clear-properties"]
        invoke("rebuild", "--indexes", "rebuild", path, *properties)
        invoke("verify", "--indexes", "verify", path)

        score = 1_000_000 + nodes
        edit = f"MATCH (v:V {{id:{nodes}}}) SET v.score="
        for i in range(updates):
            score += 1
            invoke(f"edit{i}", "--existing", path, "-c", edit + str(score))
        check_state(invoke, path, "new", nodes, logical, score, indexed)
        invoke("verifyNew", "--indexes", "verify", path)
        writes = [observations[f"edit{i}"].get("writeBytes") for i in range(updates)]
        variant["updateWriteBytes"] = None if None in writes else sum(writes)

        score += 1
        invoke("sameLengthLegacyEdit", "--existing", path, "-c", edit + str(score),
               binary=baseline)
        legacy = check_state(invoke, path, "legacy", nodes, logical, score, False)
        variant["legacyHasPrimary"] = legacy["hasIndexes"]
        invoke("rebuildAfterLegacy", "--indexes", "rebuild", path, *properties)
        invoke("verifyRebuilt", "--indexes", "verify", path)
        check_state(invoke, path, "rebuilt", nodes, logical, score, indexed)

    primary = report["primary"]["updateWriteBytes"]
    prop = report["property"]["updateWriteBytes"]
    report["writeRatio"] = prop / primary if primary and prop is not None else None
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True,
                        help="earlier v2 pavo executable without property indexes")
    parser.add_argument("--nodes", type=int, default=10_000)
    parser.add_argument("--updates", type=int, default=3)
    parser.add_argument("--temp-dir", type=Path)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="pavo-property-", dir=args.temp_dir) as work:
        data = exercise(args.cli.resolve(strict=True), args.baseline.resolve(strict=True),
                        Path(work).resolve(), args.nodes, args.updates)
    if args.report:
        with args.report.open("x", encoding="utf-8") as output:
            json.dump(data, output, indent=2)
    else:
        print(json.dumps(data, indent=2))
