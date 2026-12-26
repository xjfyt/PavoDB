"""Exercise strict W3C/candidate/Jena decisions with small synthetic reports."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import shacl_core as core
import shacl_extended as ext
from support import rdf


def predicate(name, inverse=False):
    return {"predicate": f"<urn:{name}>", "inverse": inverse}


def reply(path, count=1, component="MinCount"):
    rows = [{"focusNode": "<urn:focus>", "resultPath": path, "value": None,
             "sourceConstraintComponent": core.SH[component + "ConstraintComponent"].n3(),
             "resultSeverity": core.SH.Violation.n3()}
            for _ in range(count)]
    return {"conforms": False, "results": rows}


def document(path, count=1, component="MinCount", values=False):
    triples = f"""
        @prefix sh: <{core.SH}> .
        @prefix sht: <{core.SHT}> .
        @prefix mf: <{core.MF}> .
        <> a sht:Validate ; mf:action [ sht:dataGraph <> ; sht:shapesGraph <> ] ;
           mf:result <urn:report> .
        <urn:report> a sh:ValidationReport ; sh:conforms false .
    """
    for i in range(count):
        value = f' ; sh:value "v{i}"@en' if values else ""
        triples += f"""
            <urn:report> sh:result [
                sh:focusNode <urn:focus> ; sh:resultPath {path} ;
                sh:sourceConstraintComponent sh:{component}ConstraintComponent ;
                sh:resultSeverity sh:Violation{value} ] .
        """
    return triples


def reference(module, body):
    graph = rdf.Graph().parse(data=body, publicID="https://example.invalid/report", format="turtle")
    read = core.references if module is core else ext.reference
    return read(graph, rdf.URIRef("urn:report"))


class Reports(unittest.TestCase):
    def probe(self, module, expected, result, other):
        args = argparse.Namespace(cli="test", candidate_only=False)
        with TemporaryDirectory() as directory:
            case = Path(directory).resolve() / "sample.ttl"
            case.write_text(expected, encoding="utf-8")
            with patch.object(module, "call", return_value={"ok": True, "result": result}) as call, \
                    patch.object(module, "jena", return_value=(reference(module, other), 0)):
                if module is core:
                    status = core.check(args, case.parent, case)
                    self.assertNotIn("complexPaths", call.call_args.args[1])
                else:
                    status = ext.check(args, "path/path-sequence-002", case)
                    self.assertIs(call.call_args.args[1]["complexPaths"], True)
        return status

    def test_unique_lang_extra_values_are_diagnostic_only(self):
        expected = document("<urn:p>", 3, "UniqueLang")
        other = document("<urn:p>", 3, "UniqueLang", values=True)
        actual = reply(predicate("p"), 3, "UniqueLang")
        case = self.probe(core, expected, actual, other)
        self.assertEqual(case["status"], "fail")
        self.assertTrue(case["matchesExpected"])
        self.assertFalse(case["matchesJena"])
        self.assertFalse(case["jenaMatchesExpected"])
        self.assertTrue(case["sameExceptValue"])
        self.assertEqual(case["valuesPresent"], {"expected": 0, "candidate": 0, "jena": 3})
        saved = case["reports"]
        self.assertEqual(saved["expected"], saved["candidate"])
        self.assertEqual([row["value"] for row in saved["candidate"]["results"]], [None] * 3)
        self.assertEqual(sorted(row["value"] for row in saved["jena"]["results"]),
                         ['"v0"@en', '"v1"@en', '"v2"@en'])
        self.assertEqual(self.probe(core, expected, actual, expected)["status"], "pass")
        actual["results"].pop()
        short = self.probe(core, expected, actual, other)
        self.assertFalse(short["matchesExpected"])
        self.assertFalse(short["sameExceptValue"])

    def test_nested_sequence_diagnostic_never_erases_the_difference(self):
        flat = document("(<urn:p> <urn:q> <urn:r>)", 2)
        nested = document("((<urn:p> <urn:q>) <urn:r>)", 2)
        actual = reply({"sequence": [predicate(p) for p in "pqr"]}, 2)
        case = self.probe(ext, flat, actual, nested)
        self.assertTrue(case["matchesExpected"])
        self.assertFalse(case["matchesJena"])
        self.assertFalse(case["jenaMatchesExpected"])
        self.assertEqual((case["status"], case["jenaStatus"]), ("difference", "difference"))
        self.assertEqual(case["jenaPathDiagnostic"],
                         {"sameExceptResultPath": True, "expectedNestedLists": 0, "jenaNestedLists": 2})
        self.assertEqual(case["reports"]["expected"], case["reports"]["candidate"])
        self.assertEqual(len(case["reports"]["expected"]["pathTriples"]), 12)
        self.assertEqual(len(case["reports"]["jena"]["pathTriples"]), 16)
        self.assertEqual(self.probe(ext, flat, actual, flat)["status"], "pass")
        nested_reply = reply({"sequence": [{"sequence": [predicate("p"), predicate("q")]},
                                           predicate("r")]}, 2)
        changed = self.probe(ext, flat, nested_reply, nested)
        self.assertTrue(changed["matchesJena"])
        self.assertFalse(changed["matchesExpected"])
        self.assertEqual(changed["status"], "difference")

    def test_operators_direction_and_repeated_subexpressions_are_preserved(self):
        unit = {"alternativePath": [predicate("a", True), predicate("b")]}
        seq = {"sequence": [unit, unit]}
        part = "[ sh:alternativePath ( [ sh:inversePath <urn:a> ] <urn:b> ) ]"
        for op in ("zeroOrOnePath", "zeroOrMorePath", "oneOrMorePath", "inversePath"):
            with self.subTest(op=op):
                record = reply({op: seq})
                candidate = ext.candidate_report(record)
                path = f"[ sh:{op} ( {part} {part} ) ]"
                self.assertTrue(ext.same(candidate, reference(ext, document(path))))
                changed = path.replace("[ sh:inversePath <urn:a> ]", "<urn:a>", 1)
                self.assertFalse(ext.same(candidate, reference(ext, document(changed))))
                with self.assertRaises(ValueError):
                    core.candidate(record)

    def test_shared_path_identity_is_distinct_from_two_equal_operands(self):
        shared = document("(_:inv _:inv)") + "_:inv sh:inversePath <urn:p> ."
        renamed = shared.replace("_:inv", "_:other")
        separate = document("([sh:inversePath <urn:p>] [sh:inversePath <urn:p>])")
        actual = reply({"sequence": [predicate("p", True), predicate("p", True)]})
        self.assertEqual(self.probe(ext, separate, actual, separate)["status"], "pass")
        case = self.probe(ext, shared, actual, renamed)
        self.assertTrue(case["jenaMatchesExpected"])
        self.assertFalse(case["matchesExpected"])
        self.assertFalse(case["matchesJena"])
        self.assertEqual((case["status"], case["jenaStatus"]), ("difference", "pass"))
        reports = case["reports"]
        self.assertEqual(reports["expected"], reports["jena"])
        # Two list cells have four triples. Only the shared graph has a
        # single additional inverse-path triple for both list positions.
        self.assertEqual(len(reports["expected"]["pathTriples"]), 5)
        self.assertEqual(len(reports["candidate"]["pathTriples"]), 6)

    def test_ambiguous_paths_and_non_boolean_flags_fail_closed(self):
        p = predicate("p")
        for read in (core.candidate, ext.candidate_report):
            for path in [dict(p, inverse=0), dict(p, predicate="_:b"), dict(p, sequence=[p, p]),
                         {"predicate": "<urn:p>"}, "", {}]:
                with self.assertRaises(ValueError):
                    read(reply(path))
            with self.assertRaises(ValueError):
                read(dict(reply(p), conforms=0))
        for path in [{"alternativePath": []}, {"sequence": [p]}, {"plus": p},
                     {"inversePath": p, "zeroOrMorePath": p}, {"oneOrMorePath": None}]:
            with self.assertRaises(ValueError):
                ext.candidate_report(reply(path))
        deep = p
        for _ in range(15):
            deep = {"oneOrMorePath": deep}
        self.assertEqual(ext.candidate_report(reply(deep))[:2], (False, 1))
        with self.assertRaises(ValueError):
            ext.candidate_report(reply({"oneOrMorePath": deep}))
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            reference(core, document("[ sh:inversePath <urn:p> ; sh:zeroOrMorePath <urn:p> ]"))
