import argparse
from collections import Counter
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from bench import Failure, fingerprint
from compare_sessions import DRIVER, METER, compare, requests, schedule, signature


class AlternatingSessions(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.args = argparse.Namespace(baseline=root / "a", candidate=root / "b",
                                      baseline_revision="1" * 40, candidate_revision="2" * 40,
                                      pairs=2, scale="small", distribution="uniform",
                                      workspace=root, out=root / "runs")
        self.args.baseline.write_bytes(b"a")
        self.args.candidate.write_bytes(b"b")
        self.order = []

    def drive(self, change=None, *, system="Linux", cpu="wait4"):
        def run(command, **kwargs):
            options = dict(zip(command[2::2], command[3::2]))
            cli = options["--cli"]
            self.order.append(cli.name)
            spec = signature(options["--scale"], options["--distribution"])
            count = Counter(k for k, _ in requests(spec))
            report = dict(status="PASS", revision=options["--revision"], cliSha256=fingerprint(cli),
                          driverSha256=fingerprint(DRIVER), inputSha256="3" * 64, remaining=0,
                          fixture=dict(input=spec, sha256="4" * 64, bytes=1234),
                          meterSha256=fingerprint(METER), os=system, arch="test",
                          limitBytes=128 * 2**20, limitContext="test",
                          verified=count, planned=count,
                          initial=dict(audits=1, openMs=[6, 1, 3, 10][len(self.order) - 1]),
                          process=dict(exit=0, seconds=1, peakRssBytes=100, rssSource="test",
                                       cpuSource=cpu, userCpuSeconds=(0.25 if cli.name == "a" else 0.5),
                                       systemCpuSeconds=0.125,
                                       streamFileBytes=dict(stdin=1, stdout=len(self.order),
                                                            stderr=2, total=3 + len(self.order))))
            if change is not None and len(self.order) == 2:
                change(report)
            options["--report"].write_text(json.dumps(report), encoding="utf-8")

        with patch("compare_sessions.subprocess.run", side_effect=run), patch("builtins.print"):
            compare(self.args)

    def test_order_median_and_missing_io(self):
        self.drive()
        self.assertEqual(self.order, ["a", "b", "b", "a"])
        summary = json.loads((self.args.out / "summary.json").read_bytes())["summary"]
        self.assertEqual(summary["openRatio"], 0.25)
        self.assertEqual(summary["baseline"]["medianOpenMs"], 8)
        self.assertEqual(summary["baseline"]["medianCpuSeconds"], 0.375)
        self.assertEqual(summary["candidate"]["medianCpuSeconds"], 0.625)
        self.assertEqual(summary["baseline"]["maxStreamFileBytes"], 7)
        self.assertEqual(summary["candidate"]["maxStreamFileBytes"], 6)
        self.assertNotIn("medianReadBytes", summary["candidate"])
        with self.assertRaises(FileExistsError):
            self.drive()
        self.assertEqual(len(self.order), 4)
        for n in (0, 1, 3):
            with self.assertRaises(Failure):
                list(schedule(n))

    def test_duplicate_key_in_a_raw_report_stops_the_live_comparison(self):
        dumps = json.dumps

        def encode(value, **kwargs):
            raw = dumps(value, **kwargs)
            if isinstance(value, dict) and "cliSha256" in value:
                return r'{"st\u0061tus":"FAIL",' + raw[1:]
            return raw

        with patch("json.dumps", side_effect=encode), self.assertRaisesRegex(Failure, "duplicate"):
            self.drive()
        self.assertEqual(self.order, ["a"])
        self.assertTrue((self.args.out / "01-baseline.json").is_file())
        self.assertFalse((self.args.out / "summary.json").exists())

    def test_open_time_must_fit_in_the_process_measurement(self):
        # Even two coarse ticks cannot explain a 12 second open in a 1 second run.
        with self.assertRaisesRegex(Failure, "open time exceeds"):
            self.drive(lambda r: r["initial"].update(openMs=12000))
        self.assertEqual(self.order, ["a", "b"])
        self.assertTrue((self.args.out / "01-candidate.json").is_file())
        self.assertFalse((self.args.out / "summary.json").exists())

    def test_each_platform_requires_its_own_cpu_source(self):
        self.drive(system="Windows", cpu="GetProcessTimes")
        for i, (system, source) in enumerate([
                ("Windows", "wait4"), ("Linux", "GetProcessTimes"), ("other", "wait4")]):
            self.order.clear()
            self.args.out = self.args.workspace / str(i)
            with self.subTest(system=system), self.assertRaises(Failure):
                self.drive(system=system, cpu=source)
            self.assertFalse((self.args.out / "summary.json").exists())

    def test_inconsistent_or_incomplete_runs_never_get_a_summary(self):
        for index, change in enumerate([
            lambda x: x.update(status="FAIL"), lambda x: x.update(remaining=1),
            lambda x: x.update(cliSha256="0" * 64), lambda x: x.update(verified={}),
            lambda x: x.update(inputSha256="5" * 64),
            lambda x: x["fixture"].update(sha256="6" * 64),
            lambda x: x.update(initial=list(x["initial"].items())),
            lambda x: x["initial"].update(audits=2),
            lambda x: x["initial"].update(openMs=True),
            lambda x: x["initial"].update(openMs=float("nan")),
            lambda x: x["initial"].update(revision=1),
            lambda x: x.update(meterSha256="1" * 64),
            lambda x: x["process"].update(cpuSource="GetProcessTimes"),
            lambda x: x["process"].pop("systemCpuSeconds"),
            lambda x: x["process"].update(userCpuSeconds=True),
            lambda x: x["process"].update(userCpuSeconds=float("inf")),
            lambda x: x["process"].update(systemCpuSeconds=-1),
            lambda x: x["process"].update(streamFileBytes={}),
            lambda x: x["process"]["streamFileBytes"].update(total=0),
            lambda x: x["process"]["streamFileBytes"].update(stdin=True),
            lambda x: x["process"].update(ioSource="different"),
            lambda x: x["process"].update(seconds=-2),
            lambda x: x["process"].update(seconds=2**64),
            lambda x: x["process"].update(seconds=float("inf")),
            lambda x: x["process"].update(peakRssBytes=-1),
            lambda x: x["process"].update(peakRssBytes=False),
            lambda x: x["process"].update(readBytes=True),
            lambda x: x["process"].update(physicalReadBytes=-1),
        ]):
            self.order.clear()
            self.args.out = self.args.workspace / str(index)
            with self.subTest(index=index), self.assertRaises(Failure):
                self.drive(change)
            self.assertFalse((self.args.out / "summary.json").exists())
