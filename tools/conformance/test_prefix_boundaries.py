"""Check the independent prefix probe without native packages or a runner."""
import unittest

from prefix_boundaries import cases, decode, digest, encoded, summarize, VERSIONS


def replies():
    version = VERSIONS["kuzu"]
    return [dict(id=1, ok=True, columns=[], rows=[], more=False,
                 engine="kuzu", version="v" + version, packageVersion=version),
            dict(id=2, ok=True, columns=["k"], rows=[[None]], more=False),
            dict(id=3, ok=False, stage="bind", error="expected string"),
            dict(id=4, ok=True, columns=[], rows=[], more=False)]


def payload(items):
    return b"".join(encoded(r).encode() + b"\n" for r in items)


class PrefixBoundaries(unittest.TestCase):
    def test_fixed_controls(self):
        rows, queries = [], []
        for group, query, value, stage in cases():
            queries.append(dict(op="execute", query=query))
            result = dict(value=value)
            rows.append(dict(expected=value, stage=stage, kuzu=result, ladybug=result,
                             pavo=dict(stage=stage) if stage else result))
        messages = [dict(op="open", path=":memory:"), *queries, dict(op="close")]
        self.assertEqual(digest(messages), "0bbcd96ce9497d83e3557da6a88764458b58d2579f2efd5a3be287726ccf042f")
        self.assertEqual(summarize(rows), dict(unchanged=dict(sameValue=50, bind=14, execute=6), changed=[]))
        self.assertIs(rows[0]["expected"], True)
        rows[0]["pavo"] = dict(value=1)
        rows[1]["ladybug"] = dict(value=1.0)
        rows[-2]["pavo"] = dict(value=None)
        rows[-1]["kuzu"] = dict(value=False)
        self.assertEqual(summarize(rows)["changed"], [1, 2, 69, 70])

    def test_validate_driver_and_reply_shape(self):
        self.assertEqual(decode("kuzu", payload(replies()), 2), [dict(value=None), dict(stage="bind")])
        for i, key, value in ((0, "version", "vv" + VERSIONS["kuzu"]), (0, "engine", "ladybug"),
                              (0, "packageVersion", "other"), (0, "id", True), (1, "more", True),
                              (1, "rows", [[]]), (1, "columns", ["v"]), (2, "error", ""),
                              (2, "stage", "protocol"), (3, "ok", False)):
            r = replies()
            r[i][key] = value
            with self.subTest(i=i, key=key), self.assertRaises(ValueError):
                decode("kuzu", payload(r), 2)

    def test_reject_missing_or_repeated_fields(self):
        data = payload(replies())
        for bad in (payload(replies()[:-1]), data.replace(b'"id":2', b'"id":0,"id":2'),
                    data.replace(b"[[null]]", b"[[1e900]]")):
            with self.assertRaises(ValueError):
                decode("kuzu", bad, 2)
