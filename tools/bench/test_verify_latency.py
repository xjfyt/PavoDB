"""Use synthetic reports only. Never launch the CLI or install memory limits."""
from collections import Counter
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest

from bench import Failure, fingerprint
import disk_session
from session_latency import FRAME, build_plan, reopen_frames, reopen_script, summarize
from verify_latency import main, review
import workload_process
from workload_report import signature


def example(pin=100, cache=False, windows=False, reopen=False):
    spec = signature("small", "long-tail")
    plan = build_plan(spec, pin)
    script = "".join(json.dumps(row, separators=(",", ":")) + "\n"
                     for row in disk_session.transcript(plan))
    labels = [kind for kind, _ in plan]
    # Repeat the maximum to check stable, one-based write numbering.
    writes = iter(1000 if n in (55, 85) else n for n in range(1, 101))
    times = [next(writes) if kind == "write" else 1 for kind in labels]
    initial = dict(plan[0][1][2], epoch=2, format=2, logicalBytes=1000,
                   limits=dict(maxGraphBytes=2**32), openMs=5)
    final = dict(initial, revision=100)
    if cache:
        initial["statementCache"] = dict(entries=0, hits=0, misses=0, skipped=0, evictions=0,
                                         bytes=0, maxEntries=16, maxBytes=2**20)
        final["statementCache"] = dict(initial["statementCache"], entries=2, hits=1301,
                                       misses=2, bytes=3000)
    process = dict(exit=0, peakRssBytes=2**20, userCpuSeconds=0.002, systemCpuSeconds=0,
                   rssSource="PeakWorkingSetSize" if windows else "wait4 ru_maxrss",
                   cpuSource="GetProcessTimes" if windows else "wait4")
    report = dict(
        status="PASS", revision="1" * 40, cliSha256="3" * 64, driverSha256="4" * 64,
        markerSha256="5" * 64, outputSha256="6" * 64,
        planSha256=fingerprint(Path(disk_session.__file__)),
        meterSha256=fingerprint(Path(workload_process.__file__)),
        inputSha256=hashlib.sha256(script.encode()).hexdigest(),
        os="Windows" if windows else "Linux", arch="x86_64", utc="2026-12-27T01:02:03+00:00",
        clock=dict(monotonic=True, adjustable=False, resolution=1e-7), timeoutSeconds=900,
        limitBytes=128 * 2**20, limitContext="Windows Job Object process committed memory"
        if windows else "Linux RLIMIT_AS virtual address space",
        sourceUnchanged=True, markerUnchanged=True, cliUnchanged=True,
        fixture=dict(input=spec, bytes=32768, sha256="7" * 64),
        initial=initial, final=final, process=dict(process, elapsedNs=10_000_000),
        labels=labels, planned=Counter(labels), verified=Counter(labels), remaining=0,
        pinWrites=pin, statementCache=cache, responseNs=times, latencyNs=summarize(labels, times),
        fileBytes=[32768] * 60 + [65536] * 41, closedFileBytes=24576)
    if reopen:
        sent = len(reopen_script().encode("utf-8"))
        sizes = dict(stdin=sent, stdout=750, stderr=0, total=sent + 750)
        result = dict(process=dict(process, seconds=0.123, streamFileBytes=sizes),
                      fileSha256="8" * 64, outputSha256="9" * 64, verifiedNodes=3)
        report.update(sparseCopy=windows, verifyReopen=True, reopen=result)
    return report


class VerifyLatency(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "report.json"

    def save(self, data):
        self.path.write_text(json.dumps(data), encoding="utf-8")
        return self.path

    def reject(self, report, changes):
        for *path, value in changes:
            with self.subTest(path=path, value=value):
                changed = deepcopy(report)
                current = changed
                for key in path[:-1]:
                    current = current[key]
                current[path[-1]] = value
                with self.assertRaises((Failure, ValueError, KeyError, TypeError)):
                    review(self.save(changed))

    def test_slowest_write_and_rank_for_legacy_and_new_reports(self):
        for pin, cache, windows, reopen in ((0, False, False, False), (100, True, True, False),
                                           (1, True, False, True), (55, False, True, True)):
            raw = example(pin, cache, windows, reopen)
            result = review(self.save(raw))
            self.assertEqual(result["operations"], 1407)
            self.assertEqual(result["slowestWrite"], 55)
            self.assertEqual(result["writeNs"], dict(count=100, p50=50, p95=97, p99=1000,
                                                     max=1000, total=6910))
            self.assertEqual(result["pinWrites"], pin)
            self.assertIs(result["verifyReopen"], reopen)
            self.assertIs(result["sparseCopy"], windows and reopen)
            self.assertNotIn("allocation", result)

    def test_allocation_can_exceed_eof_or_shrink_and_is_separate_from_file_length(self):
        for windows, reopen in ((False, False), (True, False), (True, True)):
            raw = example(windows=windows, reopen=reopen)
            source = "FILE_STANDARD_INFO.AllocationSize" if windows else "stat.st_blocks * 512"
            values = [0, 2**34] + [4096] * 99
            raw["allocation"] = dict(source=source, samplesBytes=values, closedBytes=8192)
            with self.subTest(windows=windows, reopen=reopen):
                summary = review(self.save(raw))
                self.assertEqual(summary["allocation"], dict(source=source, initialBytes=0,
                                 lastWriteBytes=4096, closedBytes=8192, maxSampledBytes=2**34))
                self.assertEqual(summary["slowestWrite"], 55)

    def test_allocation_must_be_complete_and_match_the_platform(self):
        raw = example()
        observation = dict(source="stat.st_blocks * 512", samplesBytes=[512] * 101, closedBytes=0)
        raw["allocation"] = observation
        self.reject(raw, [
            ("allocation", None), ("allocation", True), ("allocation", dict(observation, extra=0)),
            ("allocation", "source", "FILE_STANDARD_INFO.AllocationSize"),
            ("allocation", "samplesBytes", [512] * 100), ("allocation", "samplesBytes", [512] * 102),
            ("allocation", "samplesBytes", "0" * 101), ("allocation", "samplesBytes", 0, False),
            ("allocation", "samplesBytes", 100, 512.0), ("allocation", "samplesBytes", 45, -512),
            ("allocation", "samplesBytes", 80, 513), ("allocation", "closedBytes", True),
            ("allocation", "closedBytes", 2**64), ("allocation", "closedBytes", 1),
        ])
        for missing in observation:
            incomplete = {k: v for k, v in observation.items() if k != missing}
            self.reject(raw, [("allocation", incomplete)])
        raw = example(windows=True)
        raw["allocation"] = dict(observation, source="FILE_STANDARD_INFO.AllocationSize")
        self.reject(raw, [("allocation", "source", observation["source"]),
                          ("allocation", "closedBytes", 2**63), ("allocation", "samplesBytes", 50, -1)])

    def test_reconstructs_order_cache_and_input(self):
        raw = example(pin=55, cache=True)
        labels = raw["labels"].copy()
        labels[3], labels[-1] = labels[-1], labels[3]
        self.reject(raw, [
            ("status", "FAIL"), ("error", ""), ("sourceUnchanged", 1), ("cliUnchanged", False),
            ("markerUnchanged", False), ("revision", "123"), ("outputSha256", "G" * 64),
            ("meterSha256", "a" * 64), ("planSha256", "a" * 64), ("inputSha256", "a" * 64),
            ("fixture", "input", "seed", 43), ("initial", "revision", False),
            ("final", "revision", 99), ("planned", "write", 99), ("verified", "pin", True),
            ("remaining", False), ("labels", labels), ("pinWrites", 54), ("pinWrites", True),
            ("statementCache", 1), ("statementCache", False), ("initial", "statementCache", "hits", 1),
            ("final", "statementCache", "hits", 1300), ("final", "statementCache", "bytes", True),
        ])

    def test_recomputes_all_latencies_and_checks_bounds(self):
        raw = example()
        self.reject(raw, [
            ("responseNs", raw["responseNs"][:-1]), ("responseNs", 5, -1), ("responseNs", 1, True),
            ("responseNs", 0, 1.0), ("responseNs", 10, 0), ("latencyNs", "point", "p50", 2),
            ("latencyNs", "firstInfo", "count", True), ("latencyNs", "write", "total", 6909),
            ("latencyNs", "write", "p95", 96), ("fileBytes", [32768] * 100),
            ("fileBytes", 0, 1000), ("fileBytes", 100, False), ("closedFileBytes", 0),
            ("process", "elapsedNs", sum(raw["responseNs"]) - 1), ("process", "exit", False),
            ("process", "peakRssBytes", 2**27 + 1), ("process", "timeoutSeconds", 1),
            ("process", "systemCpuSeconds", True), ("limitBytes", 2**28), ("limitContext", ""),
            ("clock", "monotonic", 1),
        ])

    def test_open_may_precede_first_request_but_cannot_overlap_later_requests(self):
        raw = example()
        raw["responseNs"][2] = 66_000_000
        raw["latencyNs"] = summarize(raw["labels"], raw["responseNs"])
        raw["process"]["elapsedNs"] = 100_000_000
        # 5 ms of opening can start before the one-nanosecond first info.
        review(self.save(raw))
        for opened in (True, 0, 83):
            raw["initial"]["openMs"] = raw["final"]["openMs"] = opened
            with self.subTest(opened=opened), self.assertRaises(Failure):
                review(self.save(raw))

    def test_logical_size_cannot_exceed_the_graph_limit(self):
        raw = example()
        for field in ("initial", "final"):
            raw[field]["logicalBytes"] = 2**32
        review(self.save(raw))
        for field in ("initial", "final"):
            raw[field]["logicalBytes"] += 1
        with self.assertRaises(Failure):
            review(self.save(raw))

    def test_reopen_hashes_and_binary_stream_sizes(self):
        for windows in (False, True):
            raw = example(windows=windows, reopen=True)
            self.reject(raw, [
                ("reopen", "fileSha256", raw["fixture"]["sha256"]),
                ("reopen", "outputSha256", raw["outputSha256"]),
            ])
            proc = raw["reopen"]["process"]
            sent = proc["streamFileBytes"]["stdin"]
            frames = reopen_frames(raw["initial"])
            self.assertEqual(len(frames), 7)
            minimum = len(b"".join((json.dumps(f, separators=(",", ":")) + "\n").encode()
                                    for f in frames))
            for received in (minimum, minimum + 7, 7 * FRAME):
                proc["streamFileBytes"] = dict(stdin=sent, stdout=received, stderr=0,
                                               total=sent + received)
                review(self.save(raw))
            for length, received in ((sent - 1, minimum), (sent + 7, minimum),
                                     (sent, minimum - 1), (sent, 7 * FRAME + 1), (1, 1)):
                # Keep the stream total consistent to exercise the individual bounds.
                sizes = dict(stdin=length, stdout=received, stderr=0, total=length + received)
                self.reject(raw, [("reopen", "process", "streamFileBytes", sizes)])

    def test_reopen_is_separate_and_sparse_is_windows_only(self):
        self.reject(example(reopen=True), [("sparseCopy", True), ("verifyReopen", False)])
        raw = example(windows=True, reopen=True)
        self.reject(raw, [
            ("sparseCopy", 1), ("verifyReopen", 1), ("reopen", "verifiedNodes", 2),
            ("reopen", "fileSha256", None), ("reopen", "process", "exit", 1),
            ("reopen", "process", "peakRssBytes", 2**28), ("reopen", "process", "seconds", True),
            ("reopen", "process", "streamFileBytes", "stderr", 1),
            ("reopen", "process", "streamFileBytes", "total", 1),
        ])
        del raw["reopen"]
        for verify in (True, False):
            with self.assertRaises(Failure):
                review(self.save(dict(raw, verifyReopen=verify)))
        del raw["sparseCopy"]
        with self.assertRaises(Failure):
            review(self.save(dict(raw, verifyReopen=False)))

    def test_cli_and_strict_json(self):
        report = example()
        report.update(verifyReopen=False, sparseCopy=False)
        stdout = io.StringIO()
        with redirect_stdout(stdout):
            main([str(self.save(report))])
        self.assertEqual(json.loads(stdout.getvalue())["slowestWrite"], 55)
        for text in (r'{"a":{"v":1,"\u0076":2}}', '{"a":NaN}', '{"a":1e999}', '{"a":1} {}'):
            self.path.write_text(text, encoding="utf-8")
            with self.assertRaises(ValueError):
                review(self.path)
        with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as caught:
            main([str(self.path)])
        self.assertEqual(caught.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
