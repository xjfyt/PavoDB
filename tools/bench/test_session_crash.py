"""Check interrupted P1 writes without starting a CLI or installing process limits."""
from contextlib import redirect_stderr
import io
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from bench import Failure
from disk_session import requests, signature
import session_crash as sc

INVALID = (Failure, ValueError, KeyError)


def rows(offset):
    return [[1, 1_000_001 + offset], [2, 1_000_002 + offset], [3, 1_000_003]]


def frame(**changes):
    reply = dict(type="done", revision=1, changed=2, encodedBytes=100)
    reply.update(changes)
    return json.dumps(reply).encode() + b"\n"


class SessionCrash(unittest.TestCase):
    def test_partition_stops_before_the_selected_write(self):
        spec = signature("small", "long-tail")
        plan = list(requests(spec))
        writes = [i for i, (kind, _) in enumerate(plan) if kind == "write"]
        for number in (1, 37, 100):
            index = writes[number - 1]
            self.assertEqual(sc.partition(spec, number), (plan[:index], plan[index]))
        for bad in (0, 101, True, 1.0):
            with self.subTest(number=bad), self.assertRaises(INVALID):
                sc.partition(spec, bad)

    def test_reopen_depends_on_what_was_acknowledged(self):
        for number in (1, 37, 100):
            old, new = rows(number - 1), rows(number)
            for reply in ("missing", "partial"):
                self.assertEqual(sc.classify(reply, number, old), "old")
                self.assertEqual(sc.classify(reply, number, new), "new")
            self.assertEqual(sc.classify("notSent", number, old), "old")
            self.assertEqual(sc.classify("ack", number, new), "new")
            for reply, bad in (("notSent", new), ("ack", old), ("unexpected", old)):
                with self.subTest(reply=reply, number=number), self.assertRaises(INVALID):
                    sc.classify(reply, number, bad)

    def test_unknown_reply_still_requires_an_exact_whole_batch(self):
        a, b, control = rows(36)
        x, y, _ = rows(37)
        for bad in ([a, y, control], [x, b, control], [b, a, control], [a, b],
                    [a, b, control, control], [a, b, [3, 1_000_004]], rows(35), rows(38),
                    [[True, a[1]], b, control], [a, [2, float(b[1])], control]):
            for reply in ("missing", "partial"):
                with self.subTest(reply=reply, rows=bad), self.assertRaises(INVALID):
                    sc.classify(reply, 37, bad)

    def test_reply_boundaries(self):
        raw = frame(revision=37)
        self.assertEqual(sc.reply_status(b"", "before", 37), "notSent")
        self.assertEqual(sc.reply_status(raw, "ack", 37), "ack")
        for trigger in (0, 60000):
            self.assertEqual(sc.reply_status(b"", trigger, 37), "missing")
            self.assertEqual(sc.reply_status(raw[:5], trigger, 37), "partial")
            self.assertEqual(sc.reply_status(raw[:-1], trigger, 37), "partial")
            self.assertEqual(sc.reply_status(raw, trigger, 37), "ack")
        for data, trigger in ((raw, "before"), (b"{", "before"), (b"", "ack"), (raw[:-1], "ack")):
            with self.subTest(trigger=trigger, data=data), self.assertRaises(INVALID):
                sc.reply_status(data, trigger, 37)

    def test_malformed_receipt_is_never_an_ack_or_partial_write(self):
        raw = frame()
        duplicate = b'{"\\u0072evision":1,' + raw[1:]
        missing_size = b'{"type":"done","changed":2,"revision":1}\n'
        for bad in (b"{}\n", b"{\n", raw + raw, raw + b"{", duplicate, missing_size, frame(type="error"),
                    frame(commitUnknown=True), frame(code="storage"), frame(error="failed"),
                    frame(revision=2), frame(revision=True), frame(changed=1), frame(changed=2.0),
                    frame(encodedBytes=True), frame(encodedBytes=0), frame(encodedBytes=1.5)):
            for trigger in ("ack", 1):
                with self.subTest(trigger=trigger, raw=bad), self.assertRaises(INVALID):
                    sc.reply_status(bad, trigger, 1)
        padding = b" " * (sc.FRAME + 1)
        for tail in (b"", raw):
            with self.assertRaises(INVALID):
                sc.reply_status(padding + tail, 0, 1)

    def test_cannot_start_watchdog_or_finish_replay_still_reaps_child(self):
        spec = signature("small", "uniform")
        for fail_start in (False, True):
            with self.subTest(start=fail_start), tempfile.TemporaryDirectory() as tmp, \
                    patch.object(sc.subprocess, "Popen") as start, patch.object(sc.threading, "Timer") as timer:
                proc = start.return_value.__enter__.return_value
                proc.returncode = None
                proc.stdout.readline.return_value = b""
                if fail_start:
                    timer.return_value.start.side_effect = RuntimeError("cannot start thread")
                    timer.return_value.ident = None
                with self.assertRaises(RuntimeError if fail_start else Failure):
                    sc.interrupt("cli", Path(tmp) / "clone.pavo", spec, 1, "before", 20, {})
                proc.kill.assert_called_once()
                proc.wait.assert_called_once()
                if fail_start:
                    timer.return_value.join.assert_not_called()
                else:
                    timer.return_value.join.assert_called_once()

    def test_exit_discovered_by_kill_is_not_a_successful_interruption(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(sc.subprocess, "Popen") as start, \
                patch.object(sc.threading, "Timer"), patch.object(sc, "_replay"):
            db = Path(tmp) / "clone.pavo"
            db.touch()
            proc = start.return_value.__enter__.return_value
            proc.poll.return_value = proc.returncode = None
            proc.kill.side_effect = lambda: setattr(proc, "returncode", 1)
            with self.assertRaisesRegex(Failure, "exited during interruption"):
                sc.interrupt("cli", db, signature("small", "uniform"), 1, "before", 20,
                             {"priorWrites": 0})

    def test_recovery_validates_every_key_before_followup_and_closes_before_reopen(self):
        info = dict(logicalBytes=256, nodes=10000, edges=100000)
        for damaged in (True, False):
            with patch.object(sc.pavodb, "DiskSession") as session, patch.object(sc.latency, "reopen") as check:
                owner = session.return_value.__enter__.return_value
                owner.info.return_value = dict(sc.latency.reopen_frames(info)[0], writable=True)
                scores = rows(100)
                if damaged:
                    scores[-1][-1] += 1
                owner.query.side_effect = [SimpleNamespace(columns=["id", "score"], rows=[r])
                                           for r in scores]
                owner.set.return_value = json.loads(frame())
                report = dict(initial=info, reply="ack")
                if damaged:
                    with self.assertRaises(Failure):
                        sc.recover("cli", "db", 100, 20, report)
                    owner.set.assert_not_called()
                    check.assert_not_called()
                else:
                    check.side_effect = lambda *a, **kw: session.return_value.__exit__.assert_called_once()
                    sc.recover("cli", "db", 100, 20, report)
                    owner.set.assert_called_once_with("V", "score", [
                        dict(key=1, value=1_000_102), dict(key=2, value=1_000_103)])
                    check.assert_called_once_with("cli", "db", info, 20, writes=101)

    def test_invalid_arguments_stop_before_opening_files_or_starting_a_worker(self):
        args = ["--cli", __file__, "--workspace", "fixture", "--scale", "small",
                "--distribution", "uniform", "--report", "never.json", "--revision", "a" * 40]
        with redirect_stderr(io.StringIO()), patch("pathlib.Path.open", side_effect=AssertionError), \
                patch("subprocess.Popen", side_effect=AssertionError):
            for number, trigger in (("0", "ack"), ("101", "before"), ("1.5", "0"),
                                    ("1", "-1"), ("1", "60001"), ("1", "later")):
                with self.subTest(number=number, trigger=trigger), self.assertRaises(SystemExit) as exc:
                    sc.main(args + ["--write-number", number, "--trigger", trigger])
                self.assertEqual(exc.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
