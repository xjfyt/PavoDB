import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

import session_lifetime as life


def records(cache=False):
    info = dict(runId="1" * 32, writerPid=42)
    start = dict(info, kind="writer-v1", cliSha256="b" * 64, platform="linux", seconds=2,
                 interval=1, batch=4, started="2026-12-26T00:00:00+00:00")
    samples = [
        dict(info, kind="sample", elapsedNs=i * life.SECOND, wallNs=i * life.SECOND,
             revision=i * 4, score=life.INITIAL - i * 4, handles=9 - i,
             peakRssBytes=100 + i, fileBytes=512) for i in range(3)]
    if cache:
        start["kind"] = "writer-cache-v1"
        for i, sample in enumerate(samples):
            n = 1 if not i else 2
            sample["statementCache"] = dict(entries=n, misses=n, hits=[0, 16, 33][i],
                                            evictions=0, skipped=0, bytes=1000 * n,
                                            maxEntries=16, maxBytes=2**20)
    end = dict(info, kind="closed", exitCode=0, reopenedScore=life.INITIAL - 8,
               acknowledged=8, cancelled=8, exhausted=8)
    return [start, *samples, end]


def linux_records(cache=False):
    rows = records(cache)
    rows[0].update(kind="writer-cache-v2" if cache else "writer-v2", platform="Linux-test")
    for i, sample in enumerate(rows[1:-1]):
        sample.update(vmHwmBytes=(8, 4, 6)[i] * 1024, peakRssBytes=8192)
    return rows


def payload(rows):
    return b"".join(json.dumps(r).encode() + b"\n" for r in rows)


def check(data):
    return life.verify(io.BytesIO(data), "b" * 64)


class WriterReport(unittest.TestCase):
    def test_pause_runs_from_sample_time_including_report_writes(self):
        now = 100
        times = []
        db, proc, clock = Mock(), Mock(), Mock()
        db._proc = proc
        proc.poll.return_value = None
        db.info.side_effect = [dict(revision=i, audits=1) for i in range(3)]
        clock.perf_counter = lambda: now
        clock.perf_counter_ns = clock.time_ns = lambda: now * life.SECOND

        def advance(seconds):
            nonlocal now
            now += seconds

        def write(**row):
            times.append(row["elapsedNs"])
            if row["revision"] == 1:
                advance(3)

        def exercise(_, i):
            advance(1)
            return i + 1

        clock.sleep.side_effect = advance
        with patch.object(life, "time", clock), patch.object(life.soak, "time", clock), \
                patch.object(life.soak, "sample", return_value=(4, 4096)), \
                patch.object(life, "exercise", side_effect=exercise), \
                patch.object(life.soak, "verify"):
            self.assertEqual(life.run_batches(db, proc, Path(__file__), 10, 10, 1, None, write),
                             (2, False))
        self.assertEqual(times, [0, life.SECOND, 11 * life.SECOND])
        clock.sleep.assert_called_once_with(6)

    def test_cache_counts_follow_the_observed_statements_and_stabilize(self):
        rows = records(cache=True)
        self.assertEqual(check(payload(rows))["statementCache"], rows[-2]["statementCache"])
        for i, key, value in [(1, "misses", True), (1, "hits", 1), (2, "bytes", 999),
                              (2, "hits", 17), (3, "bytes", 2001), (3, "evictions", 1),
                              (3, "entries", 3), (3, "maxBytes", 10), (3, "skipped", 1)]:
            altered = json.loads(json.dumps(rows))
            altered[i]["statementCache"][key] = value
            with self.assertRaises(ValueError):
                check(payload(altered))
        for invalid in [records()[0], dict(rows[0], kind="writer-cache-v3")]:
            with self.assertRaises(ValueError):
                check(payload([invalid, *rows[1:]]))
        del rows[2]["statementCache"]
        with self.assertRaises(ValueError):
            check(payload(rows))

    def test_collect_linux_hwm_keeps_each_counter_and_the_largest_seen(self):
        with patch.object(life.sys, "platform", "linux"):
            self.assertEqual(life.report_kind("writer"), "writer-v2")
            high = 0
            for raw, expected in ((8, 8), (4, 8), (6, 8), (9, 9)):
                sample = life.rss_sample(raw * 1024, high)
                self.assertEqual(sample, dict(vmHwmBytes=raw * 1024, peakRssBytes=expected * 1024))
                high = sample["peakRssBytes"]
            for value in (False, 0, -1, 123, 1.5):
                with self.assertRaises(ValueError):
                    life.rss_sample(value, high)
        with patch.object(life.sys, "platform", "win32"):
            self.assertEqual(life.report_kind("writer"), "writer-v1")
            self.assertEqual(life.rss_sample(4096, 8192), dict(peakRssBytes=4096))

    def test_linux_hwm_counts_adjacent_drops_with_or_without_cache(self):
        for cache in (False, True):
            with self.subTest(cache=cache):
                rows = linux_records(cache)
                summary = check(payload(rows))
                self.assertEqual(summary["status"], "pass")
                self.assertEqual(summary["vmHwmDrops"], 1)
                self.assertEqual(summary["maximum"]["peakRssBytes"], 8192)
                self.assertEqual(summary["last"]["peakRssBytes"], 8192)
                self.assertEqual("statementCache" in summary, cache)
        rows = linux_records(cache=True)
        rows[-2]["statementCache"]["hits"] += 1
        with self.assertRaises(ValueError):
            check(payload(rows))

    def test_writer_v1_keeps_its_monotonic_peak_rule_even_on_linux(self):
        for cache in (False, True):
            rows = records(cache)
            rows[0]["platform"] = "Linux-test"
            self.assertNotIn("vmHwmDrops", check(payload(rows)))
            rows[-2]["peakRssBytes"] = 99
            with self.subTest(cache=cache), self.assertRaises(ValueError):
                check(payload(rows))

    def test_writer_hwm_must_match_the_format_and_all_previous_samples(self):
        for cache in (False, True):
            for i, key, value in [
                    (0, "platform", "Windows-test"), (0, "platform", "Linux"),
                    (0, "kind", "writer-cache-v1" if cache else "writer-v1"),
                    (1, "peakRssBytes", 9216), (2, "peakRssBytes", 4096),
                    (3, "peakRssBytes", 6144), (3, "peakRssBytes", 9216),
                    (2, "vmHwmBytes", 0), (2, "vmHwmBytes", -1024), (2, "vmHwmBytes", True),
                    (2, "vmHwmBytes", 4096.0), (2, "vmHwmBytes", 4097),
                    (3, "vmHwmBytes", 9216)]:
                with self.subTest(cache=cache, i=i, key=key, value=value), self.assertRaises(ValueError):
                    rows = linux_records(cache)
                    rows[i][key] = value
                    check(payload(rows))
            rows = linux_records(cache)
            rows[3].update(vmHwmBytes=9216, peakRssBytes=9216)
            self.assertEqual(check(payload(rows))["maximum"]["peakRssBytes"], 9216)
            del rows[2]["vmHwmBytes"]
            with self.assertRaises(ValueError):
                check(payload(rows))

    def test_stop_needs_one_complete_batch_and_confirmed_reopen(self):
        head, first, sample, tail, closed = records()
        stopped = dict(closed, kind="stopped", stopReason="stop-file", acknowledged=4,
                       cancelled=4, exhausted=4, reopenedScore=life.INITIAL - 4)
        result = check(payload([head, first, sample, stopped]))
        self.assertEqual(result["status"], "stopped")
        self.assertEqual(result["elapsedSeconds"], 1)
        self.assertEqual(result["acknowledged"], 4)
        for bad in [
                [head, first, dict(stopped, acknowledged=0, cancelled=0, exhausted=0,
                                  reopenedScore=life.INITIAL)],
                [head, first, sample, stopped, closed],
                [head, first, sample, stopped, tail],
                [head, first, sample, dict(stopped, reopenedScore=life.INITIAL)],
                [head, first, sample, dict(stopped, acknowledged=3)],
                [head, first, sample, dict(stopped, exitCode=-1)],
                [head, first, sample, dict(stopped, stopReason="")],
                [head, first, sample, dict(stopped, kind="closed")],
                [head, first, sample, tail, dict(closed, kind="stopped")]]:
            with self.assertRaises(ValueError):
                check(payload(bad))
        stop_late = dict(closed, kind="stopped", stopReason="stop-file")
        self.assertEqual(check(payload([head, first, sample, tail, stop_late]))["status"], "stopped")

    def test_stop_failure_and_missing_close_are_distinct(self):
        r = records()
        stopped = dict(r[-1], kind="stopped", stopReason="stop-file")
        failed = {k: r[0][k] for k in ("runId", "writerPid")}
        failed.update(kind="failed", error="RuntimeError")
        with tempfile.TemporaryDirectory() as root:
            report = Path(root) / "writer.jsonl"
            args = ["--verify", "--cli", __file__, "--report", str(report)]
            for ending, code, status in [([stopped], 3, "stopped"), ([failed], 1, "fail"),
                                         ([], 1, "incomplete")]:
                report.write_bytes(payload(r[:-1] + ending))
                with patch.object(life, "fingerprint", return_value="b" * 64), \
                        patch.object(life, "run", side_effect=AssertionError), \
                        patch("sys.stdout", new_callable=io.StringIO) as output:
                    self.assertEqual(life.main(args), code)
                    self.assertEqual(json.loads(output.getvalue())["status"], status)
            with self.assertRaises(SystemExit), patch("sys.stderr", new_callable=io.StringIO):
                life.main(args + ["--stop-file", str(report)])
        for bad in ([failed, stopped], [failed, failed], [dict(failed, error="")]):
            with self.assertRaises(ValueError):
                check(payload(r[:-1] + bad))

    def test_stop_does_not_mask_failed_cleanup(self):
        with tempfile.TemporaryDirectory() as root:
            for code in (0, 1):
                report = Path(root) / f"writer-{code}.jsonl"
                with patch.object(life, "DiskSession") as session, patch.object(life, "seed"), \
                        patch.object(life.soak, "verify"), \
                        patch.object(life, "run_batches", return_value=(4, True)), \
                        patch.object(life.soak, "verify_reader", side_effect=RuntimeError) as reader:
                    writer = session.return_value.__enter__.return_value._proc
                    writer.pid = 11
                    writer.returncode = code
                    with self.assertRaises((RuntimeError, ValueError)):
                        life.run(Path(__file__), report, 60, 1, 4)
                    self.assertEqual(reader.call_count, int(code == 0))
                with report.open("rb") as stream:
                    result = life.verify(stream, life.fingerprint(Path(__file__)))
                self.assertEqual(result["status"], "fail")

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
                        data.replace(b'{', b'{"kind":"x",', 1), b"x" * (life.MAX_LINE + 1),
                        data.replace(b'"linux"', b'"\\ud800"'), data.replace(b'"linux"', b'1e999')]:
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

    def test_first_batch_within_one_wall_clock_tick(self):
        tick = life.SECOND // 20
        for build in (records, linux_records):
            for cache in (False, True):
                r = build(cache)
                with self.subTest(kind=r[0]["kind"]):
                    r[2].update(elapsedNs=tick, wallNs=0)
                    self.assertEqual(check(payload(r))["acknowledged"], 8)
                    r[2]["elapsedNs"] += 1
                    with self.assertRaisesRegex(ValueError, "invalid sample time"):
                        check(payload(r))
                    r[2]["wallNs"] = 1
                    self.assertEqual(check(payload(r))["samples"], 3)

    def test_short_final_wait_requires_wall_progress_after_50_ms(self):
        for build in (records, linux_records):
            for cache in (False, True):
                r = build(cache)
                with self.subTest(kind=r[0]["kind"]):
                    before = r[3]["elapsedNs"] - life.SECOND // 20
                    r[2].update(elapsedNs=before, wallNs=before)
                    r[3]["wallNs"] = before
                    self.assertEqual(check(payload(r))["elapsedSeconds"], 2)
                    r[3]["wallNs"] = before - 1
                    with self.assertRaisesRegex(ValueError, "invalid sample time"):
                        check(payload(r))
                    r[3]["wallNs"] = before
                    r[3]["elapsedNs"] += 1
                    with self.assertRaisesRegex(ValueError, "invalid sample time"):
                        check(payload(r))
                    r[-1].update(kind="stopped", stopReason="stop-file")
                    with self.assertRaisesRegex(ValueError, "invalid sample time"):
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
            output = Path(root) / "new"
            for marker in (path, output):
                with self.assertRaises(ValueError), patch.object(life, "seed", side_effect=AssertionError):
                    life.run(Path(__file__), output, 1, 1, 1, stop_file=marker)
                self.assertFalse(output.exists())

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

    @unittest.skipUnless(os.environ.get("PAVO_CLI") and sys.platform in ("win32", "linux"),
                         "requires PAVO_CLI and native process counters")
    def test_live_stop_during_first_write_finishes_batch_and_checks_data(self):
        cli = Path(os.environ["PAVO_CLI"]).resolve(strict=True)
        real_sample = life.soak.sample
        for recovery in (True, False):
            with self.subTest(recovery=recovery), tempfile.TemporaryDirectory() as root:
                report, marker = Path(root) / "new.jsonl", Path(root) / "request"
                args = ["--cli", str(cli), "--report", str(report), "--seconds", "10",
                        "--batch", "2", "--stop-file", str(marker)]

                def sample(proc):
                    marker.touch(exist_ok=True)
                    return real_sample(proc)

                # The writer samples before batch 1 and the recovery drill after write 1.
                with patch.object(life.soak, "sample", side_effect=sample), \
                        patch("sys.stdout", new_callable=io.StringIO) as out:
                    if recovery:
                        code = life.soak.main([*args, "--lost-receipt"])
                    else:
                        code = life.main([*args, "--statement-cache"])
                    self.assertEqual(code, 3)
                    summary = json.loads(out.getvalue())
                self.assertEqual(summary["status"], "stopped")
                self.assertEqual(summary["acknowledged"], 2)
                self.assertTrue(marker.is_file())
                if recovery:
                    self.assertEqual(summary["backups"], 1)
                    self.assertEqual(summary["unconfirmedOld"] + summary["unconfirmedNew"], 1)
                    self.assertFalse(summary["completed24h"])
                else:
                    self.assertEqual(summary["samples"], 2)
                    self.assertEqual(summary["cancelled"], 2)
                    self.assertEqual(summary["exhausted"], 2)
                    self.assertEqual(summary["statementCache"]["hits"], 8)
                    self.assertEqual(summary["statementCache"]["misses"], 2)


if __name__ == "__main__":
    unittest.main()
