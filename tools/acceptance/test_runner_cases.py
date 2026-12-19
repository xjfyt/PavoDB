"""直接校验验收器，避免协议出错或错误成功被记为通过。"""

import unittest

from runner_cases import Difference, verify
from rust_cases import verify_rust
from scenarios import canonical, flow, query, reject, step


def output(*frames):
    return "".join(canonical(frame) + "\n" for frame in frames).encode("utf-8")


class Responses(unittest.TestCase):
    def setUp(self):
        self.case = query("RETURN 1 AS x", ["x"], [[1]])
        self.frame = {"id": 1, **self.case["expect"]}

    def test_types_shape_and_session_boundaries(self):
        for bad in [{"rows": [[True]]}, {"rows": [[1.0]]}, {"more": True},
                    {"inTransaction": True}, {"id": True}, {"columns": ["y"]},
                    {"rows": [[1], [1]]}, {"rows": []}, {"junk": 1}]:
            with self.subTest(bad=bad), self.assertRaises(Difference):
                verify(output({**self.frame, **bad}), [self.case])

    def test_frames_are_delimited_by_newlines_only(self):
        text = "\u0000\n🦚\u2028文字\u2029"
        case = query("RETURN $x", ["$x"], [[text]], params={"x": text})
        self.assertEqual(verify(output({"id": 1, **case["expect"]}), [case])["frames"], 1)
        for raw in [b"", b"\n", output(self.frame)[:-1], output(self.frame, self.frame),
                    b'{"id":2,"id":1}\n', b"\xff\n", b"null\n"]:
            with self.subTest(raw=raw), self.assertRaises(Difference):
                verify(raw, [self.case])

    def test_empty_success_still_checks_rows_and_columns(self):
        case = step("commit")
        frame = {"id": 1, **case["expect"]}
        verify(output(frame), [case])
        with self.assertRaises(Difference):
            verify(output({**frame, "columns": ["unused"]}), [case])

    def test_order_and_typed_multiset(self):
        rows = [[None], [True], [1], [1]]
        reversed_frame = output({**self.frame, "rows": rows[::-1]})
        unordered = query("test", ["x"], rows, ordered=False)
        verify(reversed_frame, [unordered])
        with self.assertRaises(Difference):
            verify(reversed_frame, [query("test", ["x"], rows)])
        with self.assertRaises(Difference):
            verify(output({**self.frame, "rows": [[1], [True], [True], [None]]}), [unordered])

    def test_stage_and_diagnostic(self):
        case = reject("RETURN $k", "bind", "missing")
        frame = {"id": 1, "ok": False, "stage": "bind", "error": "missing parameter"}
        verify(output(frame), [case])
        for bad in [{"error": ""}, {"stage": "execute"}, {"error": "unknown"}, {"ok": True}]:
            with self.subTest(bad=bad), self.assertRaises(Difference):
                verify(output({**frame, **bad}), [case])

    def test_fixture_fingerprint_counts_expectations_but_not_names(self):
        a = flow("C01", "title", self.case)
        b = flow("C02", "other", self.case)
        c = flow("C01", "title", query("RETURN 1 AS x", ["x"], [[True]]))
        self.assertEqual(a.fingerprint(), b.fingerprint())
        self.assertNotEqual(a.fingerprint(), c.fingerprint())

    def test_rust_no_match_or_skip_never_counts(self):
        good = ("running 1 test\ntest tests::read ... ok\n"
                "test result: ok. 1 passed; 0 failed; 0 ignored; 3 filtered out")
        verify_rust(good, "tests::read")
        for bad in ["running 0 tests", good.replace("... ok", "... ignored"),
                    good.replace("::read", "::wrong"), good.replace("0 ignored", "1 ignored")]:
            with self.subTest(bad=bad), self.assertRaises(Difference):
                verify_rust(bad, "tests::read")


if __name__ == "__main__":
    unittest.main()
