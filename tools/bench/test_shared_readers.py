import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import shared_readers as shared


def records():
    common = dict(runId="1" * 32, readerPids=[41, 42])
    digest = "a" * 64
    header = dict(common, kind="shared-readers-v1", fileSha256=digest, cliSha256="b" * 64,
                  seconds=3, interval=2, started="2026-12-27T00:00:00+00:00", platform="linux")
    samples = []
    for n, second in enumerate((0, 1, 3)):
        readers = []
        for i in range(2):
            entries = 1 if not n else 2
            stats = dict(entries=entries, misses=entries, hits=[0, 4, 9][n],
                         evictions=0, skipped=0, bytes=1000 * entries, maxEntries=16, maxBytes=2**20)
            readers.append(dict(handles=[5, 8, 6][n] + i, peakRssBytes=100 + i + n,
                                statementCache=stats, splitHits=[0, 1 + i, 6 + i][n]))
        ns = second * shared.SECOND
        samples.append(dict(common, kind="sample", elapsedNs=ns, wallNs=ns, fileSha256=digest,
                            round=n, readers=readers))
    end = dict(common, kind="closed", fileSha256=digest, reopenedScore=shared.INITIAL,
               exitCodes=[0, 0], cancelled=4, exhausted=4)
    return [header, *samples, end]


def payload(rows):
    return b"".join(json.dumps(r).encode() + b"\n" for r in rows)


def check(rows):
    return shared.verify(io.BytesIO(payload(rows)), "b" * 64)


class ReaderReport(unittest.TestCase):
    def test_summary_keeps_both_peaks_and_final_cache(self):
        summary = check(records())
        self.assertEqual(summary["status"], "pass")
        self.assertEqual(summary["elapsedSeconds"], 3)
        self.assertEqual(summary["samples"], 3)
        self.assertEqual(summary["rounds"], 2)
        self.assertEqual(summary["cancelled"], 4)
        self.assertEqual(summary["exhausted"], 4)
        self.assertEqual(summary["readerPids"], [41, 42])
        self.assertEqual(summary["maximum"], [dict(handles=8, peakRssBytes=102),
                                              dict(handles=9, peakRssBytes=103)])
        self.assertEqual(summary["first"][0]["handles"], 5)
        self.assertEqual(summary["last"][1]["handles"], 7)
        self.assertEqual(summary["last"][0]["statementCache"]["hits"], 9)

    def test_reject_invalid_or_mixed_streams(self):
        rows = records()
        data = payload(rows)
        for bad in [b"", data[:-1], payload(rows[1:]), payload(rows[:-1]),
                    payload([*rows[:2], *rows[3:]]), payload([*rows[:3], *rows[2:]]),
                    data + data, b"x" * (shared.MAX_LINE + 1) + b"\n",
                    data.replace(b'"hits":', b'"h\\u0069ts":0,"hits":', 1),
                    data.replace(b'"linux"', b'"\\ud800"'), data.replace(b'"linux"', b'1e999')]:
            with self.assertRaises(ValueError):
                shared.verify(io.BytesIO(bad), "b" * 64)
        for pair in [[0, 42], [41, 41], [True, 42], [41, 2**32], [41], "41,42"]:
            with self.subTest(pair=pair), self.assertRaises(ValueError):
                check([dict(r, readerPids=pair) for r in rows])

    def test_first_round_within_one_coarse_wall_tick(self):
        rows = records()
        rows[2].update(elapsedNs=1_000_000, wallNs=0)
        self.assertEqual(check(rows)["status"], "pass")
        rows[2]["elapsedNs"] = shared.SECOND
        with self.assertRaises(ValueError):
            check(rows)

    def test_identity_clock_and_close(self):
        for i, key, value in [
                (0, "cliSha256", "c" * 64), (0, "started", "yesterday"), (0, "interval", False),
                (0, "seconds", 1), (0, "seconds", 4), (0, "platform", " "), (1, "wallNs", 1),
                (2, "fileSha256", "c" * 64), (2, "readerPids", [41, 43]), (2, "round", True),
                (2, "elapsedNs", 0), (3, "readerPids", [42, 41]), (3, "wallNs", 1),
                (3, "wallNs", 10**11), (3, "runId", "0" * 32), (3, "readers", []),
                (4, "exitCodes", [0, False]), (4, "exitCodes", [1, 0]), (4, "cancelled", 2),
                (4, "exhausted", 3), (4, "readerPids", [41, 42.0]), (4, "fileSha256", "d" * 64),
                (4, "reopenedScore", 0), (4, "unexpected", 1)]:
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                rows = records()
                rows[i][key] = value
                check(rows)
        for seconds in (1.5, 64):
            with self.subTest(seconds=seconds), self.assertRaisesRegex(ValueError, "delayed round"):
                rows = records()
                ns = int(seconds * shared.SECOND)
                rows[3].update(elapsedNs=ns, wallNs=ns)
                check(rows)

    def test_per_reader_counters_and_cache_must_agree(self):
        for i, side, key, value in [
                (1, 1, "handles", 0), (1, 0, "splitHits", False), (2, 1, "splitHits", 1),
                (2, 0, "splitHits", 2), (2, 1, "peakRssBytes", 90), (2, 1, "entries", 1),
                (2, 1, "hits", 8), (2, 0, "skipped", True), (3, 0, "misses", 3),
                (3, 1, "bytes", 2001), (3, 0, "evictions", 1), (3, 1, "maxEntries", 1)]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                rows = records()
                item = rows[i]["readers"][side]
                (item if key in item else item["statementCache"])[key] = value
                check(rows)

    def test_verify_never_runs_cli_and_distinguishes_stops(self):
        header, first, sample, last, end = records()
        prefix = [header, first, sample]
        stop = dict(end, kind="stopped", stopReason="stop-file", cancelled=2, exhausted=2)
        fail = dict(kind="failed", error="ValueError", runId=header["runId"],
                    readerPids=header["readerPids"])
        for rows in [[header, first, stop], [*prefix, dict(stop, stopReason="")],
                     [*prefix, dict(stop, exitCodes=[0, 1])], [*prefix, dict(stop, kind="closed")],
                     [*prefix, fail, stop], [*prefix, stop, last, end]]:
            with self.assertRaises(ValueError):
                check(rows)
        with tempfile.TemporaryDirectory() as root:
            report = Path(root) / "report"
            args = ["--cli", __file__, "--report", str(report), "--verify"]
            for ending, code, status in [([stop], 3, "stopped"), ([fail], 1, "fail"),
                                         ([], 1, "incomplete"), ([last, end], 0, "pass")]:
                report.write_bytes(payload(prefix + ending))
                with patch.object(shared, "run", side_effect=AssertionError), \
                        patch.object(shared, "fingerprint", return_value="b" * 64), \
                        patch("sys.stdout", new_callable=io.StringIO) as out:
                    self.assertEqual(shared.main(args), code)
                    self.assertEqual(json.loads(out.getvalue())["status"], status)
            with self.assertRaises(SystemExit), patch("sys.stderr", new_callable=io.StringIO):
                shared.main(args + ["--seconds", "10"])

    def test_output_and_marker_must_be_new_and_distinct(self):
        with tempfile.TemporaryDirectory() as root, \
                patch.object(shared, "seed", side_effect=AssertionError):
            old, path = Path(root) / "old", Path(root) / "new"
            old.write_bytes(b"keep")
            with self.assertRaises(FileExistsError):
                shared.run(Path(__file__), old, 1, 1)
            self.assertEqual(old.read_bytes(), b"keep")
            for marker in (old, path):
                with self.assertRaises(ValueError):
                    shared.run(Path(__file__), path, 1, 1, stop_file=marker)
                self.assertFalse(path.exists())

    @unittest.skipUnless(os.environ.get("PAVO_CLI") and sys.platform in ("win32", "linux"),
                         "requires PAVO_CLI and native process counters")
    def test_live_both_roles_close_stop_and_reopen_failure(self):
        cli = Path(os.environ["PAVO_CLI"]).resolve(strict=True)
        real_exercise = shared.exercise
        for mode in ("pass", "stopped", "fail"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as root:
                report, marker = Path(root) / "report", Path(root) / "stop"
                order = []

                def exercise(a, b):
                    order.append(a._proc.pid)
                    if mode != "pass":
                        marker.touch(exist_ok=True)
                    real_exercise(a, b)

                with patch.object(shared, "exercise", side_effect=exercise):
                    if mode == "fail":
                        with patch.object(shared.soak, "verify_reader", side_effect=RuntimeError), \
                                self.assertRaises(RuntimeError):
                            shared.run(cli, report, 20, 2, stop_file=marker)
                    else:
                        shared.run(cli, report, 1 if mode == "pass" else 20, 2, stop_file=marker)
                with report.open("rb") as stream:
                    result = shared.verify(stream, shared.fingerprint(cli))
                self.assertEqual(result["status"], mode)
                self.assertEqual(order, result["readerPids"] * (result["samples"] - 1))
                if mode == "pass":
                    self.assertGreaterEqual(result["elapsedSeconds"], 1)
                else:
                    self.assertEqual(result["samples"], 2)


if __name__ == "__main__":
    unittest.main()
