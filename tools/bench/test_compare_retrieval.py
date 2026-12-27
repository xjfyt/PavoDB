"""Exercise retrieval checks with synthetic frames and no CLI processes."""
import hashlib
import json
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from bench import Failure
import compare_retrieval as rag


def frame(proc, rows):
    return json.dumps(dict(columns=rag.COLUMNS[proc].split(), rows=rows)).encode()


def hit(i):
    return [i, "D", 1.0, 1.0, None, "tie", f"s{i-1}"]


class RetrievalCheck(unittest.TestCase):
    def test_order_and_prefix(self):
        first = frame("search", [hit(1)])
        rows = [hit(i) for i in range(1, 6)]
        rag.check("search", [first, frame("search", rows)], [])
        for invalid in (rows[::-1], rows[:-1], [hit(True)] + rows[1:],
                        [hit(1)[:-1] + ["changed"]] + rows[1:]):
            with self.subTest(rows=invalid), self.assertRaises(Failure):
                rag.check("search", [first, frame("search", invalid)], [])

    def test_context_seed_and_path(self):
        rows = [[1, "D", 1, 0, 1.0, "tie", [1], [], [], "s0"]]
        for i in range(2, 21):
            fact = dict(edgeId=159+i, label="R", source=1, target=i, text="group1")
            rows.append([i, "D", 1, 1, 1.0, "tie", [1, i], [159+i], [fact], f"s{(i-1)%11}"])
        rag.check("context", [frame("context", rows)], [[hit(1)]])
        for index, field, value in [(0, 2, 2), (0, 4, 0.5), (1, 8, []), (2, 6, [3]),
                                    (1, 7, [162]), (1, 6, [3, 2]), (1, 8, rows[2][8])]:
            original = rows[index][field]
            rows[index][field] = value
            with self.subTest(field=field), self.assertRaises(Failure):
                rag.check("context", [frame("context", rows)], [[hit(1)]])
            rows[index][field] = original

    def test_error_requires_exact_diagnostic_and_no_query_result(self):
        opts, message, bad = next(rag.failures())
        count = len(list(rag.graph())) + 1
        output = b'{"columns":[],"rows":[]}\n' * count
        error = f"pavo: line {count+1}: bind: {message}\n".encode()
        args = ({"cli": "mock"}, "search", [opts], hashlib.sha256(), message, bad)
        with patch.object(rag.subprocess, "run") as run:
            run.return_value = CompletedProcess([], 1, output, error)
            self.assertEqual(rag.invoke(*args), [])
            for code, out, err in [(0, output, error), (1, output, error + b"extra"),
                                   (1, output[:-1], error), (1, output + b"{}\n", error)]:
                run.return_value = CompletedProcess([], code, out, err)
                with self.subTest(code=code, size=len(out), err=err), self.assertRaises(Failure):
                    rag.invoke(*args)

    def test_equivalent_json_with_different_bytes(self):
        output = b'{"columns":[],"rows":[]}\n' * len(list(rag.graph()))
        output += frame("search", [hit(1)])
        replies = [CompletedProcess([], 0, output + tail, b"") for tail in (b"\n", b" \n")]
        with patch.object(rag.subprocess, "run", side_effect=replies), self.assertRaisesRegex(Failure, "stdout"):
            rag.invoke({"baseline": "a", "candidate": "b"}, "search", [dict(rag.TIE, topK=1)], hashlib.sha256())


@patch("builtins.print")
class RetrievalIdentity(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cli = Path(tmp.name) / "cli"
        self.report = Path(tmp.name) / "report.json"
        self.cli.write_bytes(b"first")

    def test_same_digest_and_existing_report(self, _):
        other = self.cli.with_name("copy")
        other.write_bytes(self.cli.read_bytes())
        args = ["--baseline", str(self.cli), "--candidate", str(other), "--report", str(self.report)]
        with patch.object(rag.subprocess, "run") as run:
            self.assertEqual(rag.main(args), 1)
            saved = self.report.read_bytes()
            self.assertEqual(json.loads(saved)["status"], "FAIL")
            self.assertIn("identical", json.loads(saved)["error"])
            other.write_bytes(b"second")
            self.assertEqual(rag.main(args), 1)
            self.assertEqual(self.report.read_bytes(), saved)
            run.assert_not_called()

    def test_cli_changes_before_final_check(self, _):
        def replace(*_):
            self.cli.write_bytes(b"changed")
            return []

        with patch.object(rag, "invoke", side_effect=replace), patch.object(rag, "check"):
            self.assertEqual(rag.main(["--cli", str(self.cli), "--report", str(self.report)]), 1)
        report = json.loads(self.report.read_bytes())
        self.assertEqual(report["status"], "FAIL")
        self.assertIn("changed", report["error"])


if __name__ == "__main__":
    unittest.main()
