"""Offline self-tests for the optional local reference and its evidence."""
import json
import subprocess
import unittest
from unittest.mock import MagicMock, patch

import cypher
import expressions
import k0_cases
import neo_local
import temporal_replay


class Harness(unittest.TestCase):
    def test_path_replays_share_graph_and_rollback(self):
        with patch.object(expressions, "fingerprint", return_value="stub"), \
             patch.object(expressions, "replay", return_value={"status":"pass"}) as run:
            result = expressions.check("runner", "kuzu", k0_cases.PATHS, graph=True)
        self.assertEqual(result["shared"], len(cypher.SUITES["paths"]))
        for i, steps in enumerate(cypher.SUITES["paths"].values()):
            candidate, reference = run.call_args_list[2*i:2*i+2]
            self.assertEqual(candidate.args[1], cypher.candidate_steps(steps))
            self.assertEqual(reference.args[1], candidate.args[1])
            self.assertTrue(reference.kwargs["reference"])

    def test_temporal_reference_and_roundtrip_use_typed_rows(self):
        probes = k0_cases.scalar_probes(k0_cases.TEMPORAL)
        self.assertEqual(len(probes), len(cypher.SUITES["temporal"]))
        for name, query, rows in probes:
            step, = cypher.SUITES["temporal"][name]
            self.assertEqual(step.request["query"], query)
            self.assertEqual(step.rows, tuple(rows))
        exports = [{"rows": [[{"_pavoTemporal": kind, "iso": iso}]]}
                   for kind, iso in temporal_replay.SAMPLES]
        with patch.object(temporal_replay, "fingerprint", return_value="stub"), \
             patch.object(temporal_replay, "replay") as run:
            first = {"status": "pass", "replies": [{}, *exports, {}]}
            run.side_effect = [first, {"status": "pass"}]
            self.assertTrue(temporal_replay.check("runner")["ok"])
            exports[0]["rows"][0][0]["_pavoTemporal"] = "datetime"
            run.side_effect = [first]
            self.assertFalse(temporal_replay.check("runner")["ok"])
            run.side_effect = [{"status": "difference"}]
            self.assertFalse(temporal_replay.check("runner")["ok"])

    def test_language_probes_are_distinct_from_the_base_matrix(self):
        names = [name for name, _, _ in k0_cases.scalar_probes()]
        self.assertTrue(names)
        self.assertEqual(len(names), len(set(names)))
        self.assertFalse(set(names).intersection(cypher.CASES))
        for name, query, rows in k0_cases.scalar_probes():
            steps = cypher.SUITES["language"][name]
            self.assertEqual(steps[0].request["query"], query)
            self.assertEqual(steps[0].rows, tuple(rows))
        with patch.object(cypher, "replay", return_value={"status": "pass"}), \
             patch.object(cypher, "fingerprint", return_value="stub"):
            result = cypher.inspect("runner", None, None, "language")
        self.assertEqual(result["suite"], "language")
        self.assertEqual(result["cases"].keys(), cypher.SUITES["language"].keys())

    def run_suite(self, reference=None, candidate="pass"):
        with patch.object(cypher, "local_reference", return_value=reference) as worker, \
             patch.object(cypher, "replay", return_value={"status": candidate}), \
             patch.object(cypher, "fingerprint", return_value="stub"):
            port = None if reference is None else 7687
            result = cypher.inspect("runner", port, "dummy")
            self.assertEqual(worker.call_count, int(reference is not None))
            return result

    def test_default_never_uses_reference(self):
        report = self.run_suite()
        self.assertTrue(report["ok"])
        self.assertEqual(report["neo4j"]["status"], "skipped")
        self.assertEqual(report["counts"], {"candidate-only": len(cypher.CASES)})
        for record in report["cases"].values():
            self.assertEqual(record["reference"]["status"], "skipped")
            operations = [step["request"]["op"] for step in record["steps"]]
            self.assertEqual(operations[-3:], ["rollback", "execute", "close"])
            self.assertNotIn("commit", operations)
        self.assertFalse(self.run_suite(candidate="difference")["ok"])

    def test_no_false_positive_if_driver_blocked_or_case_missing(self):
        for ref in [dict(status="blocked"), dict(status="timeout"), dict(status="complete")]:
            result = self.run_suite(ref)
            self.assertFalse(result["ok"])
            self.assertEqual(result["counts"], {"reference-blocked": len(cypher.CASES)})
        passed = {name: {"status": "pass"} for name in cypher.CASES}
        self.assertTrue(self.run_suite(dict(status="complete", cases=passed))["ok"])
        passed["merge-patch"]["status"] = "difference"
        result = self.run_suite(dict(status="complete", cases=passed))
        self.assertFalse(result["ok"])
        self.assertEqual(result["counts"]["reference-difference"], 1)

    def test_worker_timeout_and_no_password_are_not_success(self):
        with patch.object(cypher.subprocess, "run") as spawn:
            self.assertEqual(cypher.local_reference(7687, "")["status"], "blocked")
            spawn.assert_not_called()
            spawn.side_effect = subprocess.TimeoutExpired("secret", 120)
            report = cypher.local_reference(7687, "secret")
            self.assertEqual(report["status"], "timeout")
            self.assertNotIn("secret", json.dumps(report))
            self.assertNotIn("secret", spawn.call_args.args[0])
        self.assertEqual(neo_local.error_code(RuntimeError("secret")), "RuntimeError")

    def test_no_write_on_nonempty_database(self):
        session = MagicMock()
        tx = session.begin_transaction.return_value
        record = MagicMock()
        record.values.return_value = [1]
        tx.run.return_value = [record]
        with self.assertRaises(neo_local.NotEmpty):
            neo_local.exercise(session, cypher.CASES["merge-patch"])
        tx.run.assert_called_once_with("MATCH (n) RETURN count(*) AS n")
        tx.rollback.assert_called_once()
        tx.commit.assert_not_called()

    def test_driver_error_still_rolls_back(self):
        session = MagicMock()
        tx = session.begin_transaction.return_value
        record = MagicMock()
        record.values.return_value = [0]
        tx.run.side_effect = [[record], RuntimeError("interrupted")]
        with self.assertRaises(RuntimeError):
            neo_local.exercise(session, cypher.CASES["merge-patch"])
        tx.rollback.assert_called_once()
        tx.commit.assert_not_called()

    def test_rollback_postcondition_cannot_be_skipped(self):
        session = MagicMock()
        write, audit = MagicMock(), MagicMock()
        session.begin_transaction.side_effect = [write, audit]
        steps = cypher.SEED + cypher.CASES["merge-patch"] + [cypher.EMPTY]
        replies = [dict(id=i, ok=True, more=False, columns=list(s.columns), rows=list(s.rows))
                   for i, s in enumerate(steps, 1)]
        replies[-1]["rows"] = [[1]]
        with patch.object(neo_local, "ensure_empty"), \
             patch.object(neo_local, "statement", side_effect=replies) as query:
            result = neo_local.exercise(session, cypher.CASES["merge-patch"])
            query.assert_called_with(audit, cypher.EMPTY, len(steps))
        self.assertEqual(result["status"], "difference")
        for tx in (write, audit):
            tx.rollback.assert_called_once()
            tx.commit.assert_not_called()


if __name__ == "__main__":
    unittest.main()
