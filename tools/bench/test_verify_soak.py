"""Synthetic protocol tests only. No sleep, storage or real endurance claim."""
import contextlib
import copy
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import soak
from verify_soak import DAY, MAX_LINE, main, score_pair, verify


DIGEST = hashlib.sha256(b"candidate").hexdigest()


def records(duration=210, lost=True, legacy=False):
    head = dict(status="running", platform="test", started="2026-01-01T00:00:00+00:00",
                binarySha256=DIGEST, requestedSeconds=duration, batch=2, pauseSeconds=30,
                elapsedSeconds=0, maxHandles=0, maxDiskBytes=0, maxPeakRssBytes=0, acknowledged=0,
                cancelled=0, disconnects=0, backups=0, slowestRecoverySeconds=0, completed24h=False,
                longestCycleSeconds=0)
    if not legacy:
        head.update(schemaVersion=2, runId="1" * 32, lostReceipt=lost, driverPid=100,
                    unconfirmedOld=0, unconfirmedNew=0, cycle=None, wallSeconds=0)
    yield head
    seq, elapsed = 0, 0
    while elapsed < duration:
        start = min(duration, elapsed + 30) if seq else 0
        elapsed = start + 90
        seq += 1
        n = seq // 2 if lost else 0
        row = dict(head, elapsedSeconds=elapsed, acknowledged=seq * 2, cancelled=seq * 2,
                   disconnects=seq * (2 if lost else 1), backups=seq, maxHandles=10,
                   maxPeakRssBytes=4096, maxDiskBytes=8192, slowestRecoverySeconds=1,
                   longestCycleSeconds=90)
        if not legacy:
            cycle = dict(sequence=seq, startedSeconds=start, writerPid=1000 + seq, recoverySeconds=1,
                         verifiedScore=2**63 - 1 - seq * 2, scores=score_pair(n), handles=10,
                         peakRssBytes=4096, diskBytes=8192, probePid=None, probeRecoverySeconds=None,
                         outcome=None)
            if lost:
                cycle.update(outcome="old" if seq % 2 else "new", probePid=2000 + seq,
                             probeRecoverySeconds=0.5)
            row.update(cycle=cycle, wallSeconds=elapsed, unconfirmedOld=seq - n if lost else 0,
                       unconfirmedNew=n)
        yield row
    final = dict(row, status="pass", completed24h=duration >= DAY)
    if not legacy:
        final.update(cycle=None)
    yield final


def encode(rows):
    return b"".join(json.dumps(row).encode() + b"\n" for row in rows)


def audit(rows):
    return verify(io.BytesIO(encode(rows)))


class SoakEvidence(unittest.TestCase):
    def test_linux_peak_ignores_non_utf8_process_names(self):
        status = b"Name:\tgraph\xe5\x9b\nVmRSS:\t17 kB\nVmHWM:\t  513 kB\n"
        self.assertEqual(soak.linux_peak_rss(status), 513 * 1024)
        for invalid in [b"", b"VmRSS:\t123 kB", b"VmHWM:", b"VmHWM: -1 kB",
                        b"VmHWM: 120", b"VmHWM: 1 MB", b"VmHWM: \xff kB"]:
            with self.subTest(status=invalid), self.assertRaisesRegex(RuntimeError, "VmHWM"):
                soak.linux_peak_rss(invalid)

    def test_short_and_duration_boundary(self):
        for lost in (True, False):
            short = audit(records(lost=lost))
            self.assertEqual(short["status"], "pass")
            self.assertFalse(short["completed24h"])
            self.assertEqual(short["acknowledged"], 4)
            self.assertEqual(short["unconfirmedNew"], int(lost))
            self.assertEqual(short["unconfirmedOld"], int(lost))
        # The last cycle passes the day mark in each case. The requested
        # horizon and the recorded evidence must both reach the target.
        self.assertFalse(audit(records(DAY - 1))["completed24h"])
        self.assertTrue(audit(records(DAY))["completed24h"])
        legacy = audit(records(DAY, lost=False, legacy=True))
        self.assertEqual(legacy["schemaVersion"], 1)
        self.assertFalse(legacy["completed24h"])

    def test_partial_failed_and_reordered_streams(self):
        a, b, c, d = records()
        for prefix in ([a], [a, b], [a, b, c]):
            result = audit(prefix)
            self.assertEqual(result["status"], "incomplete")
            self.assertFalse(result["completed24h"])
        failed = dict(d, status="fail", error="TimeoutError", cancelled=5)
        self.assertEqual(audit([a, b, c, failed])["status"], "fail")
        for bad in ([], [a, d], [a, c, d], [b, c, d], [a, b, d], [a, c, b, d],
                    [a, b, b, c, d], [a, b, c, d, d], [a, b, failed, c, d]):
            with self.subTest(length=len(bad)), self.assertRaises(ValueError):
                audit(bad)

    def test_mutated_head_aggregates_and_cycle(self):
        rows = list(records())
        changes = [
            (0, "batch", True), (0, "requestedSeconds", 210.0), (0, "driverPid", 0),
            (0, "schemaVersion", 3), (0, "started", "2025-01-01"),
            (1, "batch", 3), (1, "binarySha256", "b" * 64), (1, "runId", "2" * 32),
            (1, "driverPid", 101), (1, "elapsedSeconds", float("nan")), (1, "pauseSeconds", 1),
            (1, "wallSeconds", 97), (1, "maxHandles", 11), (1, "maxPeakRssBytes", True),
            (1, "backups", True), (1, "acknowledged", 3), (1, "cancelled", 1),
            (2, "elapsedSeconds", 89), (2, "disconnects", 3), (2, "unconfirmedOld", 0),
            (2, "unconfirmedNew", 2), (2, "maxDiskBytes", 4096), (2, "longestCycleSeconds", 120),
            (2, "slowestRecoverySeconds", 2), (2, "lostReceipt", 1), (2, "completed24h", True),
            (3, "completed24h", True), (3, "acknowledged", 5), (3, "elapsedSeconds", 209),
        ]
        for index, key, value in changes:
            bad = copy.deepcopy(rows)
            bad[index][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                audit(bad)
        for key, value in [
                ("verifiedScore", 2**63 - 1), ("sequence", 1), ("writerPid", 100),
                ("probePid", None), ("handles", 0), ("peakRssBytes", 1.2), ("diskBytes", 0),
                ("startedSeconds", 126), ("startedSeconds", 91), ("recoverySeconds", 61),
                ("probeRecoverySeconds", False), ("outcome", "old"), ("scores", [43, 30]),
                ("scores", [42, 30]), ("scores", [43, 31.0])]:
            bad = copy.deepcopy(rows)
            bad[2]["cycle"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                audit(bad)

    def test_strict_json_lines_and_digest(self):
        raw = encode(records())
        self.assertTrue(verify(io.BytesIO(raw.replace(b"\n", b"\r\n")), DIGEST)["binaryChecked"])
        with self.assertRaises(ValueError):
            verify(io.BytesIO(raw), "b" * 64)
        malformed = [raw[:-1], raw + b"\n", raw + b"{}\n", raw[:-10] + b"\n",
                     b" " * MAX_LINE + raw, raw.replace(b"{", b'{"batch":2,', 1),
                     raw.replace(b'"handles": 10', b'"handles":1,"handles":10', 1),
                     b"\xff\n", b"null\n", b"[]\n"]
        for bad in malformed:
            with self.assertRaises(ValueError):
                verify(io.BytesIO(bad))

    def test_offline_cli_exit_codes(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()), \
                contextlib.redirect_stderr(io.StringIO()):
            binary = Path(tmp) / "candidate"
            report = Path(tmp) / "report.jsonl"
            binary.write_bytes(b"candidate")
            report.write_bytes(encode(records()))
            args = [str(report), "--cli", str(binary)]
            self.assertEqual(main(args), 0)
            self.assertEqual(main(args + ["--require-24h"]), 2)
            binary.write_bytes(b"other")
            self.assertEqual(main(args), 1)
            report.write_bytes(encode(list(records())[:-1]))
            self.assertEqual(main([str(report)]), 1)

    def test_reopened_graph_is_wholly_old_or_wholly_new(self):
        db = Mock()
        db.info.return_value = {"audits": 1}
        rows = [[1, "甲🦚", 37, True], [2, "B", 42, False], [3, "C", 30, None]]
        db.query.return_value.rows = rows
        self.assertEqual(soak.verify(db, 37, 0, allow_change=True), 0)
        rows[1][2] = 43
        with self.assertRaises(RuntimeError):
            soak.verify(db, 37, 0, allow_change=True)
        rows[2][2] = 31
        self.assertEqual(soak.verify(db, 37, 0, allow_change=True), 1)
        with self.assertRaises(RuntimeError):
            soak.verify(db, 37, 0)
        rows[0][3] = 1
        with self.assertRaises(RuntimeError):
            soak.verify(db, 37, 0, allow_change=True)
        for index in range(4100):
            current = score_pair(index)
            self.assertTrue(all(10 <= v <= 99 for v in current))
            self.assertTrue(all(a != b for a, b in zip(current, score_pair(index + 1))))

    def test_driver_preserves_failure_and_refuses_existing_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "candidate"
            report = Path(tmp) / "new.jsonl"
            binary.write_bytes(b"candidate")

            def replace_binary(*args):
                binary.write_bytes(b"changed")

            with patch.object(soak, "seed"), patch.object(soak, "exercise", side_effect=replace_binary):
                with self.assertRaisesRegex(RuntimeError, "binary changed"):
                    soak.run(binary, report, 1, 1, 0)
                raw = report.read_bytes()
                self.assertEqual(verify(io.BytesIO(raw))["status"], "fail")
                with self.assertRaises(FileExistsError):
                    soak.run(binary, report, 1, 1, 0)
                self.assertEqual(report.read_bytes(), raw)

    def test_reader_requires_clean_exit_after_final_reply(self):
        for code in (0, 101, soak.KILL_CODE, None):
            with self.subTest(code=code), patch.object(soak, "DiskSession") as session, \
                    patch.object(soak, "verify", return_value=4) as check:
                context = session.return_value
                db = context.__enter__.return_value
                proc = db._proc = Mock(returncode=None)

                def close(*args):
                    db._proc = None
                    proc.returncode = code
                    return False

                context.__exit__.side_effect = close
                if code == 0:
                    self.assertEqual(soak.verify_reader(None, None, 53, 3, allow_change=True), 4)
                else:
                    with self.assertRaisesRegex(RuntimeError, "unexpected reader exit"):
                        soak.verify_reader(None, None, 53, 3, allow_change=True)
                check.assert_called_once_with(db, 53, 3, allow_change=True)
                context.__exit__.assert_called_once()

    def test_interrupt_rejects_early_exit_and_unrelated_crashes(self):
        proc = Mock(returncode=None)
        proc.poll.return_value = 101
        with self.assertRaisesRegex(RuntimeError, "unexpected early exit"):
            soak.interrupt(proc)
        proc.kill.assert_not_called()
        proc.poll.return_value = None
        for code in (0, 101, -11):
            proc.wait.return_value = code
            with self.subTest(code=code), self.assertRaisesRegex(RuntimeError, "unexpected interrupted"):
                soak.interrupt(proc)
        # Even a matching code is not an injected interruption if kill
        # detected a process that had already exited.
        proc.kill.side_effect = lambda: setattr(proc, "returncode", soak.KILL_CODE)
        proc.wait.return_value = soak.KILL_CODE
        with self.assertRaisesRegex(RuntimeError, "worker exited before interruption"):
            soak.interrupt(proc)

    def test_probe_never_consumes_a_buffered_response(self):
        with patch.object(soak, "DiskSession") as session, patch.object(soak, "verify"):
            db = session.return_value.__enter__.return_value
            proc = db._proc
            proc.returncode = None
            proc.poll.return_value = None
            proc.wait.return_value = soak.KILL_CODE
            db._watchdog.disarm.return_value = False
            soak.lose_receipt(None, None, 53, 0, {"sequence": 1})
            sent = json.loads(proc.stdin.write.call_args.args[0])
            self.assertEqual(sent["updates"], [{"key": 2, "value": 43}, {"key": 3, "value": 31}])
            proc.stdin.flush.assert_called_once()
            proc.kill.assert_called_once()
            proc.wait.assert_called_once_with(timeout=10)
            self.assertEqual(proc.stdout.mock_calls, [])


if __name__ == "__main__":
    unittest.main()
