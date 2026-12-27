"""Strict synthetic comparisons are independent of both W3C manifests."""
import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import shacl_controls as sc


def reply(component, path, value=None):
    row = {"focusNode": sc.NS.a.n3(), "resultPath": path, "value": value,
           "sourceConstraintComponent": sc.SH[component + "ConstraintComponent"].n3(),
           "resultSeverity": sc.SH.Violation.n3()}
    return {"ok": True, "result": {"conforms": False, "results": [row]}}


class Controls(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.args = argparse.Namespace(cli="test", report=self.root / "report.json")
        self.items = {item["id"]: item for item in sc.controls()}

    def test_inputs_and_expected_graphs(self):
        self.assertEqual(len(self.items), 10)
        reports = {}
        for name, item in self.items.items():
            self.assertNotIn(":report", item["shapes"] + item["data"])
            for part in ("shapes", "data"):
                sc.rdf.Graph().parse(data=item[part], format="turtle")
            reports[name] = sc.reference(item)
        self.assertEqual([reports["language-" + name][1]
                          for name in ("distinct", "triple", "two-tags")], [0, 1, 2])
        self.assertEqual(reports["sequence-reversed"][:2], (True, 0))
        self.assertEqual(reports["shared-across-rows"][1], 2)
        self.assertFalse(sc.ext.same(reports["sequence-left"], reports["sequence-right"]))
        self.assertFalse(sc.ext.same(reports["sequence-flat"], reports["sequence-left"]))
        self.assertTrue(sc.diagnostic(reports["sequence-flat"], reports["sequence-left"])
                        ["sameExceptResultPath"])

    def observe(self, key, actual, other):
        with patch.object(sc, "call", return_value=actual) as call, \
                patch.object(sc.ext, "jena", return_value=(other, 0)) as jena:
            case = sc.check(self.args, self.items[key], self.root)
            jena.assert_called_once()
        request = call.call_args.args[1]
        for part in ("shapes", "data"):
            self.assertEqual((self.root / (part + ".ttl")).read_bytes(), request[part].encode())
        self.assertEqual("complexPaths" in request, self.items[key]["complexPaths"])
        return case

    def test_shared_identity_is_not_two_occurrences(self):
        inv = {"predicate": sc.NS.p.n3(), "inverse": True}
        actual = reply("NodeKind", {"sequence": [inv, inv]}, sc.NS.c.n3())
        for name in ("shared-operand", "copied-operands"):
            expected = sc.reference(self.items[name])
            case = self.observe(name, actual, expected)
            self.assertEqual(case["jenaStatus"], "pass")
            self.assertTrue(case["candidateDiagnostic"]["sameExceptResultPath"])
            self.assertEqual(len(case["reports"]["candidate"]["pathTriples"]), 6)
            if name == "shared-operand":
                self.assertEqual(case["status"], "difference")
                self.assertEqual(len(case["reports"]["expected"]["pathTriples"]), 5)
                self.assertFalse(case["matchesJena"])
            else:
                self.assertEqual(case["status"], "pass")

    def test_extra_value_is_not_ignored_and_rejection_does_not_skip_jena(self):
        key = "language-triple"
        path = {"predicate": sc.NS["name"].n3(), "inverse": False}
        actual = reply("UniqueLang", path)
        other = sc.ext.candidate_report(reply("UniqueLang", path, '"a"@en')["result"])
        case = self.observe(key, actual, other)
        self.assertEqual(case["status"], "difference")
        self.assertEqual(case["candidateStatus"], "pass")
        self.assertEqual(case["jenaStatus"], "difference")
        self.assertTrue(case["jenaDiagnostic"]["sameExceptValue"])
        self.assertEqual(case["jenaDiagnostic"]["valuesPresent"], 1)
        rejected = {"ok": False, "stage": "knowledge", "message": "unsupported SHACL property path"}
        case = self.observe(key, rejected, other)
        self.assertEqual(case["status"], "error")
        self.assertEqual(case["jenaStatus"], "difference")
        self.assertNotIn("matchesJena", case)
        with patch.object(sc, "call", return_value=actual), \
                patch.object(sc.ext, "jena", side_effect=TimeoutError):
            case = sc.check(self.args, self.items[key], self.root)
        self.assertEqual(case["candidateStatus"], "pass")
        self.assertEqual(case["status"], "error")

    def test_exit_codes_identity_and_exclusive_report(self):
        for index, (status, changed, code) in enumerate([
                ("pass", False, 0), ("difference", False, 1), ("error", False, 2), ("pass", True, 2)]):
            self.args.report = self.root / f"out-{index}.json"
            with patch.object(sc, "identity", side_effect=[{}, {"changed": True} if changed else {}]), \
                    patch.object(sc, "check", return_value={"status": status, "id": "control"}), \
                    patch("builtins.print"):
                self.assertEqual(sc.run(self.args), code)
            saved = json.loads(self.args.report.read_bytes())
            self.assertEqual(saved["identityVerified"], not changed)
            self.assertEqual(saved["counts"], {status: 10})
            self.assertEqual(saved["exitCode"], code)
            with patch.object(sc, "identity", return_value={}), self.assertRaises(FileExistsError):
                sc.run(self.args)
            self.assertEqual(saved, json.loads(self.args.report.read_bytes()))
