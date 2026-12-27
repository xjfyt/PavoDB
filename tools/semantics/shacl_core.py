"""Run a fixed SHACL Core slice, comparing W3C, PavoDB and Apache Jena."""
import logging
from pathlib import Path
import re
import subprocess

from rdflib.compare import isomorphic, to_canonical_graph
from rdflib.plugins.parsers.ntriples import unquote
from rdflib.plugins.sparql.parser import PN_CHARS_U_re, PN_CHARS_re

from rdf11 import MF, fixture, term
from support import arguments, call, rdf, save

REV = "41980211ea54266a7d882ecd82844e99ba3d8bc4"
SH = rdf.Namespace("http://www.w3.org/ns/shacl#")
SHT = rdf.Namespace("http://www.w3.org/ns/shacl-test#")
PARTS = {"complex": 2, "misc": 5, "node": 32, "path": 13, "property": 38,
         "targets": 7, "validation-reports": 1}
COMMON = {"class-001", "datatype-001", "datatype-002", "hasValue-001", "in-001",
          "languageIn-001", "maxExclusive-001", "maxInclusive-001", "maxLength-001",
          "minExclusive-001", "minLength-001", "nodeKind-001"}
INCLUDE = {
    "misc": {"deactivated-001", "deactivated-002", "message-001", "severity-001", "severity-002"},
    "node": COMMON | {"class-002", "class-003", "minInclusive-001"},
    "property": COMMON | {"maxCount-001", "maxCount-002", "minCount-001", "minCount-002",
                          "minExclusive-002", "uniqueLang-001", "uniqueLang-002"},
    "targets": {"multipleTargets-001", "targetClass-001", "targetClassImplicit-001",
                "targetNode-001", "targetObjectsOf-001", "targetSubjectsOf-001", "targetSubjectsOf-002"},
    "path": {"path-inverse-001"},
}
FIELDS = ("focusNode", "resultPath", "sourceConstraintComponent", "value", "resultSeverity")

# The CLI emits one N-Triples term per field. from_n3 accepts bare names
# as blank nodes, expands prefixes and silently drops trailing literal text.
BLANK = re.compile(rf"_:[0-9:{PN_CHARS_U_re}](?:[.:{PN_CHARS_re}]*[:{PN_CHARS_re}])?")
IRI = re.compile(r'[a-zA-Z][a-zA-Z0-9+.-]*:[^\x00-\x20<>"{}|^\\\x60]*')
LITERAL = re.compile(r'''"((?:[^"\\\r\n]|\\["'\\bfnrt]|\\u[0-9a-fA-F]{4}|\\U[0-9a-fA-F]{8})*)"'''
                     r'(?:@([a-zA-Z]+(?:-[a-zA-Z0-9]+)*)|\^\^<([^<>]*)>)?')


def opts(parser):
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--jena", type=Path)
    mode.add_argument("--candidate-only", action="store_true")
    parser.add_argument("--java", default="java")


def check_rows(conforms, rows):
    if type(conforms) is not bool or conforms != (not rows):
        raise ValueError("sh:conforms disagrees with the complete result list")
    for row in rows:
        for key in ("focusNode", "sourceConstraintComponent", "resultSeverity"):
            if row[key] is None:
                raise ValueError("missing required " + key)
        for key in ("sourceConstraintComponent", "resultSeverity"):
            if not isinstance(row[key], rdf.URIRef):
                raise ValueError(key + " must be an IRI")
        if row["resultPath"] is not None and not isinstance(row["resultPath"], (rdf.URIRef, rdf.BNode)):
            raise ValueError("invalid result path")
    return conforms, rows


def reference_rows(g, report):
    if report is None:
        raise ValueError("missing reference report")
    flag = g.value(report, SH.conforms, any=False)
    if (not isinstance(flag, rdf.Literal) or flag.datatype != rdf.XSD.boolean
            or str(flag) not in ("true", "false", "0", "1")):
        raise ValueError("no boolean sh:conforms")
    rows = [{k: g.value(row, SH[k], any=False) for k in FIELDS}
            for row in g.objects(report, SH.result)]
    return check_rows(str(flag) in ("true", "1"), rows)


def references(g, report):
    conforms, rows = reference_rows(g, report)
    for values in rows:
        if isinstance(values["resultPath"], rdf.BNode):
            if len(list(g.predicate_objects(values["resultPath"]))) != 1:
                raise ValueError("ambiguous reference path")
            values["inverse"] = True
            values["inverseNode"] = values["resultPath"]
            values["resultPath"] = g.value(values["resultPath"], SH.inversePath, any=False)
            if not isinstance(values["resultPath"], rdf.URIRef):
                raise ValueError("unsupported reference path")
    return conforms, rows


def candidate_iri(raw):
    if not IRI.fullmatch(raw):
        raise ValueError("invalid candidate IRI")
    return rdf.URIRef(raw)


def candidate_term(value):
    if not isinstance(value, str):
        raise ValueError("invalid candidate term")
    if value.startswith("<") and value.endswith(">"):
        return candidate_iri(value[1:-1])
    if BLANK.fullmatch(value):
        return rdf.BNode(value[2:])
    if match := LITERAL.fullmatch(value):
        text, language, datatype = match.groups()
        return rdf.Literal(unquote(text), lang=language, normalize=False,
                           datatype=candidate_iri(datatype) if datatype is not None else None)
    raise ValueError("invalid candidate term")


def predicate_path(path):
    if (not isinstance(path, dict) or set(path) != {"predicate", "inverse"}
            or type(path["inverse"]) is not bool or not isinstance(path["predicate"], str)):
        raise ValueError("malformed predicate path")
    predicate = candidate_term(path["predicate"])
    if not isinstance(predicate, rdf.URIRef):
        raise ValueError("predicate must be an IRI")
    return predicate, path["inverse"]


def candidate(reply, read_path=predicate_path):
    if type(reply["conforms"]) is not bool or not isinstance(reply["results"], list):
        raise ValueError("invalid candidate report")
    rows = []
    for violation in reply["results"]:
        row = {}
        for key in FIELDS:
            value = violation[key]
            if key == "resultPath" and value is not None:
                row[key], row["inverse"] = read_path(value)
            else:
                row[key] = candidate_term(value) if value is not None else None
        rows.append(row)
    return check_rows(reply["conforms"], rows)


def results(rows, source=None):
    # Fresh row nodes preserve multiplicity. Blank values and paths may
    # be shared. A tree-only candidate creates a fresh node per occurrence.
    g = rdf.Graph()
    pending, copied = [], set()
    for result in rows:
        node = rdf.BNode()
        for key in FIELDS:
            value = result[key]
            if value is None:
                continue
            if key == "resultPath":
                if result.get("inverse"):
                    path = result.get("inverseNode")
                    if path is None:
                        path = rdf.BNode()
                    g.add((path, SH.inversePath, value))
                    value = path
                elif isinstance(value, rdf.BNode):
                    pending.append(value)
            g.add((node, SH[key], term(value)))
    # Copy the complete expressions without flattening or interning lists.
    while pending:
        path = pending.pop()
        if path in copied:
            continue
        copied.add(path)
        if source is None or not any(source.predicate_objects(path)):
            raise ValueError("unresolved blank result path")
        for predicate, obj in source.predicate_objects(path):
            g.add((path, predicate, term(obj)))
            if isinstance(obj, rdf.BNode):
                pending.append(obj)
    return g


def compare(a, b):
    check_rows(*a)
    check_rows(*b)
    return (a[0] == b[0] and len(a[1]) == len(b[1])
            and isomorphic(results(a[1]), results(b[1])))


def evidence(conforms, graph, simple=False):
    """Keep the compared fields only. Blank labels are local to one report."""
    graph = to_canonical_graph(graph)
    subjects = set(graph.subjects(SH.focusNode))
    rows = []
    for node in sorted(subjects):
        row = {}
        for key in FIELDS:
            value = graph.value(node, SH[key], any=False)
            row[key] = None if value is None else value.n3()
        path = graph.value(node, SH.resultPath, any=False)
        if simple and isinstance(path, rdf.BNode):
            # Preserve the frozen group's predicate and direction fields.
            row["inverse"] = True
            row["inverseNode"] = path.n3()
            row["resultPath"] = graph.value(path, SH.inversePath, any=False).n3()
        rows.append(row)
    paths = sorted([s.n3(), p.n3(), o.n3()] for s, p, o in graph if s not in subjects)
    return {"conforms": conforms, "results": rows, "pathTriples": paths}


def simple_evidence(report):
    return evidence(report[0], results(report[1]), simple=True)


def jena(args, shapes, data, read_report=references):
    config = Path(__file__).with_name("jena-log4j2.properties").resolve().as_uri()
    command = [args.java, "-Dlog4j.configurationFile=" + config, "-Xmx384m", "-XX:ActiveProcessorCount=2", "-Dfile.encoding=UTF-8",
               "-cp", str(args.jena / "lib" / "*"), "shacl.shacl", "validate",
               "--shapes=" + shapes.as_uri(), "--data=" + data.as_uri()]
    result = subprocess.run(command, capture_output=True, timeout=90)
    if result.returncode:
        raise RuntimeError(f"Jena exited {result.returncode}")
    g = rdf.Graph().parse(data=result.stdout, format="turtle")
    root, = g.subjects(rdf.RDF.type, SH.ValidationReport)
    return read_report(g, root), len(result.stderr.splitlines())


def sample(directory, path, read_report):
    manifest = rdf.Graph().parse(path, format="turtle")
    test, = manifest.subjects(rdf.RDF.type, SHT.Validate)
    action = manifest.value(test, MF.action, any=False)
    if action is None:
        raise ValueError("missing test action")
    data = fixture(directory, manifest.value(action, SHT.dataGraph, any=False))
    shapes = fixture(directory, manifest.value(action, SHT.shapesGraph, any=False))
    report = manifest.value(test, MF.result, any=False)
    expectation = read_report(manifest, report)
    # Many W3C files contain data, constraints, metadata and the expected
    # report in one file. Strip just the expected report from the shapes graph.
    if shapes == path:
        for row in list(manifest.objects(report, SH.result)):
            manifest.remove((row, None, None))
        manifest.remove((report, None, None))
        shape_text = manifest.serialize(format="nt")
    else:
        shape_text = shapes.read_text(encoding="utf-8")
    req = {"op": "validate", "shapes": shape_text, "shapeBase": shapes.as_uri(),
           "data": data.read_text(encoding="utf-8"), "dataBase": data.as_uri()}
    return shapes, data, req, expectation


def check(args, directory, path):
    shapes, data, req, expectation = sample(directory, path, references)
    reports = {"expected": simple_evidence(expectation)}
    info = {"expectedResults": len(expectation[1]), "status": "fail", "reports": reports}
    actual = None
    try:
        reply = call(args.cli, req)
        if type(reply["ok"]) is not bool:
            raise ValueError("invalid candidate status")
        if reply["ok"]:
            actual = candidate(reply["result"])
            reports["candidate"] = simple_evidence(actual)
            info["actualResults"] = len(actual[1])
            info["matchesExpected"] = compare(actual, expectation)
        else:
            info["diagnostic"] = reply["stage"] + ": " + reply["message"][:120]
    except Exception as exc:
        info.update(error=type(exc).__name__, diagnostic=str(exc)[:150])
    # Neither engine can erase the independent observation from the other.
    if not args.candidate_only:
        try:
            reference, info["jenaDiagnosticLines"] = jena(args, shapes, data)
            reports["jena"] = simple_evidence(reference)
            info["jenaResults"] = len(reference[1])
            info["jenaMatchesExpected"] = compare(expectation, reference)
            if actual is not None:
                info["matchesJena"] = compare(actual, reference)
        except Exception as exc:
            info.update(jenaError=type(exc).__name__, jenaDiagnostic=str(exc)[:150])
        if info.get("matchesJena") is False:
            # Keep a diagnostic without suppressing the failed comparison.
            def no_values(report):
                return report[0], [dict(row, value=None) for row in report[1]]
            info["sameExceptValue"] = compare(no_values(actual), no_values(reference))
            info["valuesPresent"] = {
                name: sum(row["value"] is not None for row in result[1])
                for name, result in zip(("expected", "candidate", "jena"), (expectation, actual, reference))
            }
    if info.get("matchesExpected") and (
            args.candidate_only or (info.get("matchesJena") and info.get("jenaMatchesExpected"))):
        info["status"] = "pass"
    return info


def main():
    args = arguments(REV, opts)
    logging.getLogger("rdflib").setLevel(logging.ERROR)
    if args.jena and not (args.jena / "lib" / "jena-shacl-5.5.0.jar").is_file():
        raise ValueError("need Apache Jena 5.5.0")
    root = args.checkout / "data-shapes-test-suite" / "tests" / "core"
    cases = []
    for section, count in PARTS.items():
        directory = root / section
        m = rdf.Graph().parse(directory / "manifest.ttl", format="turtle")
        tests = sorted(fixture(directory, uri) for uri in m.objects(predicate=MF.include))
        selected = INCLUDE.get(section, set())
        names = {p.stem for p in tests}
        if count != len(tests) or count != len(names) or not selected <= names:
            raise ValueError("fixed manifest changed: " + section)
        for p in tests:
            case = {"id": f"{section}/{p.stem}"}
            if p.stem not in selected:
                case.update(status="skip", reason="outside frozen Core subset", group=p.stem.split("-")[0])
            else:
                try:
                    case.update(check(args, directory, p))
                except Exception as e:
                    case.update(status="fail", error=type(e).__name__, diagnostic=str(e)[:150])
                print(case["id"], case["status"], flush=True)
            cases.append(case)
    selected = sum(map(len, INCLUDE.values()))
    if selected != 47 or sum(c["status"] != "skip" for c in cases) != selected:
        raise ValueError("frozen SHACL Core case list changed")
    matched = sum(c.get("matchesExpected", False) for c in cases)
    independent = sum(c.get("matchesJena", False) for c in cases) if args.jena else None
    print("Selected", selected, "W3C", matched, "Jena", independent)
    return save(args, REV, cases, jena=None if args.candidate_only else "5.5.0",
                selected=selected, matchedExpected=matched, matchedJena=independent)


if __name__ == "__main__":
    raise SystemExit(main())
