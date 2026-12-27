"""Exercise raw worker output through the real audit report writer."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import compare_audit
import profile_sessions
from result_json import MAX_DEPTH, read_object
from test_compare_audit import records


class MeasuredOutput(unittest.TestCase):
    def run_audit(self, field=None):
        prepare, sample = records()
        metrics = dict(exit=0, peakRssBytes=4096, readBytes=12, writeBytes=7)
        raw = json.dumps(sample, separators=(",", ":")).encode()
        samples = 0

        def execute(command, cwd, *, timeout):
            nonlocal samples
            _, mode, _, _, db = command
            if mode == "prepare":
                db.write_bytes(b"fixture")
                return metrics, json.dumps(prepare).encode(), ""
            samples += 1
            if samples == 2 and field is not None:
                return metrics, raw.replace(b'"edgePass":10', field), ""
            return metrics, raw, ""

        def unique(pairs):
            obj = dict(pairs)
            self.assertEqual(len(obj), len(pairs))
            return obj

        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "report.json"
            args = ["--shape", prepare["shape"], "--base", str(prepare["base"]),
                    "--pairs", "2", "--report", str(report)]
            for side in ("baseline", "candidate"):
                args.extend(["--" + side, __file__, "--" + side + "-revision", "a" * 40])
            with patch.object(profile_sessions, "execute", execute), redirect_stdout(io.StringIO()):
                code = compare_audit.main(args)
            result = json.loads(report.read_bytes(), object_pairs_hook=unique)
            json.dumps(result, allow_nan=False)  # Reject constants and overflowing exponents.
        self.assertEqual(result["prepare"]["payload"], prepare)
        self.assertEqual(result["runs"][0]["payload"], sample)
        self.assertEqual(result["runs"][1]["process"], metrics)
        return code, result

    def test_valid_samples(self):
        code, result = self.run_audit()
        self.assertEqual((code, result["status"], len(result["runs"])), (0, "PASS", 4))
        self.assertEqual(result["summary"]["edgeAndFinish"]["pairedRatio"], 1)

    def test_bad_second_sample_keeps_metrics_but_no_payload(self):
        for field in (rb'"edgePass":900,"\u0065dgePass":10', rb'"edgePass":"\ud800"',
                      b'"edgePass":"\xff"', b'"edgePass":NaN',
                      b'"edgePass":Infinity', b'"edgePass":-Infinity', b'"edgePass":1e999'):
            with self.subTest(field=field):
                code, result = self.run_audit(field)
                self.assertEqual((code, result["status"], len(result["runs"])), (1, "FAIL", 2))
                self.assertNotIn("payload", result["runs"][1])
                self.assertNotIn("summary", result)

    def test_object_boundary(self):
        def nested(n):
            return b'{"x":' + b"[" * n + b"0" + b"]" * n + b"}"

        self.assertIn("x", read_object(nested(MAX_DEPTH - 1)))
        for raw in (nested(MAX_DEPTH), nested(4096), b"[]", b"null", rb'{"\udfff":0}',
                    rb'{"a":1,"\u0061":1}', b'{"x":1}{}'):
            with self.subTest(raw=raw[:50]), self.assertRaises(ValueError):
                read_object(raw)
        self.assertEqual(read_object(rb'{"x":[0.5,{"x":"\ud83d\ude80"}]}'),
                         {"x": [0.5, {"x": "\U0001f680"}]})
