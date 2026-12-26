import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import profile_report as report
from profile_page import SCRIPT, STYLE, digest

PRIVATE = "unused-name</script><script>window.BAD=true</script>"
ROOT = dict(operator="NodeScan", detail=PRIVATE, calls=1, estimatedReads=8, actualReads=2,
            nodeRecords=2, edgeRecords=0)
PROJECT = dict(operator="NodeProjection", detail="", calls=None, estimatedReads=None,
               actualReads=None, nodeRecords=None, edgeRecords=None)
BATCH = dict(columns=[PRIVATE], rows=[[PRIVATE]])
PAGE = dict(BATCH, type="batch")
TIMING = dict(firstRowNs=9, lastRowNs=12, elapsedNs=17, consumerNs=5)
READ = dict(complete=True, rows=2, batches=2, matchedRows=2, operators=[ROOT, PROJECT],
            timing=TIMING, steps=9, bytes=142)
DONE = dict(type="done", revision=0, profile=READ)
CANCEL = dict(type="error", code="cancelled", message=PRIVATE, profile=dict(READ, complete=False))
AUDIT = dict(nodes=3, edges=2, primaryKeys=3, propertyKeys=0, outgoingKeys=2, incomingKeys=2,
             endpointChecks=3, endpointHits=2, denseEdges=0, packedEdges=1, wideEdges=1, directEdges=0,
             nodePassNs=4, edgePassNs=50, finishNs=3, auditNs=68, openNs=99)
INFO = dict(type="done", revision=0, nodes=3, edges=2, audits=1, openAudit=AUDIT)
VERIFY = dict(operation="verify", ok=True, openAudit=AUDIT)
FINAL = dict(complete=True, rowCount=2, batchCount=2, profile=READ, openNs=12_000)
SINGLE = dict(BATCH, openNs=11, profile=dict(READ, rows=1, batches=1, timing=None))


class OfflineReport(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.output = self.root / "report.html"
        self.index = 0

    def source(self, *frames):
        self.index += 1
        path = self.root / f"input-secret-{self.index}.jsonl"
        path.write_bytes(b"".join(f if isinstance(f, bytes) else (json.dumps(f) + "\n").encode()
                                  for f in frames))
        return path

    def test_two_page_cancel_retry_and_audit_once_per_owner(self):
        path = self.source(INFO, PAGE, PAGE, CANCEL, PAGE, PAGE, DONE, INFO,
                           dict(type="done", revision=1, changed=2, encodedBytes=31),
                           PAGE, dict(type="done", revision=1),
                           dict(type="error", code="storage", message=PRIVATE, commitUnknown=True))
        items = report.entries([path])
        self.assertEqual([i["status"] for i in items], ["audit", "cancelled", "complete"])
        self.assertNotIn("revision", items[1])
        self.assertEqual(items[1]["received"], 2)
        self.assertNotIn("unused-name", str(items))
        report.main([str(path), "--output", str(self.output)])
        page = self.output.read_text("utf-8")
        for text in ("已取消", "丢弃临时结果", "修订 0", "开库审计", "NodeScan", "每次 8",
                     "default-src 'none'", digest(SCRIPT), digest(STYLE)):
            self.assertIn(text, page)
        for text in ("input-secret", "unused-name", "window.BAD", "commitUnknown", "修订 1",
                     "https:", "http:", "innerHTML", "unsafe-inline"):
            self.assertNotIn(text, page)
        with self.assertRaises(FileExistsError):
            report.generate([path], self.output)
        self.assertEqual(page, self.output.read_text("utf-8"))

    def test_independent_sources_keep_wide_counts_and_misses(self):
        empty = dict(columns=["x"], rows=[], openNs=1, profile=dict(
            READ, timing=dict(TIMING, firstRowNs=None, lastRowNs=None), matchedRows=0,
            rows=0, batches=1, bytes=2**64-1))
        paths = [self.source(SINGLE), self.source(BATCH, BATCH, FINAL), self.source(VERIFY),
                 self.source(PAGE, PAGE), self.source(empty)]
        items = report.entries(paths)
        self.assertEqual([i["status"] for i in items],
                         ["complete", "complete", "audit", "interrupted", "complete"])
        self.assertEqual(items[3], dict(source=4, status="interrupted", received=2, pages=2))
        report.generate(paths, self.output)
        page = self.output.read_text("utf-8")
        for text in ("分页中断", "未采集逐行时间", "18,446,744,073,709,551,615", "12 μs"):
            self.assertIn(text, page)

    def test_unfinished_and_failed_are_not_successes(self):
        error = dict(code="budget", message=PRIVATE, profile=dict(READ, complete=False))
        raw = ("pavo: " + json.dumps(error) + "\r\n").encode()
        paths = [self.source(BATCH, BATCH, raw), self.source(PAGE, dict(error, type="error")),
                 self.source(PAGE), self.source(dict(type="error", code="bind", message=PRIVATE,
                                                     profile=dict(READ, complete=False, operators=[],
                                                                  rows=0, batches=0, timing=None)))]
        items = report.entries(paths)
        self.assertEqual([i["status"] for i in items], ["budget", "budget", "interrupted", "error"])
        self.assertEqual((items[1]["received"], items[1]["rows"]), (1, 2))
        for value in [57, False]:
            diagnostic = ("pavo: " + json.dumps(dict(error, openNs=value)) + "\n").encode()
            source = self.source(BATCH, BATCH, diagnostic)
            if value is False:
                with self.assertRaises(ValueError):
                    report.entries([source])
            else:
                self.assertEqual(report.entries([source])[0]["openNs"], value)
        self.assertNotIn("unused-name", report.render(items))

    def test_two_hops_and_unestimated_ranges(self):
        first = dict(ROOT, operator="PrimaryKeySeek", estimatedReads=1, actualReads=1, nodeRecords=1)
        hop = dict(ROOT, operator="AdjacencySeek", detail="out", estimatedReads=None, edgeRecords=2)
        tail = dict(hop, detail="in", calls=2)
        ops = [first, hop, tail, PROJECT, dict(PROJECT, operator="TopK"), dict(PROJECT, operator="Slice")]
        profiled = dict(DONE, profile=dict(READ, operators=ops))
        page = report.render(report.entries([self.source(PAGE, PAGE, profiled)]))
        for label in ("AdjacencySeek · 入边", "AdjacencySeek · 出边", "每次 1", "TopK", "Slice"):
            self.assertIn(label, page)
        for change in [dict(detail=PRIVATE), dict(estimatedReads=1), dict(calls=None)]:
            broken = [first, hop, dict(tail, **change), PROJECT]
            with self.assertRaises(ValueError):
                report.entries([self.source(PAGE, PAGE, dict(DONE, profile=dict(READ, operators=broken)))])

    def test_reject_missing_or_conflicting_terminal_data(self):
        for frames in [(DONE,), (PAGE, DONE), (PAGE, CANCEL), (PAGE, PAGE, dict(CANCEL, profile=READ)),
                       (PAGE, PAGE, dict(DONE, revision=False)), (PAGE, PAGE, dict(DONE, code="budget")),
                       (PAGE, PAGE, dict(DONE, changed=1)), (PAGE, INFO),
                       (PAGE, dict(PAGE, columns=["x"]), DONE), (PAGE, dict(PAGE, rows=[]), DONE),
                       (PAGE, dict(PAGE, rows=[[1, 2]]), DONE), (BATCH, BATCH, dict(FINAL, rowCount=1)),
                       (BATCH, BATCH, dict(FINAL, complete=1)), (PAGE, BATCH, FINAL), (SINGLE, SINGLE),
                       (VERIFY, INFO), (dict(VERIFY, ok=False),), (INFO, dict(INFO, audits=True)),
                       (INFO, dict(INFO, openAudit=dict(AUDIT, openNs=111))),
                       (dict(VERIFY, openAudit=dict(AUDIT, edgePassNs=67)),),
                       (dict(VERIFY, openAudit=dict(AUDIT, endpointHits=4)),),
                       (dict(VERIFY, openAudit=dict(AUDIT, packedEdges=2)),)]:
            with self.subTest(frames=frames), self.assertRaises(ValueError):
                report.generate([self.source(*frames)], self.output)
            self.assertFalse(self.output.exists())
        for bad in [dict(steps=True), dict(bytes=-1), dict(batches=2.0), dict(complete=1),
                    dict(operators=[]), dict(operators=[dict(ROOT, operator=PRIVATE), PROJECT]),
                    dict(operators=[dict(ROOT, edgeRecords=None), PROJECT]),
                    dict(operators=[ROOT, dict(PROJECT, calls=0)]),
                    dict(timing=dict(TIMING, elapsedNs=8)), dict(timing=dict(TIMING, consumerNs=18)),
                    dict(timing=dict(TIMING, firstRowNs=None)), dict(steps=2**64)]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                report.entries([self.source(PAGE, PAGE, dict(DONE, profile=dict(READ, **bad)))])

    def test_bounded_strict_json_no_echo_and_no_cross_file_join(self):
        for raw in [b"", b"\xff\n", b'{"x":3,"x":4}\n', b'{"x":NaN}\n',
                    json.dumps(SINGLE).encode(), b'{"unused-name":INVALID}\n']:
            with self.assertRaises(ValueError) as error:
                report.entries([self.source(raw)])
            self.assertNotIn("unused-name", str(error.exception))
        with self.assertRaises(ValueError):
            report.entries([self.source(PAGE, PAGE), self.source(DONE)])
        path = self.source(SINGLE)
        for key in ("MAX_FRAME", "MAX_TOTAL", "MAX_FILES", "MAX_REPORTS"):
            with patch.object(report, key, 1), self.assertRaises(ValueError):
                report.entries([path, path])


if __name__ == "__main__":
    unittest.main()
