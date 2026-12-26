import contextlib
import io
from pathlib import Path
import unittest
from unittest.mock import patch

import parameter_policies as policies
from cases import NULL_PARAMETERS, SCENARIOS
from run import c07_observation, c07_summary, direct


def table(i, columns=(), rows=(), **kwargs):
    return dict(id=i, ok=True, columns=list(columns), rows=list(rows),
                more=False, inTransaction=False, **kwargs)


def reject(i, stage):
    return dict(id=i, ok=False, stage=stage, error="diagnostic")


class ParameterEvidence(unittest.TestCase):
    def test_c07_keeps_both_phases_and_reports_state_even_after_a_difference(self):
        def outcome(status, stage, rows):
            return dict(status=status, replies=[
                table(1), table(2), reject(3, stage), table(4, ["n"], [[rows]]), table(5),
            ])

        candidate = outcome("pass", "bind", 0)
        reference = outcome("difference", "constraint", 0)
        with patch("run.replay", side_effect=[candidate, reference]):
            result = direct("C07", "runner", ["reference"], 1)
        self.assertEqual(result["status"], "difference")
        self.assertEqual(result["parameterCheck"], {
            "expected": "bind", "candidate": {"write": "bind", "countAfter": 0},
            "reference": {"write": "constraint", "countAfter": 0},
        })
        self.assertIn("双方均拒绝写入", c07_summary(result))
        self.assertEqual(c07_observation(outcome("difference", "constraint", 1))["countAfter"], 1)
        self.assertIsNone(c07_observation(outcome("difference", "bind", False))["countAfter"])
        self.assertIsNone(c07_observation({"status": "timeout"})["write"])
        partial = {"replies": reference["replies"][:3]}
        self.assertEqual(c07_observation(partial), {"write": "constraint", "countAfter": None})
        partial["replies"][2]["error"] = ""
        self.assertIsNone(c07_observation(partial)["write"])
        self.assertEqual(SCENARIOS["C07"][1].errors, ("bind",))
        self.assertEqual(NULL_PARAMETERS["C07"][1].errors, ("constraint",))

    def test_versioned_inputs_and_prepared_handle_reuse(self):
        with patch.object(policies, "candidate", return_value={"status": "pass"}):
            report = policies.check(Path(__file__), [], 1)
        self.assertEqual(report["suite"], "parameter-policies-v1")
        self.assertEqual(report["suiteSha256"],
                         "ded4453f05eacd27e5e8e7a24abf6609d7d2a0d0c3934bb48682985aaf30c09f")
        for name, fixture in report["inputs"].items():
            for policy in policies.POLICIES:
                actions = [s["request"] for s in fixture[policy]["prepared"]]
                self.assertEqual(actions[0].get("missingParametersAsNull", False), policy == "null")
                self.assertEqual(sum(a["op"] == "prepare" for a in actions), 1, name)
                uses = [a for a in actions if a["op"] == "execute" and "handle" in a]
                self.assertGreaterEqual(len(uses), 2, name)
                self.assertTrue(all(a["handle"] == 1 and "query" not in a for a in uses))
                self.assertEqual(actions[-2], {"op": "closePrepared", "handle": 1})
        args = report["inputs"]["is-null"]["strict"]["direct"]
        self.assertNotIn("params", args[1]["request"])
        self.assertEqual(args[2]["request"]["params"], {})
        self.assertEqual(args[3]["request"]["params"], {"x": None})

    def test_prepared_handle_and_autocommit_are_checked(self):
        steps = policies.scripts("strict", *policies.controls()["all-bound"])["prepared"]
        for changes in ({"handle": True}, {"handle": 7}, {"handle": 1, "inTransaction": True}):
            replies = [table(1), dict(table(2), **changes), table(3, ["a", "b"], [[17, 20]]),
                       table(4, ["a", "b"], [[0, -1]]), table(5), table(6)]
            with patch.object(policies, "replay", return_value=dict(status="pass", replies=replies)):
                result = policies.candidate("runner", steps, 1)
            self.assertEqual(result["status"], "difference")

    def test_reference_version_and_separate_assertions(self):
        plans = {p: policies.scripts(p, *policies.boundaries(p)["primary-key"])
                 for p in policies.POLICIES}
        replies = [
            table(1, engine="kuzu", packageVersion="0.11.1", version="v0.11.1"),
            table(2), reject(3, "constraint"), table(4, ["n"], [[0]]), reject(5, "constraint"),
            table(6, ["n"], [[0]]), table(7), table(8, ["k"], [[17]]), table(9),
        ]
        with patch.object(policies, "replay", return_value=dict(replies=replies, ms=1)) as call:
            result = policies.reference("kuzu", plans, 1)
            call.assert_called_once()
            self.assertEqual(call.call_args.args[1][0].request, {"op": "open"})
        self.assertEqual(result["checks"]["strict"]["status"], "difference")
        self.assertEqual(result["checks"]["null"]["status"], "pass")
        replies[0]["version"] = "v0.11.2"
        with patch.object(policies, "replay", return_value=dict(replies=replies, ms=1)):
            self.assertEqual(policies.reference("kuzu", plans, 1)["status"], "blocked")

    def test_records_every_failed_read_back_and_returns_nonzero_for_blocked_references(self):
        steps = [SCENARIOS["C07"][1], SCENARIOS["C07"][2]]
        result = policies.compare_sequence(steps, [reject(1, "constraint"), table(2, ["n"], [[1]])])
        self.assertEqual([d["id"] for d in result["differences"]], [1, 2])
        with patch.object(policies, "candidate", return_value={"status": "pass"}), \
                patch.object(policies, "reference", return_value={"status": "blocked"}), \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(policies.summarize(policies.check(Path(__file__), [], 1)), 0)
            self.assertEqual(policies.summarize(policies.check(Path(__file__), ["kuzu"], 1)), 1)


if __name__ == "__main__":
    unittest.main()
