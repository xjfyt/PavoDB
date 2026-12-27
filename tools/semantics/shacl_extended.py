"""Probe the 51 SHACL Core cases outside the frozen 47. Only full agreement passes."""
from collections import Counter
import hashlib
import logging

from rdflib.compare import isomorphic

from rdf11 import MF, fixture
import shacl_core as core
from shacl_core import (INCLUDE, PARTS, REV, SH, SHT, candidate, check_rows, evidence,
                        opts, predicate_path, reference_rows, results)
from support import arguments, call, rdf, save


# Digest sorted IDs only, independently of candidate and Jena observations.
ID_SHA256 = "0890ebb71f3433c010719b8d201dc9826dfe7be84d43423b744c48f4f0a81d10"
REQUIRED = {
    "node/and-001", "node/and-002", "node/node-001", "node/not-001", "node/not-002",
    "node/or-001", "node/xone-001", "node/xone-duplicate",
    "property/and-001", "property/datatype-003", "property/node-001", "property/node-002",
    "property/not-001", "property/or-001", "property/property-001", "validation-reports/shared",
    "path/path-unused-001",
    "node/closed-001", "node/closed-002", "node/disjoint-001", "node/equals-001",
    "property/disjoint-001", "property/equals-001", "property/datatype-ill-formed",
    "property/lessThan-001", "property/lessThan-002", "property/lessThanOrEquals-001",
    "property/qualifiedMinCountDisjoint-001", "property/qualifiedValueShape-001",
    "property/qualifiedValueShapesDisjoint-001", "node/qualified-001",
    "path/path-alternative-001", "path/path-complex-001", "path/path-complex-002",
    "path/path-oneOrMore-001", "path/path-sequence-001", "path/path-sequence-002",
    "path/path-sequence-duplicate-001", "path/path-strange-001", "path/path-strange-002",
    "path/path-zeroOrMore-001", "path/path-zeroOrOne-001",
    "node/minInclusive-002", "node/minInclusive-003", "property/or-datatypes-001",
    "node/pattern-001", "node/pattern-002", "property/pattern-001", "property/pattern-002",
    "complex/personexample",
}
UNSUPPORTED = (
    "unsupported SHACL predicate <", "unsupported SHACL property path",
    "range bound must be integer, decimal or dateTime", "unsupported sh:datatype",
    "incompatible node and property shape parameters",
)


def fixed_ids(keys):
    names = sorted(keys)
    digest = hashlib.sha256("\n".join(names).encode()).hexdigest()
    return len(names) == 51 and digest == ID_SHA256


def inventory(checkout):
    root = checkout / "data-shapes-test-suite" / "tests" / "core"
    paths = {}
    for section, count in PARTS.items():
        directory = root / section
        graph = rdf.Graph().parse(directory / "manifest.ttl", format="turtle")
        files = [fixture(directory, uri) for uri in graph.objects(predicate=MF.include)]
        pinned = INCLUDE.get(section, set())
        names = {p.stem for p in files}
        if len(files) != count or count != len(names) or not pinned <= names:
            raise ValueError("fixed manifest changed: " + section)
        for path in files:
            if path.stem not in pinned:
                paths[f"{section}/{path.stem}"] = path
    if sum(map(len, INCLUDE.values())) != 47 or not fixed_ids(paths):
        raise ValueError("extended SHACL Core case list changed")
    return sorted(paths.items())


def report_graph(conforms, rows, source=None):
    check_rows(conforms, rows)
    return conforms, len(rows), results(rows, source)


def reference(graph, root):
    return report_graph(*reference_rows(graph, root), graph)


def expression(graph, path, depth=1):
    """Rebuild the RDF tree exactly. Do not flatten, reorder or intern lists."""
    if depth > 16 or not isinstance(path, dict):
        raise ValueError("invalid or overlong path")
    if "predicate" in path:
        predicate, inverse = predicate_path(path)
        if not inverse:
            return predicate
        if depth >= 16:
            raise ValueError("overlong inverse path")
        operator, child = SH.inversePath, predicate
    elif len(path) == 1:
        name, value = next(iter(path.items()))
        if name in ("sequence", "alternativePath"):
            if not isinstance(value, list) or len(value) < 2:
                raise ValueError("path requires a list of at least two expressions")
            child = rdf.RDF.nil
            for part in reversed(value):
                cell = rdf.BNode()
                graph.add((cell, rdf.RDF.first, expression(graph, part, depth + 1)))
                graph.add((cell, rdf.RDF.rest, child))
                child = cell
            if name == "sequence":
                return child
            operator = SH.alternativePath
        elif name in ("inversePath", "oneOrMorePath", "zeroOrOnePath", "zeroOrMorePath"):
            operator, child = SH[name], expression(graph, value, depth + 1)
        else:
            raise ValueError("unknown path operator")
    else:
        raise ValueError("ambiguous path expression")
    node = rdf.BNode()
    graph.add((node, operator, child))
    return node


def candidate_report(reply):
    expressions = rdf.Graph()
    conforms, rows = candidate(reply, lambda value: (expression(expressions, value), False))
    return report_graph(conforms, rows, expressions)


def same(a, b):
    return a[:2] == b[:2] and isomorphic(a[2], b[2])


def path_diagnostic(expected, other):
    # A flattened sequence and a nested sequence must still compare unequal.
    # Count list-valued entries to explain structural differences in the report.
    def without_paths(report):
        out = rdf.Graph()
        for node in report[2].subjects(SH.focusNode):
            for pred, value in report[2].predicate_objects(node):
                if pred != SH.resultPath:
                    out.add((node, pred, value))
        return report[0], report[1], out

    def nested(graph):
        return sum((value, rdf.RDF.first, None) in graph
                   for value in graph.objects(predicate=rdf.RDF.first))

    return {"sameExceptResultPath": same(without_paths(expected), without_paths(other)),
            "expectedNestedLists": nested(expected[2]), "jenaNestedLists": nested(other[2])}


def sample(path):
    shapes, data, request, expected = core.sample(path.parent, path, reference)
    request["complexPaths"] = True
    return shapes, data, request, expected


def jena(args, shapes, data):
    return core.jena(args, shapes, data, reference)


def check(args, key, path):
    shapes, data, request, expected = sample(path)
    reports = {"expected": evidence(expected[0], expected[2])}
    info = {"id": key, "expectedConforms": expected[0], "expectedResults": expected[1],
            "status": "error", "jenaStatus": "not-run", "reports": reports}
    actual = None
    try:
        reply = call(args.cli, request)
        if type(reply["ok"]) is not bool:
            raise ValueError("invalid candidate status")
        if reply["ok"]:
            actual = candidate_report(reply["result"])
            reports["candidate"] = evidence(actual[0], actual[2])
            info.update(actualConforms=actual[0], actualResults=actual[1],
                        matchesExpected=same(actual, expected))
            info["status"] = "pass" if info["matchesExpected"] else "difference"
        else:
            if (key not in REQUIRED and reply["stage"] == "knowledge"
                    and reply["message"].startswith(UNSUPPORTED)):
                info["status"] = "unsupported"
            info["diagnostic"] = reply["stage"] + ": " + reply["message"][:180]
    except Exception as exc:
        info.update(error=type(exc).__name__, diagnostic=str(exc)[:180])
    # A candidate rejection is not a reason to drop the independent comparison.
    if not args.candidate_only:
        try:
            other, info["jenaDiagnosticLines"] = jena(args, shapes, data)
            reports["jena"] = evidence(other[0], other[2])
            info.update(jenaConforms=other[0], jenaResults=other[1],
                        jenaMatchesExpected=same(other, expected))
            info["jenaStatus"] = "pass" if info["jenaMatchesExpected"] else "difference"
            if not info["jenaMatchesExpected"]:
                info["jenaPathDiagnostic"] = path_diagnostic(expected, other)
            if actual is not None:
                info["matchesJena"] = same(actual, other)
                if not info["matchesJena"]:
                    info["status"] = "difference"
        except Exception as exc:
            info.update(jenaStatus="error", jenaError=type(exc).__name__, jenaDiagnostic=str(exc)[:180])
            if actual is not None:
                info["status"] = "error"
    return info


def outcome(cases, candidate_only):
    if not fixed_ids(c["id"] for c in cases):
        return 1
    for case in cases:
        if candidate_only:
            if case["jenaStatus"] != "not-run":
                return 1
        elif case["jenaStatus"] != "pass" or case.get("jenaMatchesExpected") is not True:
            return 1
        if case["status"] == "unsupported" and case["id"] not in REQUIRED:
            continue
        if case["status"] != "pass" or case.get("matchesExpected") is not True:
            return 1
        if not candidate_only and case.get("matchesJena") is not True:
            return 1
    return 2 if any(c["status"] == "unsupported" for c in cases) else 0


def main():
    args = arguments(REV, opts)
    logging.getLogger("rdflib").setLevel(logging.ERROR)
    if args.jena and not (args.jena / "lib" / "jena-shacl-5.5.0.jar").is_file():
        raise ValueError("need Apache Jena 5.5.0")
    cases = []
    for key, path in inventory(args.checkout):
        try:
            item = check(args, key, path)
        except Exception as exc:
            item = dict(id=key, status="error", error=type(exc).__name__,
                        diagnostic=str(exc)[:180], jenaStatus="not-run")
        print(key, item["status"], item["jenaStatus"], flush=True)
        cases.append(item)
    totals = dict(Counter(c["jenaStatus"] for c in cases))
    exit_code = outcome(cases, args.candidate_only)
    save(args, REV, cases, suite="shacl-core-extended-v1", frozenExcluded=47, selected=51,
         idsSha256=ID_SHA256,
         jena=None if args.candidate_only else "5.5.0", jenaCounts=totals, exitCode=exit_code,
         matchedExpected=sum(c.get("matchesExpected", False) for c in cases),
         matchedJena=None if args.candidate_only else sum(c.get("matchesJena", False) for c in cases))
    print("Jena vs W3C", totals)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
