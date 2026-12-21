import json
from collections import Counter
import unittest

from bench import Failure
from disk_session import requests, signature, validate


class Transcript(unittest.TestCase):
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
            frames.append(end)

        def check(lines):
            report = dict(verified=Counter(), remaining=len(plan))
            validate(plan, b"\n".join(json.dumps(row).encode() for row in lines), report)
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
