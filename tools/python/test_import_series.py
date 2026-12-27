"""The series preview returns one complete, read-only report, even after a correction."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from pavodb import PavoError, Session, preview_import_series


SUFFIX = ".exe" if os.name == "nt" else ""
RUNNER = os.environ.get("PAVO_RUNNER", Path(__file__).resolve().parents[2] / "target/debug" /
                        ("pavo-runner" + SUFFIX))
CLI = os.environ.get("PAVO_CLI", Path(RUNNER).with_name("pavo" + SUFFIX))
REJECTED = b"pavo: batch rejected\n"


def node(sequence, key):
    return dict(sequence=sequence, nodes=[dict(label="V", properties={"id": key})], edges=[])


def edge(sequence, key):
    return dict(sequence=sequence, nodes=[], edges=[
        dict(label="E", source=["V", 1], target=["V", key], properties={})])


class ImportSeries(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.database = Path(temp.name) / "只读 preview.pavo"
        self.input = self.database.with_suffix(".json")

    def write(self, *batches):
        self.input.write_text(json.dumps(dict(batches=batches)), encoding="utf-8")

    def preview(self, **kwargs):
        return preview_import_series(self.database, "目录", self.input, cli=CLI, **kwargs)

    def test_success_duplicate_rejection_and_correction_without_commit(self):
        with Session(self.database, runner=RUNNER, create=True) as db:
            with db.transaction(read_only=False):
                db.query("CREATE NODE TABLE V(id INT64 PRIMARY KEY)")
                db.query("CREATE REL TABLE E(FROM V TO V)")
        before = self.database.read_bytes()
        self.write(node(1, 1), node(1, 1), edge(2, 1))
        original = self.input.read_bytes()
        with patch.dict(os.environ, PAVO_CLI=str(CLI)):
            report = preview_import_series(self.database, "目录", self.input,
                                           max_graph_bytes=2**32, max_open_records=100,
                                           query_steps=1000000, query_bytes=2**26)
        self.assertEqual([b["status"] for b in report["batches"]], ["ready", "duplicate", "ready"])
        self.assertEqual(report["projectedPosition"], 2)
        self.assertEqual(self.input.read_bytes(), original)
        self.write(edge(1, 2), node(1, 1), node(2, 2), edge(3, 2), node(2**64 - 1, 5))
        report = self.preview()
        self.assertEqual((report["position"], report["projectedPosition"]), (0, 3))
        batches = report["batches"]
        self.assertEqual([b["projectedPosition"] for b in batches], [0, 1, 2, 3, 3])
        self.assertEqual(batches[0]["rejections"][0]["group"], "edge")
        self.assertEqual(batches[-1]["sequence"], 2**64 - 1)
        self.assertEqual(batches[-1]["rejections"][0]["group"], "batch")
        invalid = node(1, 2**64 - 1)
        invalid["edges"] = edge(1, 9)["edges"]
        self.write(dict(sequence=1, nodes=[], edges=[]), invalid, node(1, 7))
        report = self.preview()
        self.assertEqual(report["projectedPosition"], 1)
        self.assertEqual([[e["group"] for e in b["rejections"]] for b in report["batches"]],
                         [["batch"], ["node", "edge"], []])
        with self.assertRaises(PavoError) as caught:
            self.preview(query_steps=1)
        self.assertEqual(caught.exception.stage, "budget")
        self.assertEqual(self.database.read_bytes(), before)

    def test_missing_files_and_bounds_do_not_launch_or_create(self):
        self.write(node(1, 1))
        with patch("pavodb.subprocess.run") as start:
            with self.assertRaises(FileNotFoundError):
                self.preview()
            self.assertFalse(self.database.exists())
            self.database.touch()
            self.input.unlink()
            with self.assertRaises(FileNotFoundError):
                self.preview()
            self.assertFalse(self.input.exists())
            self.write(node(1, 1))
            for db, path in ((":memory:", self.input), (self.database, ":memory:")):
                with self.assertRaises(ValueError):
                    preview_import_series(db, "目录", path, cli=CLI)
            with self.assertRaises(ValueError):
                preview_import_series(self.database, "目录", self.input, cli=":memory:")
            for source in ("", " ", "--write", "bad\nname", "序" * 342):
                with self.assertRaises(ValueError):
                    preview_import_series(self.database, source, self.input, cli=CLI)
            for kwargs in ({"timeout": False}, {"timeout": float("nan")}, {"timeout": 0},
                           {"max_graph_bytes": 2**32 + 1}, {"max_open_records": -1},
                           {"query_steps": 0}, {"query_bytes": True}, {"query_bytes": 2**64}):
                with self.assertRaises((ValueError, TypeError)):
                    self.preview(**kwargs)
            for data in ([], [node(1, 1)] * 65,
                         [dict(sequence=1, nodes=[{}] * 4097, edges=[])],
                         [dict(sequence=1, nodes=[{}] * 4096, edges=[])] * 17):
                self.write(*data)
                with self.assertRaises(ValueError):
                    self.preview()
            for raw in (b" " * (4 * 1024 * 1024 + 1), b'{"batches":[],"batches":[]}'):
                self.input.write_bytes(raw)
                with self.assertRaises(ValueError):
                    self.preview()
            start.assert_not_called()

    def test_rejection_requires_matching_rows_stderr_and_exit(self):
        self.database.touch()
        self.write(node(1, 7))
        err = dict(group="node", row=1, stage="constraint", message="invalid value")
        batch = dict(sequence=1, status="rejected", position=0, projectedPosition=0,
                     inserted=0, updated=0, unchanged=0, rejections=[err])
        report = dict(position=0, projectedPosition=0, batches=[batch])

        def fake(code=1, stderr=REJECTED):
            response = json.dumps(report).encode() + b"\n"
            return subprocess.CompletedProcess([], code, response, stderr)

        with patch("pavodb.subprocess.run") as start:
            start.return_value = fake()
            self.assertEqual(self.preview(), report)
            start.assert_called_once_with(
                [str(Path(CLI).absolute()), "--import-series-preview", str(self.database.absolute()),
                 "--source", "目录", "--input", str(self.input.absolute())],
                stdin=subprocess.DEVNULL, capture_output=True, timeout=120)
            for code, stderr in [(0, b""), (1, b""), (2, REJECTED), (1, REJECTED + b"\n"),
                                 (1, b"pavo: budget: exhausted\n"), (1, REJECTED + b"warning")]:
                start.return_value = fake(code, stderr)
                with self.assertRaises(PavoError):
                    self.preview()
            for errors in ([], [err, err], [dict(err, row=True)], [dict(err, row=2)],
                           [dict(err, group="edge")], [dict(err, group="batch")],
                           [dict(err, message="")], [dict(err, stage="budget")]):
                batch["rejections"] = errors
                start.return_value = fake()
                with self.assertRaises(PavoError):
                    self.preview()

    def test_rejects_truncated_contradictory_and_inexact_reports(self):
        self.database.touch()
        seq = 2**64 - 1
        self.write(node(seq, 1))

        def payload(**items):
            row = dict(sequence=seq, status="ready", position=seq - 1, projectedPosition=seq,
                       inserted=1, updated=0, unchanged=0, rejections=[])
            row.update(items)
            return json.dumps(dict(position=seq - 1, projectedPosition=seq, batches=[row])).encode() + b"\n"

        good = payload()
        with patch("pavodb.subprocess.run") as start:
            start.return_value = subprocess.CompletedProcess([], 0, good[:-1] + b"\r\n", b"")
            self.assertEqual(self.preview()["projectedPosition"], seq)
            malformed = [good[:-1], good + good, good + b"\n", b"{}\n", b"\xff\n",
                         b"\r" + good, b" " * (16 * 1024**2 + 1 - len(good)) + good,
                         good.replace(b'"status"', b'"st\\u0061tus":"ready","status"'),
                         good.replace(b'"batches": [', b'"batches": [null,'),
                         payload(sequence=seq - 1), payload(position=seq), payload(projectedPosition=seq - 1),
                         payload(status="committed"), payload(inserted=True), payload(unchanged=1),
                         payload(updated=0.0), payload(inserted=0, status="duplicate")]
            for raw, code, stderr in ([(raw, 0, b"") for raw in malformed] + [
                    (good, 0, REJECTED), (good, 1, REJECTED), (good, 1, b""),
                    (good, 2, b""), (good, 0, b"\n"), (b"", 1, REJECTED)]):
                start.return_value = subprocess.CompletedProcess([], code, raw, stderr)
                with self.assertRaises(PavoError) as caught:
                    self.preview()
                self.assertEqual(caught.exception.stage, "transport")
            self.write(node(seq, 1), node(seq, 1))
            start.return_value = subprocess.CompletedProcess([], 0, good, b"")
            with self.assertRaises(PavoError):
                self.preview()
            start.side_effect = subprocess.TimeoutExpired([], 1)
            with self.assertRaises(PavoError) as caught:
                self.preview(timeout=1)
            self.assertEqual(caught.exception.stage, "timeout")
