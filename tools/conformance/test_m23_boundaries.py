"""Synthetic checks for the M23 boundary ledger, without a checkout or runner."""

from collections import Counter
import copy
from dataclasses import asdict
from hashlib import sha256
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from cases import op, sql
import m23_boundaries as audit
from m23_examples import controls


SHA = "3" * 64


def synthetic():
    rows = [dict(feature=c.feature + ".feature", line=c.line, exampleLine=c.example,
                 scenario=1, status="fail", stage=audit.STAGES[c.group]) for c in controls()]
    rows += [dict(feature="ok", line=i, exampleLine=None, status="pass") for i in range(2151)]
    rows += [dict(feature="omit", line=i, exampleLine=None, status="skip", reason="setup")
             for i in range(1712)]
    return dict(format=2, utc="2026-12-26T00:00:00+00:00", revision=audit.tck.REVISION,
                corpusSha256=audit.tck.DIGEST, runnerSha256=SHA, valueProfile="temporal-1",
                containerProfile="lists-maps-1", feature=None, total=3897, executed=2185,
                counts={"pass": 2151, "fail": 34, "skip": 1712}, categories=dict(audit.CATEGORIES),
                skipReasons={"setup": 1712}, cases=rows)


class Inventory(unittest.TestCase):
    def test_ambiguous_or_nonfinite_json(self):
        for data in (br'{"x":[{"a":1,"\u0061":2}]}', b'{"id":1,"id":2}', b'{"n":NaN}',
                     b'[Infinity]', b'[-1e999]', b'{} {}', b'\xff'):
            with self.subTest(data=data), self.assertRaises(ValueError):
                audit.loads(data)

    def test_locations_and_transitions(self):
        src = synthetic()
        with patch.object(audit, "CASES_SHA256", audit.digest(src["cases"])):
            failed, examples = audit.validate(src, SHA)
            self.assertEqual(len(failed), 34)
            self.assertEqual(set(failed), set(examples))
            self.assertEqual(Counter(c.group for c in examples.values()), audit.GROUPS)
            inputs = {audit.digest(asdict(c)["steps"]) for c in examples.values()}
            self.assertEqual(len(inputs), 34)
            for transitions in (audit.SAME, audit.EXTENDED):
                src["baseline"] = dict(transitions=transitions, regressions=[], runnerSha256=SHA)
                audit.validate(src, SHA)
            src["baseline"]["regressions"] = ["lost"]
            with self.assertRaisesRegex(ValueError, "baseline"):
                audit.validate(src, SHA)

    def test_cannot_trade_a_pass_for_a_skip_or_rewrite_fixtures(self):
        source = synthetic()
        with patch.object(audit, "CASES_SHA256", audit.digest(source["cases"])):
            for change in (lambda r: r.update(total=3896),
                           lambda r: r.update(executed=2185.0),
                           lambda r: r.update(valueProfile="scalar"),
                           lambda r: r.update(runnerSha256="4" * 64),
                           lambda r: r.update(feature="selected"),
                           lambda r: r.pop("containerProfile"),
                           lambda r: r["counts"].update(skip=0),
                           lambda r: r["categories"].update(parse=True),
                           lambda r: r["skipReasons"].update(setup=1711),
                           lambda r: r["cases"].pop(),
                           lambda r: r["cases"][0].update(fixtureSha256=SHA),
                           lambda r: r["cases"][34].update(status="skip"),
                           lambda r: r["cases"][-1].update(reason="not-selected"),
                           lambda r: r["cases"].__setitem__(0, r["cases"][1])):
                mutated = copy.deepcopy(source)
                change(mutated)
                with self.subTest(change=change), self.assertRaises(ValueError):
                    audit.validate(mutated, SHA)

    def test_repeated_control_location_and_shifted_stage(self):
        one = next(controls())
        with self.assertRaisesRegex(ValueError, "duplicate"):
            audit.index([one, one], lambda item: item.key)
        src = synthetic()
        src["cases"][0]["stage"] = "execute"
        with patch.object(audit, "CASES_SHA256", audit.digest(src["cases"])):
            with self.assertRaisesRegex(ValueError, "stage"):
                audit.validate(src, SHA)

    def test_existing_output_is_untouched(self):
        with tempfile.TemporaryDirectory() as folder:
            dest = Path(folder) / "output.json"
            dest.write_bytes(b"keep")
            cmd = ["audit", "--source-report", "-", "--report", str(dest), "--runner", "-",
                   "--checkout", "-"]
            with patch("sys.argv", cmd), patch("sys.stderr"), patch.object(audit, "run") as run:
                self.assertEqual(audit.main(), 2)
                run.assert_not_called()
            self.assertEqual(dest.read_bytes(), b"keep")

    def test_replay_requires_the_same_query_parameters_and_assertion(self):
        entry = dict(feature="fixture.feature", line=42, scenario=3, exampleLine=None)
        query = "RETURN $x AS k"
        step = sql(query, ["k"], [[2]], params={"x": 2})
        row = dict(entry, status="fail", querySha256=sha256(query.encode()).hexdigest(),
                   fixtureSha256=audit.digest(asdict(step)))
        source = [row]
        scenarios = [(entry, None, [], {})]
        with patch.object(audit.tck, "checkout", return_value={"fixture": ""}), \
                patch.object(audit.tck, "scenarios", return_value=scenarios), \
                patch.object(audit.tck, "statement", return_value=step):
            self.assertEqual(list(audit.fixtures(None, source).values()), [step])
            row["status"] = "pass"
            self.assertEqual(audit.fixtures(None, source), {})
            step.request["params"]["x"] = 3
            with self.assertRaisesRegex(ValueError, "fixture changed"):
                audit.fixtures(None, source)
            step.request["params"]["x"] = 2
            step.rows = ([False],)
            with self.assertRaisesRegex(ValueError, "fixture changed"):
                audit.fixtures(None, source)
            scenarios[0] = (entry, "setup", [], {})
            with self.assertRaisesRegex(ValueError, "skip changed"):
                audit.fixtures(None, source)
            row.update(status="skip", reason="setup")
            self.assertEqual(audit.fixtures(None, source), {})
            row["reason"] = "tag"
            with self.assertRaisesRegex(ValueError, "skip changed"):
                audit.fixtures(None, source)
            scenarios.clear()
            with self.assertRaisesRegex(ValueError, "missing"):
                audit.fixtures(None, source)


def reply(i, **kwargs):
    return dict(dict(id=i, ok=True, columns=[], rows=[], more=False, inTransaction=False), **kwargs)


class Responses(unittest.TestCase):
    def test_check_rollback_and_renamed_columns(self):
        steps = [op("begin"), sql("bad", errors=("bind",)), op("rollback"),
                 sql("RETURN 1 AS k", ["k"], [[1]])]
        rows = [reply(1, inTransaction=True), dict(id=2, ok=False, stage="bind", error="rejected"),
                reply(3), reply(4, columns=["k"], rows=[[1]])]
        audit.check(steps, rows)
        for i, changes in [(0, dict(inTransaction=False)), (1, dict(stage="execute")),
                           (2, dict(rows=[[]])), (2, dict(inTransaction=True)),
                           (3, dict(columns=["x"])), (3, dict(rows=[[True]])), (3, dict(more=True))]:
            invalid = copy.deepcopy(rows)
            invalid[i].update(changes)
            with self.subTest(index=i, changes=changes), self.assertRaises(ValueError):
                audit.check(steps, invalid)

    def test_observations_record_both_outcomes_and_reject_broken_framing(self):
        commands = [op("open"), *[sql("probe") for _ in range(6)], op("close")]
        result = [[{"_pavoTemporal": "duration", "iso": "PT0S"}]]
        rows = [reply(1), *[reply(i, columns=["k"], rows=result) for i in range(2, 8)], reply(8)]
        with patch.object(audit, "session", return_value=(commands, rows)):
            self.assertEqual(audit.observations(None)[1]["iso"], "PT0S")
            rows[2] = dict(id=3, ok=False, stage="execute", error="status only")
            self.assertEqual(audit.observations(None)[1]["stage"], "execute")
            rows[-1]["id"] = True
            with self.assertRaises(ValueError):
                audit.observations(None)


if __name__ == "__main__":
    unittest.main()
