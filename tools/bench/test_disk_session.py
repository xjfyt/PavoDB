import json
from collections import Counter
import unittest

from bench import Failure
from disk_session import requests, signature, validate
from workload_report import check_session_terminal


class Transcript(unittest.TestCase):
    def test_a_write_receipt_cannot_also_be_an_error(self):
        done = dict(type="done", revision=1, changed=2)
        valid = dict(done, encodedBytes=90)
        check_session_terminal("write", valid, done)
        for bad in (done, dict(valid, commitUnknown=True), dict(valid, error=None),
                    dict(valid, changed=True), dict(valid, encodedBytes=True),
                    dict(valid, encodedBytes=0), dict(valid, columns=["a"])):
            with self.subTest(frame=bad), self.assertRaises(Failure):
                check_session_terminal("write", bad, done)
        for bad in ("complete", "commitUnknown", "code", "message", "rows"):
            with self.subTest(field=bad), self.assertRaises(Failure):
                check_session_terminal("info", {"type": "done", bad: False}, {"type": "done"})

    def test_short_or_ambiguous_lines_are_rejected(self):
        plan = [("pin", ({}, [], dict(type="done", revision=0)))]
        for line in (b'{"type":"done","revision":0}', b'{"type":"done","revision":0,"x":1e999}\n',
                     b'{"type":"done","revision":1,"revi\\u0073ion":0}\n',
                     b'{"type":"done","revision":0}\n\n'):
            with self.subTest(line=line), self.assertRaises((Failure, ValueError)):
                validate(plan, line, dict(verified=Counter(), remaining=1))

    def test_truncated_last_ack_preserves_verified_prefix_only(self):
        first = b'{"type":"done","revision":0}\n'
        plan = [(op, ({}, [], dict(type="done", revision=0))) for op in ("pin", "unpin")]
        for last in [first[:-1], b" " * 65536 + first]:
            report = dict(verified=Counter(), remaining=2)
            with self.assertRaises(Failure):
                validate(plan, first + last, report)
            self.assertEqual(report["verified"], Counter(pin=1))
            self.assertEqual(report["remaining"], 1)

    def test_planned_counts_and_mutations(self):
        plan = list(requests(signature("large", "long-tail")))
        self.assertEqual(Counter(k for k, _ in plan), dict(
            info=2, pin=1, point=1000, twoHop=100, write=100, old=100, fresh=100,
            cancel=1, budget=1, recovered=1, unpin=1))
        frames = []
        for kind, (_, batches, end) in plan:
            frames.extend(batches)
            if kind == "info":
                end = dict(end, openMs=1, logicalBytes=256)
            if kind == "write":
                end = dict(end, encodedBytes=90)
            frames.append(end)

        def check(lines):
            report = dict(verified=Counter(), remaining=len(plan))
            validate(plan, b"".join(json.dumps(row).encode() + b"\n" for row in lines), report)
            self.assertEqual(report["remaining"], 0)

        check(frames)
        for index, key, value in [(0, "audits", 2), (22, "rows", [[7]]),
                                  (27, "changed", 1), (28, "rows", [[1, 1_000_002]]),
                                  (-5, "code", "cancelled"), (-1, "revision", 99)]:
            bad = frames.copy()
            bad[index] = {**frames[index], key: value}
            with self.subTest(index=index), self.assertRaises(Failure):
                check(bad)
        for bad in [frames[:-1], frames + frames[-1:]]:
            with self.assertRaises(Failure):
                check(bad)
