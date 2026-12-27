"""Exercise strict W3C/candidate/Jena decisions with small synthetic reports."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import shacl_core as core
import shacl_extended as ext
from support import call, rdf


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
    def test_malformed_json_never_becomes_a_conforming_report(self):
        with patch("support.subprocess.run") as run:
            run.return_value.returncode = 0
            for raw in [
                br'{"ok":false,"\u006fk":true}',
                br'{"ok":1,"result":{"conforms":true}}',
                br'{"ok":true,"result":{"conforms":false,"\u0063onforms":true}}',
                br'{"ok":true,"result":{"results":[{"predicate":1,"predicate":2}]}}',
                br'{"ok":true,"value":NaN}',
                br'{"ok":true,"value":1e400}',
            ]:
                run.return_value.stdout = raw
                with self.assertRaises(ValueError):
                    call("test", {})
            with TemporaryDirectory() as directory:
                sample = Path(directory).resolve() / "sample.ttl"
                expected = document("<urn:p>")
                sample.write_text(expected, encoding="utf-8")
                run.return_value.stdout = br'{"ok":true,"result":{"results":[],"results":[]}}'
                args = argparse.Namespace(cli="test", candidate_only=False)
                with patch.object(core, "jena", return_value=(reference(core, expected), 0)):
                    case = core.check(args, sample.parent, sample)
                self.assertEqual(case["status"], "fail")
                self.assertIn("duplicate", case["diagnostic"])
                self.assertTrue(case["jenaMatchesExpected"])
                self.assertNotIn("candidate", case["reports"])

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

    def test_inverse_path_identity_is_preserved_across_result_rows(self):
        shared = document("_:path", 2) + "_:path sh:inversePath <urn:p> ."
        renamed = shared.replace("_:path", "_:alias")
        separate = document("[sh:inversePath <urn:p>]", 2)
        actual = reply(predicate("p", True), 2)
        for module in (core, ext):
            with self.subTest(module=module.__name__):
                self.assertEqual(self.probe(module, separate, actual, separate)["status"], "pass")
                case = self.probe(module, shared, actual, renamed)
                self.assertTrue(case["jenaMatchesExpected"])
                self.assertFalse(case["matchesExpected"])
                self.assertFalse(case["matchesJena"])
                self.assertEqual(case["status"], "fail" if module is core else "difference")
                reports = case["reports"]
                self.assertEqual(reports["expected"], reports["jena"])
                for name, count in (("expected", 1), ("candidate", 2)):
                    paths = reports[name]["pathTriples"]
                    self.assertEqual(len(paths), count)
                    field = "inverseNode" if module is core else "resultPath"
                    self.assertEqual({p[0] for p in paths}, {r[field] for r in reports[name]["results"]})
                    if module is core:
                        for row in reports[name]["results"]:
                            self.assertTrue(row["inverse"])
                            self.assertEqual(row["resultPath"], "<urn:p>")

    def test_candidate_terms_require_one_complete_wire_term(self):
        for read in (core.candidate, ext.candidate_report):
            for key, value in (("focusNode", "unlabelled"), ("focusNode", "_:a more"),
                               ("focusNode", "_:"), ("value", '"x" trailing'),
                               ("value", '"x"^^<relative>'), ("value", "001"),
                               ("value", r'"bad\q"'), ("sourceConstraintComponent", "_:b"),
                               ("resultSeverity", '"warn"'), ("resultPath", predicate("p> <urn:q"))):
                record = reply(predicate("p"))
                record["results"][0][key] = value
                with self.subTest(read=read.__name__, key=key, value=value):
                    with self.assertRaises(ValueError):
                        read(record)
            for record in (dict(reply(None), conforms=True), reply(None, 0)):
                with self.assertRaisesRegex(ValueError, "conforms"):
                    read(record)
        valid = reply(predicate("p"), 2)
        valid["results"][0].update(focusNode="_:节点", value=r'"a\n\"b"@EN')
        valid["results"][1].update(focusNode="_:节点", value='"001"^^<' + str(rdf.XSD.integer) + '>')
        _, rows = core.candidate(valid)
        self.assertEqual(rows[0]["focusNode"], rows[1]["focusNode"])
        self.assertEqual(str(rows[0]["value"]), 'a\n"b')
        self.assertEqual(str(rows[1]["value"]), "001")

    def test_reference_requires_consistent_flag_and_iri_fields(self):
        body = document("<urn:p>")
        for module in (core, ext):
            for changed in (body.replace("false", "true"), body.replace("false", '"false"'),
                            body.replace("sh:Violation", "_:warn"), body.replace("<urn:p>", '"p"')):
                with self.assertRaises(ValueError):
                    reference(module, changed)
        with self.assertRaisesRegex(ValueError, "missing reference report"):
            core.references(rdf.Graph(), None)

    def test_core_keeps_each_engine_observation_on_other_engine_failure(self):
        args = argparse.Namespace(cli="test", candidate_only=False)
        expected = reference(core, document("<urn:p>"))
        other = reference(core, document("<urn:q>"))
        with patch.object(core, "sample", return_value=("s", "d", {}, expected)):
            for bad in ({"ok": False, "stage": "knowledge", "message": "unsupported"},
                        {"ok": True, "result": reply(None, 0)}):
                with patch.object(core, "call", return_value=bad), \
                        patch.object(core, "jena", return_value=(other, 0)) as called:
                    case = core.check(args, None, None)
                called.assert_called_once_with(args, "s", "d")
                self.assertEqual(case["status"], "fail")
                self.assertFalse(case["jenaMatchesExpected"])
                self.assertEqual(set(case["reports"]), {"expected", "jena"})
                self.assertNotIn("matchesJena", case)
            with patch.object(core, "call", return_value={"ok": True, "result": reply(predicate("p"))}), \
                    patch.object(core, "jena", side_effect=RuntimeError("failed")):
                case = core.check(args, None, None)
            self.assertEqual(case["status"], "fail")
            self.assertTrue(case["matchesExpected"])
            self.assertEqual(case["jenaError"], "RuntimeError")
            self.assertEqual(set(case["reports"]), {"expected", "candidate"})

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
