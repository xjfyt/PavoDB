import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from bench import Failure, fingerprint
from compare_sessions import DRIVER, METER, compare
from disk_session import requests, signature, transcript
from verify_sessions import review


class ReviewSessions(unittest.TestCase):
    def make(self, *, windows=False, cpu=(2, 1, 2, 1), change=None):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        args = argparse.Namespace(baseline=root / "a", candidate=root / "b",
                                  baseline_revision="1" * 40, candidate_revision="2" * 40,
                                  pairs=2, scale="small", distribution="uniform",
                                  workspace=root, out=root / "runs")
        args.baseline.write_bytes(b"a")
        args.candidate.write_bytes(b"b")
        spec = signature(args.scale, args.distribution)
        plan = list(requests(spec))
        counts = Counter(k for k, _ in plan)
        script = "".join(json.dumps(row, separators=(",", ":")) + "\n"
                         for row in transcript(plan)).encode()
        limits = dict(maxGraphBytes=2**32, frameBytes=2**20, responseBytes=2**24,
                      defaultSteps=2_000_000, defaultBytes=2**27, maxBatchRows=4096,
                      maxUpdates=4096, maxPins=1,
                      write="same-width non-null unindexed non-key INT64 on distinct existing nodes")
        positions = iter(range(4))

        def run(command, **kwargs):
            i = next(positions)
            opts = dict(zip(command[2::2], command[3::2]))
            sizes = dict(stdin=len(script), stdout=200000, stderr=0, total=len(script) + 200000)
            proc = dict(exit=0, seconds=[4, 2, 3, 6][i], peakRssBytes=2**24,
                        userCpuSeconds=cpu[i] * 0.75, systemCpuSeconds=cpu[i] * 0.25,
                        streamFileBytes=sizes)
            if windows:
                limit = "Windows Job Object process committed memory"
                proc.update(cpuSource="GetProcessTimes", rssSource="PeakWorkingSetSize",
                            ioSource="GetProcessIoCounters transfer counts",
                            readBytes=2**22, writeBytes=2**21)
            else:
                limit = "Linux RLIMIT_AS virtual address space"
                proc.update(cpuSource="wait4", rssSource="wait4 ru_maxrss",
                            ioUnavailable="PermissionError")
            report = dict(
                status="PASS", revision=opts["--revision"], cliSha256=fingerprint(opts["--cli"]),
                os="Windows" if windows else "Linux", arch="AMD64" if windows else "x86_64",
                utc=f"2026-12-27T00:0{i}:00+00:00", limitBytes=2**27, limitContext=limit,
                driverSha256=fingerprint(DRIVER), meterSha256=fingerprint(METER),
                fixture=dict(input=spec, bytes=2**24, sha256="4" * 64),
                inputSha256=hashlib.sha256(script).hexdigest(), outputSha256=str(i) * 64,
                planned=counts, verified=counts, remaining=0, stderr="", process=proc,
                initial=dict(plan[0][1][2], openMs=[4, 2, 9, 6][i], logicalBytes=2**21,
                             format=2, epoch=1, propertyIndexes=[], limits=limits))
            if change:
                change(report)
            opts["--report"].write_text(json.dumps(report), encoding="utf-8")

        with patch("compare_sessions.subprocess.run", side_effect=run), patch("builtins.print"):
            compare(args)
        return args.out

    def test_abba_recomputes_ratios_in_each_direction(self):
        root = self.make()
        forward, reverse = review(root), review(root, swap=True)
        self.assertEqual(forward["pairs"], 2)
        self.assertEqual(forward["builds"]["baseline"]["revision"], "1" * 40)
        self.assertEqual(reverse["builds"]["candidate"], forward["builds"]["baseline"])
        self.assertEqual(reverse["builds"]["baseline"], forward["builds"]["candidate"])
        for result, a, b, ratio, worst, pair in (
                (forward, 5, 5.5, 1, 1.5, 2), (reverse, 5.5, 5, 4 / 3, 2, 1)):
            metric = result["metrics"]["openMs"]
            self.assertEqual((metric["baselineMedian"], metric["candidateMedian"]), (a, b))
            self.assertAlmostEqual(metric["medianRatio"], b / a)
            self.assertAlmostEqual(metric["pairedRatio"], ratio)
            self.assertEqual(metric["fasterPairs"], 1)
            self.assertEqual((metric["worstRatio"], metric["worstPair"]), (worst, pair))
        elapsed = forward["metrics"]["seconds"]
        self.assertEqual((elapsed["pairedRatio"], elapsed["worstPair"]), (0.5, 1))
        self.assertEqual(elapsed["fasterPairs"], 2)
        cpu = forward["metrics"]["cpuSeconds"]
        self.assertEqual((cpu["medianRatio"], cpu["pairedRatio"]), (1, 1.25))

    def test_zero_cpu_does_not_silently_reduce_the_denominator(self):
        for last, median in ((1, 3), (0, None)):
            root = self.make(windows=True, cpu=(0, 1, 2, last))
            metric = review(root)["metrics"]["cpuSeconds"]
            self.assertEqual(metric["medianRatio"], median)
            for field in ("pairedRatio", "worstPair", "worstRatio"):
                self.assertIsNone(metric[field])

    def reject(self, root):
        with self.assertRaises((Failure, ValueError, OSError, KeyError, TypeError)):
            review(root)

    def test_start_times_must_follow_the_schedule_in_both_directions(self):
        root = self.make(windows=True)
        path = root / "01-candidate.json"
        raw = json.loads(path.read_bytes())
        for utc in ("2026-12-27T00:00:00+00:00", "2026-12-26T23:59:59+00:00",
                    "2026-12-27T00:00:03+00:00", "2026-12-27T00:01:59+00:00",
                    "2026-12-27T00:00:04"):
            path.write_text(json.dumps(dict(raw, utc=utc)), encoding="utf-8")
            for swap in (True, False):
                with self.subTest(utc=utc, swap=swap), self.assertRaises(Failure):
                    review(root, swap=swap)
        # Coarse host clock. The previous child measured four seconds.
        raw["utc"] = "2026-12-27T00:00:03.984375+00:00"
        path.write_text(json.dumps(raw), encoding="utf-8")
        self.assertEqual(review(root)["pairs"], 2)

    def test_short_clock_discrepancy_is_tolerated(self):
        root = self.make(windows=True, change=lambda r: r["initial"].update(
            openMs=r["process"]["seconds"] * 1000 + 15.625))
        self.assertEqual(review(root)["pairs"], 2)

    def test_missing_extra_and_duplicate_fields(self):
        root = self.make()
        path = root / "01-baseline.json"
        raw = path.read_bytes()
        path.unlink()
        self.reject(root)
        path.write_bytes(raw)
        extra = root / "03-candidate.json"
        extra.write_bytes(raw)
        self.reject(root)
        extra.unlink()
        for field, value in (("seconds", 3), ("exit", False), ("userCpuSeconds", True)):
            record = json.loads(raw)
            record["process"][field] = value
            path.write_text(json.dumps(record), encoding="utf-8")
            self.reject(root)
        path.write_bytes(b'{"st\\u0061tus":"FAIL",' + raw[1:])
        self.reject(root)

    def test_wrong_order_types_and_summary_disagreement(self):
        root = self.make()
        path = root / "summary.json"
        raw = path.read_bytes()
        for edit in (lambda d: d["runs"].reverse(), lambda d: d["runs"][0].update(pair=True),
                     lambda d: d["runs"][1].update(seconds=2.0),
                     lambda d: d["runs"][2].update(report="../02-candidate.json"),
                     lambda d: d["summary"].update(openRatio=1),
                     lambda d: d["summary"]["baseline"].update(medianCpuSeconds=2)):
            item = json.loads(raw)
            edit(item)
            path.write_text(json.dumps(item), encoding="utf-8")
            self.reject(root)
        path.write_bytes(b'{"pairs":4,' + raw[1:])
        self.reject(root)

    def test_consistently_wrong_inputs_even_when_summaries_agree(self):
        for edit in (lambda d: d.update(inputSha256="8" * 64),
                     lambda d: d["initial"].update(writable=1),
                     lambda d: d["initial"].update(revision=False),
                     lambda d: d["initial"].update(nodes=9999),
                     lambda d: d["initial"].update(commitUnknown=False),
                     lambda d: d["initial"].update(logicalBytes=2**32 + 1),
                     lambda d: d["process"].update(timeoutSeconds=3600),
                     lambda d: d["initial"].update(logicalBytes=True)):
            self.reject(self.make(change=edit))
