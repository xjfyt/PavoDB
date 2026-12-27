from contextlib import redirect_stdout
import copy
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from bench import Failure
import point_batch
from point_batch import validate


class BatchResult(unittest.TestCase):
    def test_unreadable_results_keep_process_evidence_and_reject_bad_markers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db = root / "graph.pavo"
            db.write_bytes(b"fixture")
            marker = root / "workload-input.json"
            spec = point_batch.signature("small", "uniform")
            valid = json.dumps(point_batch.state(db, spec)).encode()
            marker.write_bytes(valid)
            for i, raw in enumerate([rb'{"nodes":0,"\u006eodes":10000}', b'{"ms":1e999}', None]):
                out = root / f"{i}.json"
                args = ["point_batch", "--worker", __file__, "--scale", "small",
                        "--distribution", "uniform", "--workspace", tmp, "--report", str(out)]
                if raw is None:
                    marker.write_bytes(b'{"bytes":0,' + valid[1:])
                with patch("sys.argv", args), patch.object(point_batch, "revision", return_value="test"), \
                        patch.object(point_batch, "install", return_value="test"), redirect_stdout(io.StringIO()), \
                        patch.object(point_batch, "execute", return_value=({"exit": 0}, raw, "")) as worker:
                    self.assertEqual(point_batch.main(), 1)
                report = json.loads(out.read_bytes())
                self.assertEqual(report["status"], "FAIL")
                self.assertNotIn("result", report)
                if raw is None:
                    worker.assert_not_called()
                else:
                    self.assertEqual(report["process"]["exit"], 0)

    def test_reject_partial_work_and_mismatched_control(self):
        fixture = {"nodes": 10000, "edges": 100000}
        good = dict(fixture, rejectedTailAt=4096, reopenedRows=4096,
                    openAndAuditMs=1.5, reopenAndAuditMs=1.1,
                    rounds=[dict(rows=1024, width=w, commits=1024//w, encodedBytes=80000,
                                 writeNs=120000) for w in (1, 64, 64, 1)])
        validate(good, fixture)
        for k, v in (("reopenedRows", 4095), ("rejectedTailAt", 4095), ("edges", 10),
                     ("rounds", good["rounds"][:3]), ("openAndAuditMs", float("inf")),
                     ("openAndAuditMs", 10**400), ("reopenAndAuditMs", True)):
            with self.subTest(field=k), self.assertRaises(Failure):
                validate({**good, k: v}, fixture)
        for k, v in (("rows", 1023), ("width", 1), ("commits", 15), ("encodedBytes", 90000),
                     ("writeNs", True)):
            bad = copy.deepcopy(good)
            bad["rounds"][2][k] = v
            with self.subTest(field=k), self.assertRaises(Failure):
                validate(bad, fixture)
