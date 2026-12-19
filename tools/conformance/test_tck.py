"""Synthetic adapter tests. No upstream scenarios, checkout or runner required."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import tck

# Authored locally to exercise parameter binding, ordering and duplicate rows.
SOURCE = '''Feature: adapter self-test
  Scenario Outline: [7] Parameter with an alias
    Given an empty graph
    And parameters are:
      | needle | <p> |
    When executing query:
      """
      UNWIND [$needle, $needle, <q>] AS x
      RETURN x AS marker
      """
    Then the result should be, in order:
      | marker |
      | <p>    |
      | <p>    |
      | <q>    |
    And no side effects

    Examples:
      | p    | q    |
      | 709  | true |
      | null | 'ø'  |
'''


def parse(source=SOURCE):
    return list(tck.scenarios("synthetic", source))


def replies(rows):
    result = [dict(ok=True, id=i, columns=[], rows=[], more=False, inTransaction=i in (2, 3))
              for i in range(1, 7)]
    result[2].update(columns=["marker"], rows=rows)
    result[4].update(columns=["id", "name", "type", "comment"])
    return result


class Parser(unittest.TestCase):
    def test_checkout_and_inventory(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch.object(subprocess, "check_output", return_value="unrelated"):
                with self.assertRaisesRegex(ValueError, "expected openCypher"):
                    tck.checkout(Path(folder))
            with patch.object(subprocess, "check_output", return_value=tck.REVISION):
                with self.assertRaisesRegex(ValueError, "modified M23"):
                    tck.checkout(Path(folder))
        with self.assertRaisesRegex(ValueError, "inventory"):
            tck.inspect({"fixture": SOURCE}, "unused", None)
        with self.assertRaisesRegex(ValueError, "unknown feature"):
            tck.inspect({"fixture": SOURCE}, "unused", "other")

    def test_expand(self):
        first, second = parse()
        self.assertEqual(first[0]["scenario"], 7)
        self.assertEqual(first[0]["line"], 2)
        self.assertEqual(first[0]["exampleLine"] + 1, second[0]["exampleLine"])
        step = tck.statement(*second[2:])
        self.assertEqual(step.request["params"], {"needle": None})
        self.assertIn("'ø'", step.request["query"])
        self.assertEqual(step.rows, ([None], [None], ["ø"]))
        self.assertTrue(step.ordered)

    def test_inheritance_and_ignore(self):
        self.assertEqual(parse(SOURCE.replace("  Scenario", "  Background:\n  Scenario"))[0][1],
                         "background")
        self.assertEqual(parse(SOURCE.replace("  Scenario", "  @ignore\n  Scenario"))[0][1], "tag")
        self.assertEqual(parse("Feature: Reserved\n"), [])

    def test_container_values_are_opt_in_and_preserve_prior_fixtures(self):
        case = parse()[0][2:]
        self.assertEqual(tck.statement(*case), tck.statement(*case, containers=True))
        source = SOURCE.replace("709", "[{k: 'a,b'}, null, [1, 1.0, true], {}]")
        case = parse(source)[0][2:]
        with self.assertRaises(tck.Skip):
            tck.statement(*case)
        step = tck.statement(*case, containers=True)
        value = [{"k": "a,b"}, None, [1, 1.0, True], {}]
        self.assertEqual(tck.encoded(step.request["params"]), tck.encoded({"needle": value}))
        self.assertEqual(tck.encoded(step.rows), tck.encoded([[value], [value], [True]]))
        self.assertEqual(tck.Container.read("{a1:['[',']',':', 'a b'], b: -2e2}"),
                         {"a1": ["[", "]", ":", "a b"], "b": -200.0})

    def test_nonliteral_and_ambiguous_container_cells_stay_unadapted(self):
        for scalar in ["", "1"]:
            tck.Container.read("[" * 64 + scalar + "]" * 64)
            with self.assertRaisesRegex(tck.Skip, "container-depth"):
                tck.Container.read("[" * 65 + scalar + "]" * 65)
        for text in ["[1,]", "[1,,2]", "[1 2]", "[a.b]", "[1+2]", "[NaN]", "[1e400]",
                     "[1]x", "[01]", "[1}", "{a:null,a:true}", "{'k':1}", "{k 1}",
                     "{k:}", "{k:1,}", "{1:2}", "{k:'bad\\n'}", "[" * 66 + "]" * 66]:
            with self.subTest(text=text), self.assertRaises(tck.Skip):
                tck.Container.read(text)

    def test_fail_closed(self):
        for before, after in [
            ("<p>    |", "<missing> |"),
            ("Given an empty graph", "Given the named graph"),
            ("And parameters are:", "And a custom procedure"),
            ("And no side effects", ""),
            ("And no side effects", "And no side effects\n    And another check"),
            ("When executing query:", 'When executing query:\n      """\n      """'),
            ("in order:", "ignoring order:"),
            ("709", "[709]"),
            ("709", "'a\\nb'"),
        ]:
            with self.subTest(after=after), self.assertRaises(tck.Skip):
                tck.statement(*parse(SOURCE.replace(before, after))[0][2:])
        with self.assertRaises(ValueError):
            parse(SOURCE.replace("| p    | q", "| p    | p"))


class Replay(unittest.TestCase):
    def setUp(self):
        self.step = tck.statement(*parse()[0][2:])

    def replay(self, data):
        with patch.object(subprocess, "run") as worker:
            worker.return_value.returncode = 0
            worker.return_value.stdout = "\n".join(map(json.dumps, data)).encode()
            result = tck.evaluate("fake", self.step)
            requests = list(map(json.loads, worker.call_args.kwargs["input"].splitlines()))
            self.assertEqual(requests[0]["path"], ":memory:")
            self.assertEqual(requests[3]["op"], "commit")
            self.assertEqual(requests[4]["query"], "CALL show_tables() RETURN *")
            return result["status"]

    def test_typed_bag_and_order(self):
        self.assertEqual(self.replay(replies([[709], [709], [True]])), "pass")
        self.assertEqual(self.replay(replies([[True], [709], [709]])), "fail")
        self.step.ordered = False
        self.assertEqual(self.replay(replies([[True], [709], [709]])), "pass")
        self.assertEqual(self.replay(replies([[1], [709], [709]])), "fail")
        self.assertEqual(self.replay(replies([[True], [709]])), "fail")
        self.step.rows = ([0.0],)
        self.assertEqual(self.replay(replies([[-0.0]])), "pass")
        self.assertEqual(self.replay(replies([[0]])), "fail")

    def test_effects_and_envelopes(self):
        for index, damage in [(4, dict(rows=[[4, "unexpected", "NODE", ""]])),
                              (2, dict(inTransaction=False)), (2, dict(columns=["other"])),
                              (2, dict(more=True)), (5, dict(id=None)),
                              (2, dict(ok=False, error="rejected", stage="unsupported"))]:
            with self.subTest(index=index, damage=damage):
                data = replies(self.step.rows)
                data[index].update(damage)
                self.assertEqual(self.replay(data), "fail")

    def test_unordered_list_requires_explicit_step_and_preserves_multiplicity(self):
        body = ['Given any graph', 'When executing query:', '"""',
                "RETURN [1,1,true] AS marker", '"""', tck.LIST_BAG,
                "| marker |", "| [1,1,true] |", "And no side effects"]
        with self.assertRaises(tck.Skip):
            tck.statement(body, {})
        self.step = tck.statement(body, {}, containers=True)
        self.assertIsInstance(self.step, tck.ListBagStep)
        self.assertEqual(self.replay(replies([[[True, 1, 1]]])), "pass")
        for rows in [[[[True, 1]]], [[[True, 1, 1.0]]], [[[True, 1, True]]],
                     [[[1, 1, True]], [[1, 1, True]]], [[None]], []]:
            with self.subTest(rows=rows):
                self.assertEqual(self.replay(replies(rows)), "fail")
        body[7] = "| [[1,2]] |"
        with self.assertRaises(tck.Skip):
            tck.statement(body, {}, containers=True)
        body[7] = "| [1,1,true] |"
        body[5] = "Then the result should be, in any order:"
        self.step = tck.statement(body, {}, containers=True)
        self.assertEqual(self.replay(replies([[[True, 1, 1]]])), "fail")

    def test_timeout(self):
        with patch.object(subprocess, "run", side_effect=subprocess.TimeoutExpired("fake", 1)):
            self.assertEqual(tck.evaluate("fake", self.step)["reason"], "timeout")


class Tracking(unittest.TestCase):
    def test_temporal_types_are_expected_before_replay(self):
        def expected(feature, i):
            step = tck.sql("RETURN time('00:00Z') AS t", ["t"], [["00:00Z"], [None]])
            tck.temporal_expected(dict(feature=feature, scenario=i), step)
            return step.rows
        zoned = ([{"_pavoTemporal": "time", "iso": "00:00Z"}], [None])
        prefix = "features/expressions/temporal/Temporal"
        self.assertEqual(expected(prefix + "1.feature", 13), zoned)
        self.assertEqual(expected(prefix + "2.feature", 3), zoned)
        self.assertEqual(expected("features/clauses/with-orderBy/WithOrderBy1.feature", 16), zoned)
        self.assertEqual(expected(prefix + "6.feature", 3), (["00:00Z"], [None]))
        step = tck.sql("RETURN dur, dur.days", ["dur", "dur.days"], [["P1D", 1]])
        tck.temporal_expected(dict(feature=prefix+"10.feature", scenario=1), step)
        self.assertEqual(step.rows, ([{"_pavoTemporal": "duration", "iso": "P1D"}, 1],))
        with self.assertRaisesRegex(ValueError, "value profile"):
            tck.compare_baseline({"valueProfile": "temporal-1"}, {})

    def test_categories_are_disjoint(self):
        for entry, expected in [
            (dict(status="skip", reason="setup"), "not-adapted"),
            (dict(status="pass"), "pass"),
            (dict(status="fail", stage="parse"), "parse"),
            (dict(status="fail", stage="bind"), "bind"),
            (dict(status="fail", stage="execute"), "execute"),
            (dict(status="fail", stage="constraint"), "execute"),
            (dict(status="fail", stage="unsupported"), "unsupported"),
            (dict(status="fail", stage="budget"), "resource"),
            (dict(status="fail", reason="exit"), "exit"),
            (dict(status="fail", reason="timeout"), "timeout"),
            (dict(status="fail", detail="step 3 row mismatch"), "wrong-result"),
            (dict(status="fail", detail="step 3 column mismatch"), "wrong-result"),
            (dict(status="fail", detail="step 5 row mismatch"), "side-effects"),
            (dict(status="fail", detail="malformed or incomplete table at 3"), "protocol"),
        ]:
            self.assertEqual(tck.category(entry), expected)

    def test_baseline_requires_identical_inputs_and_flags_regressions(self):
        one = dict(feature="test", line=8, exampleLine=None, status="pass", querySha256="x")
        two = dict(one, line=9, status="skip")
        previous = dict(revision="r", corpusSha256="c", runnerSha256="p",
                        feature=None, total=2, cases=[one, two])
        new = dict(previous, cases=[dict(two, status="pass", querySha256="y"),
                                    dict(one, status="fail", stage="bind")])
        result = tck.compare_baseline(new, previous)
        self.assertEqual(result["transitions"], {"not-adapted->pass": 1, "pass->bind": 1})
        self.assertEqual(result["regressions"], [dict(feature="test", line=8, exampleLine=None)])
        with self.assertRaisesRegex(ValueError, "parameters or assertion changed"):
            tck.compare_baseline(new, dict(previous, cases=[dict(one, fixtureSha256="z"), two]))
        for bad in [dict(new, revision="q"), dict(new, total=3), dict(new, cases=[one]),
                    dict(new, cases=[one, one]), dict(new, cases=[dict(one, line=7), two]),
                    dict(new, cases=[dict(one, status="skip"), two]),
                    dict(new, cases=[dict(one, querySha256="z"), two])]:
            with self.assertRaises(ValueError):
                tck.compare_baseline(bad, previous)


if __name__ == "__main__":
    unittest.main()
