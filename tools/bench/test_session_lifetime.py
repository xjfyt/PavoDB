import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import session_lifetime as life


def records():
    info = dict(runId="1" * 32, writerPid=42)
    start = dict(info, kind="writer-v1", cliSha256="b" * 64, platform="linux", seconds=2,
                 interval=1, batch=4, started="2026-12-26T00:00:00+00:00")
    samples = [
        dict(info, kind="sample", elapsedNs=i * life.SECOND, wallNs=i * life.SECOND,
             revision=i * 4, score=life.INITIAL - i * 4, handles=9 - i,
             peakRssBytes=100 + i, fileBytes=512) for i in range(3)]
    end = dict(info, kind="closed", exitCode=0, reopenedScore=life.INITIAL - 8,
               acknowledged=8, cancelled=8, exhausted=8)
    return [start, *samples, end]


def payload(rows):
    return b"".join(json.dumps(r).encode() + b"\n" for r in rows)


def check(data):
    return life.verify(io.BytesIO(data), "b" * 64)


class WriterReport(unittest.TestCase):
    def test_separate_first_last_and_high_water_values(self):
        summary = check(payload(records()))
        self.assertEqual(summary["samples"], 3)
        self.assertEqual(summary["acknowledged"], 8)
        self.assertEqual(summary["first"]["peakRssBytes"], 100)
        self.assertEqual(summary["last"]["handles"], 7)
        self.assertEqual(summary["maximum"], dict(handles=9, peakRssBytes=102, fileBytes=512))

    def test_reject_mixed_and_incomplete_logs(self):
        r = records()
        data = payload(r)
        for content in [b"", data[:-1], data + data, payload(r[:-1]), payload(r[1:]),
                        payload([*r[:2], *r[3:]]), payload([*r[:3], *r[2:]]),
                        data.replace(b'{', b'{"kind":"x",', 1), b"x" * (life.MAX_LINE + 1)]:
            with self.assertRaises(ValueError):
                check(content)

    def test_bad_identity_counters_time_and_receipts(self):
        for i, key, value in [
                (0, "cliSha256", "c" * 64), (0, "seconds", 3), (0, "interval", True),
                (0, "seconds", 1), (0, "batch", 0), (1, "wallNs", 1), (2, "writerPid", 41),
                (3, "runId", "2" * 32), (0, "platform", "  "),
                (2, "wallNs", 19 * life.SECOND), (3, "wallNs", 0), (2, "score", life.INITIAL),
                (2, "elapsedNs", 0),
                (3, "peakRssBytes", 1), (3, "handles", 0), (2, "fileBytes", float("nan")),
                (4, "exitCode", False), (4, "reopenedScore", 0), (4, "cancelled", 7),
                (4, "acknowledged", 7), (4, "exhausted", 0), (4, "unknown", 9)]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                r = records()
                r[i][key] = value
                check(payload(r))

    def test_pause_after_first_batch_and_short_final_wait(self):
        r = records()
        r[0].update(seconds=3, interval=2)
        r[2].update(wallNs=2 * life.SECOND, elapsedNs=2 * life.SECOND)
        r[3].update(wallNs=3 * life.SECOND, elapsedNs=3 * life.SECOND)
        self.assertEqual(check(payload(r))["elapsedSeconds"], 3)
        # Keep the same final counts but insert an extra write batch with no pause.
        r.insert(2, dict(r[2], wallNs=life.SECOND, elapsedNs=life.SECOND))
        r[3].update(revision=8, score=life.INITIAL - 8)
        r[4].update(revision=12, score=life.INITIAL - 12)
        r[5].update(acknowledged=12, cancelled=12, exhausted=12, reopenedScore=life.INITIAL - 12)
        with self.assertRaisesRegex(ValueError, "missing or delayed"):
            check(payload(r))

    def test_invalid_pid_even_when_consistent(self):
        for pid in [0, 2**32, True]:
            r = records()
            for row in r:
                row["writerPid"] = pid
            with self.subTest(pid=pid), self.assertRaisesRegex(ValueError, "writer identity"):
                check(payload(r))

    def test_first_and_final_delay_use_actual_pause(self):
        r = records()
        r[0].update(seconds=61, interval=60)
        # No wait for the first batch, only one second left before the last.
        def set_time(sample, ns):
            sample.update(elapsedNs=ns, wallNs=ns)

        set_time(r[2], 60 * life.SECOND)
        set_time(r[3], 121 * life.SECOND)
        self.assertEqual(check(payload(r))["elapsedSeconds"], 121)
        set_time(r[3], 121 * life.SECOND + 1)
        with self.assertRaisesRegex(ValueError, "missing or delayed"):
            check(payload(r))
        set_time(r[2], 60 * life.SECOND + 1)
        set_time(r[3], 61 * life.SECOND)
        with self.assertRaisesRegex(ValueError, "missing or delayed"):
            check(payload(r))

    def test_invalid_load_never_starts_writer(self):
        for limits in [(0, 1, 1), (5, 0, 1), (5, 1, 129), (604801, 1, 1)]:
            with self.assertRaises(ValueError):
                life.check_limits(*limits)

    def test_exclusive_output(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "existing"
            path.write_bytes(b"keep")
            with self.assertRaises(FileExistsError):
                life.run(Path(__file__), path, 1, 1, 1)
            self.assertEqual(path.read_bytes(), b"keep")

    def test_verify_mode_never_starts_cli(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "input"
            path.write_bytes(payload(records()))
            with patch.object(life, "fingerprint", return_value="b" * 64), \
                    patch.object(life, "run", side_effect=AssertionError), \
                    patch("sys.stdout", new_callable=io.StringIO) as output:
                self.assertEqual(life.main(["--verify", "--cli", __file__, "--report", str(path)]), 0)
                self.assertEqual(json.loads(output.getvalue())["acknowledged"], 8)

    @unittest.skipUnless(os.environ.get("PAVO_CLI") and sys.platform in ("win32", "linux"),
                         "requires PAVO_CLI and native process counters")
    def test_live_clean_close_and_reopen(self):
        cli = Path(os.environ["PAVO_CLI"]).resolve(strict=True)
        with tempfile.TemporaryDirectory() as root:
            report = Path(root) / "writer.jsonl"
            life.run(cli, report, 1, 1, 2)
            with report.open("rb") as source:
                result = life.verify(source, life.fingerprint(cli))
            self.assertGreaterEqual(result["acknowledged"], 2)
            self.assertGreaterEqual(result["elapsedSeconds"], 1)


if __name__ == "__main__":
    unittest.main()
