"""Run a fixed SHACL Core slice, comparing W3C, PavoDB and Apache Jena."""
import logging
from pathlib import Path
import subprocess

from rdflib.compare import isomorphic
from rdflib.util import from_n3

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


def opts(parser):
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--jena", type=Path)
    mode.add_argument("--candidate-only", action="store_true")
    parser.add_argument("--java", default="java")


def references(g, report):
    conforms = g.value(report, SH.conforms, any=False)
    if conforms is None or not isinstance(conforms.toPython(), bool):
        raise ValueError("no boolean sh:conforms")
    rows = []
    for row in g.objects(report, SH.result):
        values = {k: g.value(row, SH[k], any=False) for k in FIELDS}
        if isinstance(values["resultPath"], rdf.BNode):
            values["inverse"] = True
            values["resultPath"] = g.value(values["resultPath"], SH.inversePath, any=False)
            if not values["resultPath"]:
                raise ValueError("unsupported reference path")
        rows.append(values)
    return conforms.toPython(), rows


def candidate(reply):
    rows = []
    for violation in reply["results"]:
        row = {}
        for key in FIELDS:
            value = violation[key]
            if key == "resultPath" and value:
                row["inverse"] = value["inverse"]
                value = value["predicate"]
            row[key] = from_n3(value) if value is not None else None
        rows.append(row)
    return reply["conforms"], rows


def results(rows):
    # Fresh row nodes preserve multiplicity. Blank values can be shared.
    g = rdf.Graph()
    for result in rows:
        node = rdf.BNode()
        for key in FIELDS:
            value = result[key]
            if value is None:
                if key not in ("resultPath", "value"):
                    raise ValueError("missing required " + key)
                continue
            g.add((node, SH[key], term(value)))
        if result.get("inverse"):
            g.add((node, SH.inversePath, rdf.Literal(True)))
    return g


def compare(a, b):
    return a[0] == b[0] and len(a[1]) == len(b[1]) and isomorphic(results(a[1]), results(b[1]))


def jena(args, shapes, data):
    config = Path(__file__).with_name("jena-log4j2.properties").resolve().as_uri()
    command = [args.java, "-Dlog4j.configurationFile=" + config, "-Xmx384m", "-XX:ActiveProcessorCount=2", "-Dfile.encoding=UTF-8",
               "-cp", str(args.jena / "lib" / "*"), "shacl.shacl", "validate",
               "--shapes=" + shapes.as_uri(), "--data=" + data.as_uri()]
    result = subprocess.run(command, capture_output=True, timeout=90)
    if result.returncode:
        raise RuntimeError(f"Jena exited {result.returncode}")
    g = rdf.Graph().parse(data=result.stdout, format="turtle")
    root, = g.subjects(rdf.RDF.type, SH.ValidationReport)
    return references(g, root), len(result.stderr.splitlines())


def check(args, directory, path):
    manifest = rdf.Graph().parse(path, format="turtle")
    test, = manifest.subjects(rdf.RDF.type, SHT.Validate)
    action = manifest.value(test, MF.action)
    data = fixture(directory, manifest.value(action, SHT.dataGraph))
    shapes = fixture(directory, manifest.value(action, SHT.shapesGraph))
    report = manifest.value(test, MF.result)
    expectation = references(manifest, report)
    # Many W3C files contain data, constraints, metadata and the expected
    # report in one file. Strip just the expected report from the shapes graph.
    shape_graph = rdf.Graph().parse(shapes, format="turtle")
    for root in list(shape_graph.subjects(rdf.RDF.type, SH.ValidationReport)):
        for row in list(shape_graph.objects(root, SH.result)):
            shape_graph.remove((row, None, None))
        shape_graph.remove((root, None, None))
    req = {"op": "validate", "shapes": shape_graph.serialize(format="nt"),
           "data": data.read_text(encoding="utf-8"), "dataBase": data.as_uri()}
    reply = call(args.cli, req)
    info = {"expectedResults": len(expectation[1]), "status": "fail"}
    if not reply["ok"]:
        info["diagnostic"] = reply["stage"] + ": " + reply["message"][:120]
        return info
    actual = candidate(reply["result"])
    info["actualResults"] = len(actual[1])
    info["matchesExpected"] = compare(actual, expectation)
    if not args.candidate_only:
        reference, info["jenaDiagnosticLines"] = jena(args, shapes, data)
        info["jenaResults"] = len(reference[1])
        info["matchesJena"] = compare(actual, reference)
        info["jenaMatchesExpected"] = compare(expectation, reference)
        if not info["matchesJena"]:
            # Keep a diagnostic without suppressing the failed comparison.
            def no_values(report):
                return report[0], [dict(row, value=None) for row in report[1]]
            info["sameExceptValue"] = compare(no_values(actual), no_values(reference))
            info["valuesPresent"] = {
                name: sum(row["value"] is not None for row in result[1])
                for name, result in zip(("expected", "candidate", "jena"), (expectation, actual, reference))
            }
    if info["matchesExpected"] and info.get("matchesJena", True):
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
        if count != len(tests) or not selected <= {p.stem for p in tests}:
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
    matched = sum(c.get("matchesExpected", False) for c in cases)
    independent = sum(c.get("matchesJena", False) for c in cases) if args.jena else None
    print("Selected", selected, "W3C", matched, "Jena", independent)
    return save(args, REV, cases, jena=None if args.candidate_only else "5.5.0",
                selected=selected, matchedExpected=matched, matchedJena=independent)


if __name__ == "__main__":
    raise SystemExit(main())
