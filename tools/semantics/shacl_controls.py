"""Run synthetic SHACL report controls outside both frozen W3C suites."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import platform
import shutil
from tempfile import TemporaryDirectory

import shacl_extended as ext
from shacl_core import SH, evidence
from support import call, rdf

NS = rdf.Namespace("https://example.invalid/pavo/")
PREFIX = f"@prefix : <{NS}> .\n@prefix sh: <{SH}> .\n"


def control(key, data, path, rows, *, targets=":a", extra="", languages=False, compound=False):
    constraint, component = (("sh:uniqueLang true", "UniqueLang") if languages
                             else ("sh:nodeKind sh:Literal", "NodeKind"))
    shape = f":shape a sh:PropertyShape ; sh:targetNode {targets} ; sh:path {path} ; {constraint} ."
    # The synthetic contract preserves path topology and one row per violation.
    # The expected graph is never included in either engine's input.
    expected = f":report a sh:ValidationReport ; sh:conforms {'false' if rows else 'true'} ."
    for focus, value in rows:
        field = f" ; sh:value {value}" if value else ""
        expected += f"""
:report sh:result [ sh:focusNode {focus} ; sh:resultPath {path} ;
    sh:sourceConstraintComponent sh:{component}ConstraintComponent ;
    sh:resultSeverity sh:Violation{field} ] ."""
    return {"id": key, "complexPaths": compound, "data": PREFIX + data + "\n",
            "shapes": PREFIX + shape + "\n" + extra + "\n",
            "expected": PREFIX + expected + "\n" + extra + "\n"}


def controls():
    backward = ":b :p :a . :c :p :b ."
    inv = "_:inv sh:inversePath :p ."
    yield control("shared-operand", backward, "(_:inv _:inv)", [(":a", ":c")],
                  extra=inv, compound=True)
    yield control("copied-operands", backward, "([sh:inversePath :p] [sh:inversePath :p])",
                  [(":a", ":c")], compound=True)
    yield control("shared-across-rows", backward, "_:inv", [(":a", ":b"), (":b", ":c")],
                  targets=":a, :b", extra=inv)
    forward = ":a :p :b . :b :q :c . :c :r :d ."
    for name, path in [("flat", "(:p :q :r)"), ("left", "((:p :q) :r)"),
                       ("right", "(:p (:q :r))")]:
        yield control("sequence-" + name, forward, path, [(":a", ":d")], compound=True)
    yield control("sequence-reversed", forward, "(:r :q :p)", [], compound=True)
    for name, values, violations in [
            ("distinct", '"a"@en, "甲"@zh, "x", "y"', 0),
            ("triple", '"a"@en, "b"@en, "c"@en', 1),
            ("two-tags", '"a"@en, "b"@en, "c"@en, "甲"@zh, "乙"@zh, "x", "y"', 2)]:
        yield control("language-" + name, f":a :name {values} .", ":name",
                      [(":a", None)] * violations, languages=True)


def reference(item):
    graph = rdf.Graph().parse(data=item["expected"], format="turtle")
    return ext.reference(graph, NS.report)


def diagnostic(expected, actual):
    def without_values(report):
        graph = rdf.Graph()
        for triple in report[2]:
            if triple[1] != SH.value:
                graph.add(triple)
        return report[0], report[1], graph

    paths = ext.path_diagnostic(expected, actual)
    return {"sameExceptResultPath": paths["sameExceptResultPath"],
            "expectedNestedLists": paths["expectedNestedLists"],
            "actualNestedLists": paths["jenaNestedLists"],
            "sameExceptValue": ext.same(without_values(expected), without_values(actual)),
            "valuesPresent": sum(1 for _ in actual[2].objects(predicate=SH.value))}


def check(args, item, work):
    expected = reference(item)
    shapes, data = work / "shapes.ttl", work / "data.ttl"
    for path in (shapes, data):
        path.write_bytes(item[path.stem].encode("utf-8"))
    req = dict(op="validate", shapes=item["shapes"], data=item["data"],
               shapeBase=shapes.as_uri(), dataBase=data.as_uri())
    if item["complexPaths"]:
        req["complexPaths"] = True
    reports = {"expected": evidence(expected[0], expected[2])}
    case = {"id": item["id"], "input": item, "reports": reports}
    observed = {}
    for side in ("candidate", "jena"):
        try:
            if side == "candidate":
                reply = call(args.cli, req)
                if not reply["ok"]:
                    raise ValueError(f"{reply['stage']}: {reply['message']}")
                actual = ext.candidate_report(reply["result"])
            else:
                actual, case["jenaDiagnosticLines"] = ext.jena(args, shapes, data)
            reports[side] = evidence(actual[0], actual[2])
            case[side + "Diagnostic"] = diagnostic(expected, actual)
            case[side + "Status"] = "pass" if ext.same(expected, actual) else "difference"
            observed[side] = actual
        except Exception as exc:
            case[side + "Status"] = "error"
            case[side + "Error"] = f"{type(exc).__name__}: {exc}"[:200]
    if len(observed) != 2:
        case["status"] = "error"
    else:
        case["matchesJena"] = ext.same(observed["candidate"], observed["jena"])
        passed = case["candidateStatus"] == case["jenaStatus"] == "pass" and case["matchesJena"]
        case["status"] = "pass" if passed else "difference"
    return case


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity(args):
    jars = {jar.name: digest(jar) for jar in sorted((args.jena / "lib").glob("*"))
            if jar.suffix.lower() == ".jar"}
    if "jena-shacl-5.5.0.jar" not in jars:
        raise ValueError("need Apache Jena 5.5.0")
    return {"cliSha256": digest(args.cli), "javaSha256": digest(args.java),
            "jenaJarsSha256": jars}


def run(args):
    before = identity(args)
    cases = []
    items = list(controls())
    if len(items) != 10 or len({item["id"] for item in items}) != len(items):
        raise ValueError("incomplete or duplicate synthetic controls")
    inputs = json.dumps(items, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    with args.report.open("x", encoding="utf-8") as out:
        for item in items:
            try:
                with TemporaryDirectory(prefix="pavo-shacl-") as scratch:
                    case = check(args, item, Path(scratch).resolve())
            except Exception as exc:
                case = dict(id=item["id"], input=item, status="error",
                            error=f"{type(exc).__name__}: {exc}"[:200])
            cases.append(case)
            print(case["id"], case["status"], flush=True)
        counts = Counter(c["status"] for c in cases)
        report = dict(schema=1, suite="shacl-synthetic-v1", system=platform.system(),
                      machine=platform.machine(), python=platform.python_version(),
                      rdflib=rdf.__version__, **before, total=len(items), cases=cases, counts=counts,
                      inputsSha256=hashlib.sha256(inputs.encode("utf-8")).hexdigest())
        try:
            report["identityVerified"] = before == identity(args)
        except (OSError, ValueError) as exc:
            report.update(identityVerified=False, identityError=str(exc)[:200])
        if not report["identityVerified"] or counts["error"]:
            code = 2
        else:
            code = int(counts["pass"] != len(items))
        report["exitCode"] = code
        json.dump(report, out, ensure_ascii=False, indent=2, allow_nan=False)
        print(dict(counts), "identityVerified", report["identityVerified"])
    return code


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--jena", type=Path, required=True)
    parser.add_argument("--java", default="java")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if rdf.__version__ != "7.2.1":
        parser.error("need rdflib==7.2.1")
    rdf.NORMALIZE_LITERALS = False
    java = shutil.which(args.java)
    if not java:
        parser.error("need Java executable")
    try:
        args.cli = args.cli.resolve(strict=True)
        args.java = Path(java).resolve(strict=True)
        args.jena = args.jena.resolve(strict=True)
        return run(args)
    except (OSError, ValueError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    raise SystemExit(main())
