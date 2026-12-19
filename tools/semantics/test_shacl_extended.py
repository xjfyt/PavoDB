"""Regression checks for the separate SHACL Core complement."""
import argparse
import hashlib
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import shacl_extended as ext
from support import rdf

PREFIXES = f"""
@prefix sh: <{ext.SH}> .
@prefix sht: <{ext.SHT}> .
@prefix mf: <{ext.MF}> .
"""
REPORT = rdf.URIRef("urn:report")


def report(*paths, focus="<urn:f>"):
    rows = [f"""<urn:report> sh:result [ sh:focusNode {focus} ;
                sh:resultPath {path} ; sh:sourceConstraintComponent <urn:check> ;
                sh:resultSeverity sh:Violation ] .""" for path in paths]
    graph = rdf.Graph().parse(data=PREFIXES + "<urn:report> sh:conforms false .\n"
                             + "\n".join(rows), format="turtle")
    return ext.reference(graph, REPORT)


class Reports(unittest.TestCase):
    def test_nested_path_difference_is_visible_and_counted(self):
        plain = report("(<urn:a> <urn:b> <urn:c>)")
        nested = report("((<urn:a> <urn:b>) <urn:c>)")
        self.assertFalse(ext.same(plain, nested))
        self.assertEqual(ext.path_diagnostic(plain, nested),
                         {"sameExceptResultPath": True,
                          "expectedNestedLists": 0, "jenaNestedLists": 1})
        self.assertFalse(ext.same(plain, report("(<urn:c> <urn:b> <urn:a>)")))
        self.assertFalse(ext.same(plain, report("(<urn:a> <urn:b> <urn:a> <urn:c>)")))
        self.assertFalse(ext.path_diagnostic(plain, report("<urn:a>", focus="_:x"))
                         ["sameExceptResultPath"])

    def test_multiplicity_blank_identity_and_operators(self):
        path = "[ sh:zeroOrMorePath [ sh:alternativePath (<urn:a> <urn:b>) ] ]"
        shared = report(path, path, focus="_:x")
        self.assertTrue(ext.same(shared, report(path, path, focus="_:y")))
        self.assertFalse(ext.same(shared, report(path, path, focus="[]")))
        self.assertFalse(ext.same(shared, report(path, focus="_:x")))
        self.assertFalse(ext.same(report(path), report(path.replace("zeroOrMore", "oneOrMore"))))

    def test_compare_inverse_candidate_to_real_report_path(self):
        row = {"focusNode": "<urn:f>", "value": None,
               "resultPath": {"inverse": True, "predicate": "<urn:p>"},
               "sourceConstraintComponent": "<urn:check>",
               "resultSeverity": ext.SH.Violation.n3()}
        actual = ext.report_graph(*ext.candidate({"conforms": False, "results": [row]}))
        self.assertTrue(ext.same(actual, report("[ sh:inversePath <urn:p> ]")))
        self.assertFalse(ext.same(actual, report("<urn:p>")))
        self.assertFalse(ext.same(actual, report("[ sh:inversePath <urn:q> ]")))
        with self.assertRaisesRegex(ValueError, "unresolved"):
            report("[]")
        with self.assertRaisesRegex(ValueError, "required resultSeverity"):
            ext.report_graph(*ext.candidate({"conforms": False,
                                             "results": [dict(row, resultSeverity=None)]}))

    def test_embedded_report_only_removed_from_shapes(self):
        body = PREFIXES + """
            <> a sht:Validate ; mf:action [ sht:dataGraph <> ; sht:shapesGraph <> ] ;
               mf:result <urn:report> .
            <urn:S> a sh:NodeShape ; sh:targetNode <urn:f> ; sh:class <urn:C> .
            _:loop sh:zeroOrMorePath _:loop .
            <urn:report> a sh:ValidationReport ; sh:conforms false ;
               sh:result [ sh:focusNode <urn:f> ; sh:sourceConstraintComponent
                           sh:ClassConstraintComponent ; sh:resultSeverity sh:Violation ] .
        """
        with TemporaryDirectory() as directory:
            path = Path(directory).resolve() / "test.ttl"
            path.write_text(body, encoding="utf-8")
            shapes, data, req, expected = ext.sample(path)
        self.assertEqual((shapes, data, req["data"]), (path, path, body))
        self.assertEqual(expected[:2], (False, 1))
        g = rdf.Graph().parse(data=req["shapes"], format="nt")
        self.assertNotIn((None, ext.SH.conforms, None), g)
        self.assertNotIn((None, ext.SH.focusNode, None), g)
        self.assertIn((None, ext.SH.targetNode, None), g)
        loop, = g.subjects(ext.SH.zeroOrMorePath)
        self.assertIn((loop, ext.SH.zeroOrMorePath, loop), g)


class Probe(unittest.TestCase):
    def check(self, key, reply, other):
        args = argparse.Namespace(candidate_only=False, cli="test")
        with patch.object(ext, "sample", return_value=("s", "d", {}, report("<urn:p>"))), \
                patch.object(ext, "call", return_value=reply), \
                patch.object(ext, "jena", return_value=(other, 0)) as called:
            case = ext.check(args, key, "case")
            called.assert_called_once_with(args, "s", "d")
            return case

    def test_reference_difference_survives_candidate_rejection(self):
        unsupported = dict(ok=False, stage="knowledge", message="unsupported SHACL property path")
        other = report("<urn:q>")
        result = self.check("other", unsupported, other)
        self.assertEqual((result["status"], result["jenaStatus"]), ("unsupported", "difference"))
        self.assertTrue(result["jenaPathDiagnostic"]["sameExceptResultPath"])
        for key in ext.REQUIRED:
            self.assertEqual(self.check(key, unsupported, other)["status"], "error")
        for reply in [dict(unsupported, stage="rdf"), dict(unsupported, message="out of budget")]:
            self.assertEqual(self.check("other", reply, other)["status"], "error")

    def test_status_requires_fixed_ids_and_explicit_comparisons(self):
        names = list(ext.REQUIRED) + [f"x{i}" for i in range(51 - len(ext.REQUIRED))]
        digest = hashlib.sha256("\n".join(sorted(names)).encode()).hexdigest()
        cases = [dict(id=name, status="pass", jenaStatus="pass", matchesExpected=True,
                      matchesJena=True, jenaMatchesExpected=True) for name in names]
        with patch.object(ext, "ID_SHA256", digest):
            self.assertEqual(ext.outcome(cases, False), 0)
            for replacement in [dict(status="unsupported"), dict(id=names[1]),
                                dict(matchesJena=None), dict(matchesExpected=False),
                                dict(jenaStatus="not-run"), dict(jenaMatchesExpected=False)]:
                changed = [dict(cases[0], **replacement)] + cases[1:]
                self.assertEqual(ext.outcome(changed, False), 1)
            self.assertEqual(ext.outcome(cases[1:], False), 1)
            cases[-1]["status"] = "unsupported"
            self.assertEqual(ext.outcome(cases, False), 2)
            cases[-1]["jenaStatus"] = "difference"
            self.assertEqual(ext.outcome(cases, False), 1)
            self.assertEqual(ext.outcome(cases, True), 1)
            only = [dict(id=c["id"], status=c["status"], jenaStatus="not-run",
                         matchesExpected=True) for c in cases]
            self.assertEqual(ext.outcome(only, True), 2)
            self.assertEqual(ext.outcome(only, False), 1)
