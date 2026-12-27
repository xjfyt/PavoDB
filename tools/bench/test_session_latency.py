"""Use in-memory pipes and a synthetic clock, without installing an address-space limit."""
from collections import Counter
from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
from itertools import count
import json
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from bench import Failure
from disk_session import requests, signature, transcript
import session_latency as latency
from verify_latency import review
from workload import state


def encode(frame):
    return (json.dumps(frame, separators=(",", ":")) + "\n").encode()


def replies(plan, cached):
    for kind, (_, batches, terminal) in plan:
        for batch in batches:
            yield encode(batch)
        if kind == "info":
            terminal = dict(terminal, openMs=1, logicalBytes=256)
            if cached:
                final = terminal["revision"] == 100
                terminal["statementCache"] = dict(
                    entries=2 if final else 0, bytes=3200 if final else 0,
                    hits=1301 if final else 0, misses=2 if final else 0,
                    evictions=0, skipped=0, maxEntries=16, maxBytes=2**20)
        if kind == "write":
            terminal = dict(terminal, encodedBytes=90)
        yield encode(terminal)


class Latency(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.spec = signature("small", "uniform")
        cls.plan = list(requests(cls.spec))
        cls.sent = [encode(frame) for frame in transcript(cls.plan)]
        cls.frames = list(replies(cls.plan, True))

    def test_waits_for_every_reply_and_times_each_complete_operation(self):
        labels = [kind for kind, _ in self.plan]
        self.assertEqual(len(labels), 1407)
        self.assertEqual(labels.count("write"), 100)
        for cached in (False, True):
            frames = b"".join(self.frames if cached else replies(self.plan, False))
            sent = io.BytesIO()
            outgoing = iter(self.sent)
            clock = flushed = 0

            class Peer(io.BytesIO):
                def readline(peer, *args):
                    nonlocal clock, flushed
                    raw = super().readline(*args)
                    if raw:
                        # No future request or next/cancel may already be queued.
                        flushed += len(next(outgoing))
                        self.assertEqual(sent.tell(), flushed)
                        clock += 13
                    return raw

            report = dict(statementCache=cached)
            with self.subTest(cached=cached), io.BufferedWriter(sent) as sink, \
                    patch.object(latency.time, "perf_counter_ns", lambda: clock):
                latency.exchange(sink, Peer(frames), self.plan, report)
                self.assertEqual(sent.getvalue(), b"".join(self.sent))
                self.assertEqual(report["inputSha256"], hashlib.sha256(sent.getvalue()).hexdigest())
            self.assertEqual(report["outputSha256"], hashlib.sha256(frames).hexdigest())
            self.assertEqual(report["verified"], Counter(labels))
            self.assertEqual(report["remaining"], 0)
            self.assertEqual(report["labels"], labels)
            self.assertEqual(report["initial"]["revision"], 0)
            self.assertEqual(report["final"]["revision"], 100)
            if cached:
                self.assertEqual(report["final"]["statementCache"]["hits"], 1301)
            elapsed = [13 * (1 + len(batches)) for _, (_, batches, _) in self.plan]
            self.assertEqual(report["responseNs"], elapsed)
            self.assertEqual(report["latencyNs"]["write"]["total"], 1300)
            self.assertEqual(report["latencyNs"]["twoHop"]["p95"], 65)
            self.assertEqual(report["latencyNs"]["cancel"]["total"], 26)

    def test_shorter_pin_preserves_writes_and_checks_every_released_value(self):
        self.assertEqual(latency.build_plan(self.spec, 100), self.plan)
        for n in (0, 1, 32, 99, 100):
            plan = latency.build_plan(self.spec, n)
            self.assertEqual([op for op in plan if op[0] == "write"],
                             [op for op in self.plan if op[0] == "write"])
            report = dict(statementCache=True)
            with self.subTest(n=n), patch.object(latency.time, "perf_counter_ns", count().__next__):
                latency.exchange(io.BytesIO(), io.BytesIO(b"".join(replies(plan, True))),
                                 plan, report)
                self.assertEqual(report["verified"]["old"], n)
                self.assertEqual(report["verified"]["released"], 100 - n)
                self.assertEqual(report["verified"]["unpin"], 1)
                self.assertEqual(report["verified"]["fresh"], 100)
                self.assertEqual(report["verified"]["point"], 1000)
                pinned = False
                writes = 0
                for op, (request, batches, terminal) in plan:
                    if op == "pin":
                        pinned = True
                    elif op == "unpin":
                        self.assertEqual(writes, n)
                        self.assertEqual(terminal["revision"], n)
                        pinned = False
                    elif op == "write":
                        writes += 1
                        self.assertEqual(pinned, writes <= n)
                    elif op in ("old", "released", "fresh"):
                        self.assertEqual(request["params"], {"id": 1})
                        self.assertIs(request["pinned"], op == "old")
                        revision = 0 if op == "old" else writes
                        self.assertEqual(terminal["revision"], revision)
                        self.assertEqual(batches[0]["rows"], [[1, 1_000_001 + revision]])
                self.assertFalse(pinned)
        for invalid in (-1, 101, False, 1.5):
            with self.assertRaises(Failure):
                latency.build_plan(self.spec, invalid)

    def test_oversized_frame_is_rejected_even_with_valid_json(self):
        first = self.frames[0]
        padded = b" " * (latency.FRAME + 1 - len(first)) + first
        self.reject([padded, *self.frames[1:]])

    def test_first_info_is_separate_and_writes_keep_all_100_samples(self):
        labels = ["info"] + ["write"] * 100 + ["info"]
        samples = [1000] + list(range(100, 0, -1)) + [2]
        summary = latency.summarize(labels, samples)
        self.assertEqual(summary["write"], dict(count=100, total=5050, p50=50,
                                                p95=95, p99=99, max=100))
        self.assertEqual(summary["firstInfo"]["max"], 1000)
        self.assertEqual(summary["info"]["max"], 2)
        self.assertEqual(samples[1], 100)
        for bad in (samples[:-1], samples + [3], [True] + samples[1:], [0] + samples[1:]):
            with self.assertRaises((Failure, ValueError)):
                latency.summarize(labels, bad)

    def reject(self, frames, cached=True):
        stream = io.BytesIO(b"".join(frames))
        with patch.object(latency.time, "perf_counter_ns", count().__next__), \
                self.assertRaises((Failure, ValueError, OSError, EOFError)):
            latency.exchange(io.BytesIO(), stream, self.plan, dict(statementCache=cached))

    def test_protocol_errors_and_wrong_rows_do_not_become_successes(self):
        frames = self.frames
        # First point page, multi-page read, first set receipt and old snapshot.
        for index, field, value in [(0, "audits", 2), (2, "rows", []),
                                    (22, "type", "done"), (27, "changed", 1),
                                    (27, "revision", 0), (28, "rows", [[1, 1_000_002]]),
                                    (-5, "code", "cancelled"), (-1, "revision", 99)]:
            trial = frames.copy()
            trial[index] = encode(dict(json.loads(trial[index]), **{field: value}))
            with self.subTest(index=index, field=field):
                self.reject(trial)
        for key in ("error", "commitUnknown", "message"):
            bad = frames.copy()
            bad[27] = encode({**json.loads(bad[27]), key: True})
            self.reject(bad)
        self.reject(frames[:22] + frames[23:])
        self.reject(frames[:-1])
        self.reject(frames[:-1] + [frames[-1].rstrip(b"\n")])

    def test_raw_duplicate_keys_and_nonfinite_values(self):
        for field in (br'"rev\u0069sion":0,', br'"unused":1e999,', br'"unused":NaN,'):
            # Pin only checks required fields. Even unused values must be valid.
            self.reject([self.frames[0], b"{" + field + self.frames[1][1:], *self.frames[2:]])
        first = self.frames[0].replace(b'"hits":', br'"\u0068its":0,"hits":')
        self.assertNotEqual(first, self.frames[0])
        self.reject([first, *self.frames[1:]])

    def test_statement_cache_is_checked_at_both_ends(self):
        self.reject(self.frames, cached=False)
        self.reject(replies(self.plan, False))
        for index, field, value in [(0, "entries", 1), (0, "bytes", 1),
                                     (-1, "hits", 1300), (-1, "misses", 1),
                                     (-1, "bytes", 2**20 + 1), (-1, "evictions", False)]:
            trial = self.frames.copy()
            info = json.loads(trial[index])
            info["statementCache"][field] = value
            trial[index] = encode(info)
            with self.subTest(index=index, field=field):
                self.reject(trial)

    def test_file_length_is_sampled_after_each_receipt_outside_the_timer(self):
        clock = 0
        report = dict(statementCache=True)

        class Database:
            def stat(db):
                nonlocal clock
                clock += 1_000_000
                n = len(report["responseNs"])
                self.assertTrue(n == 1 or report["labels"][n - 1] == "write")
                return SimpleNamespace(st_size=100 + report["labels"][:n].count("write"))

        def tick():
            nonlocal clock
            clock += 1
            return clock

        with patch.object(latency.time, "perf_counter_ns", tick):
            latency.exchange(io.BytesIO(), io.BytesIO(b"".join(self.frames)), self.plan, report,
                             database=Database())
        self.assertEqual(report["fileBytes"], list(range(100, 201)))
        self.assertEqual(report["responseNs"], [1] * 1407)
        self.assertNotIn("allocation", report)

    def test_observation_is_after_each_receipt_and_after_worker_exit(self):
        clock, observed = 0, []

        def tick():
            nonlocal clock
            clock += 1
            return clock

        def sizes(path):
            nonlocal clock
            self.assertEqual(path.name, "clone.pavo")
            self.assertEqual(worker.stdin.closed, len(observed) == 101)
            self.assertEqual(bool(reaped.called), len(observed) == 101)
            clock += 1_000_000
            observed.append(512 * len(observed))
            return path.stat().st_size, observed[-1]

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source, out = root / "graph.pavo", root / "result.json"
            source.write_bytes(b"x" * 4097)
            (root / "workload-input.json").write_bytes(encode(state(source, self.spec)))
            args = ["--cli", __file__, "--revision", "a" * 40, "--workspace", tmp,
                    "--scale", "small", "--distribution", "uniform", "--report", str(out),
                    "--statement-cache", "--observe-allocation"]
            frames = self.frames.copy()
            for i in (0, -1):
                frames[i] = encode(dict(json.loads(frames[i]), format=2, epoch=1,
                                        limits=dict(maxGraphBytes=2**32)))
            metrics = dict(peakRssBytes=4096, rssSource="wait4 ru_maxrss", cpuSource="wait4",
                           userCpuSeconds=0.001, systemCpuSeconds=0)
            with patch.object(latency, "install", return_value="Linux RLIMIT_AS virtual address space"), \
                    patch.object(latency.time, "perf_counter_ns", tick), \
                    patch.object(latency, "linux_sizes", sizes), \
                    patch.object(latency.sys, "platform", "linux"), \
                    patch.object(latency.platform, "system", return_value="Linux"), \
                    patch.object(latency.platform, "machine", return_value="x86_64"), \
                    patch.object(latency.threading, "Timer"), \
                    patch.object(latency.meter, "linux_metrics", return_value=metrics) as reaped, \
                    patch.object(latency.subprocess, "Popen") as start, redirect_stdout(io.StringIO()):
                worker = start.return_value.__enter__.return_value
                worker.stdin, worker.stdout = io.BytesIO(), io.BytesIO(b"".join(frames))
                worker.returncode = 0
                self.assertEqual(latency.main(args), 0)
            record = json.loads(out.read_bytes())
            self.assertEqual(record["fileBytes"], [4097] * 101)
            self.assertEqual(record["closedFileBytes"], 4097)
            self.assertEqual(record["allocation"], dict(source="stat.st_blocks * 512",
                             samplesBytes=[512 * n for n in range(101)], closedBytes=101 * 512))
            self.assertEqual(record["responseNs"], [1] * 1407)
            self.assertEqual(record["process"]["elapsedNs"], 101_000_000 + 2 * 1407 + 1)
            self.assertEqual(source.read_bytes(), b"x" * 4097)
            self.assertEqual(review(out)["allocation"]["maxSampledBytes"], 101 * 512)

    def test_linux_blocks_use_512_byte_units_even_with_large_io_size(self):
        class Sample:
            def stat(self):
                return SimpleNamespace(st_size=1000, st_blocks=count, st_blksize=4096)

        for count in (0, 1, 2**24):
            self.assertEqual(latency.linux_sizes(Sample()), (1000, count * 512))
        for count in (None, True, -1, 1.0, 2**55):
            with self.subTest(blocks=count), self.assertRaises(Failure):
                latency.linux_sizes(Sample())

    def test_native_observer_only_reads_an_existing_file(self):
        if latency.sys.platform not in ("win32", "linux"):
            self.skipTest("allocation sampling requires Windows or Linux")
        read = latency.windows_reader() if latency.sys.platform == "win32" else latency.linux_sizes
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "clone.pavo"
            with self.assertRaises(OSError):
                read(path)
            self.assertFalse(path.exists())
            data = b"x" * 4097
            path.write_bytes(data)
            before = path.stat()
            with path.open("r+b"):
                size, allocation = read(path)
            self.assertEqual(size, len(data))
            self.assertGreaterEqual(allocation, 0)
            read(path)
            after = path.stat()
            for key in ("st_file_attributes", "st_mtime_ns", "st_ino"):
                self.assertEqual(getattr(before, key, None), getattr(after, key, None))
            self.assertEqual(path.read_bytes(), data)

    def test_exchange_error_reaps_the_child(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(latency.subprocess, "Popen") as start, \
                patch.object(latency.threading, "Timer"), \
                patch.object(latency, "exchange", side_effect=Failure("fail", "short reply")):
            proc = start.return_value.__enter__.return_value
            proc.returncode = None
            with self.assertRaisesRegex(Failure, "short reply"):
                latency.measure(["worker"], tmp, self.plan, {}, 10)
            proc.kill.assert_called_once()
            proc.wait.assert_called_once()

    def test_post_run_identity_is_checked_independently(self):
        for field in ("sourceUnchanged", "markerUnchanged", "cliUnchanged"):
            with self.subTest(field=field), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                db, cli = root / "graph.pavo", root / "worker"
                db.write_bytes(b"initial")
                cli.write_bytes(b"worker")
                marker = root / "workload-input.json"
                marker.write_bytes(encode(state(db, self.spec)))
                target = {"sourceUnchanged": db, "markerUnchanged": marker, "cliUnchanged": cli}[field]
                report = {}
                args = SimpleNamespace(scale="small", distribution="uniform", cli=cli,
                                       workspace=root, statement_cache=False, pin_writes=100, timeout=10,
                                       verify_reopen=False, windows_sparse_copy=False)
                with patch.object(latency, "install", return_value="mock"), \
                        patch.object(latency, "measure", side_effect=lambda *a: target.write_bytes(b"new")), \
                        self.assertRaises(Failure):
                    latency.run(args, report)
                self.assertIs(report[field], False)

    def test_private_copy_cleans_up_and_checks_identities_on_body_failure(self):
        spec = signature("large", "long-tail")
        with tempfile.TemporaryDirectory() as tmp, patch.object(latency, "install",
                                                               return_value="mock") as install:
            root = Path(tmp).resolve()
            source, cli = root / "graph.pavo", root / "worker"
            source.write_bytes(b"initial")
            cli.write_bytes(b"worker")
            marker = root / "workload-rebuilt.json"
            marker.write_bytes(encode(state(source, spec)))
            args = SimpleNamespace(cli=cli, workspace=root, scale="large", windows_sparse_copy=False)
            report = {}
            with self.assertRaisesRegex(RuntimeError, "interrupted"):
                with latency.private_copy(args, spec, report) as (worker, db):
                    self.assertEqual(worker, cli)
                    self.assertEqual(db.parent.parent, root)
                    self.assertFalse(db.samefile(source))
                    self.assertEqual(db.read_bytes(), source.read_bytes())
                    db.write_bytes(b"partial")
                    raise RuntimeError("interrupted")
            install.assert_called_once_with(128 * 2**20)
            self.assertFalse(db.parent.exists())
            self.assertEqual(report["fixture"], state(source, spec))
            self.assertEqual(report["limitContext"], "mock")
            self.assertIs(report["sparseCopy"], False)
            for field in ("sourceUnchanged", "markerUnchanged", "cliUnchanged"):
                self.assertIs(report[field], True)
            marker.write_bytes(b"{}")
            with self.assertRaises(Failure), latency.private_copy(args, spec, {}):
                self.fail("unexpected entry with a mismatched marker")
            install.assert_called_once()

    def test_reopen_write_count_checks_both_targets_and_keeps_control_fixed(self):
        initial = dict(nodes=100, edges=1000, logicalBytes=10000)
        default = latency.reopen_frames(initial)
        self.assertEqual(default, latency.reopen_frames(initial, writes=100))
        metrics = dict(exit=0, peakRssBytes=4096, streamFileBytes={"stderr": 0})
        with tempfile.TemporaryDirectory() as tmp, patch.object(latency.meter, "execute") as worker:
            db = Path(tmp) / "clone.pavo"
            db.write_bytes(b"closed")
            for bad in (-1, 102, True, False, 1.0, "1", None):
                with self.subTest(bad=bad), self.assertRaises(Failure):
                    latency.reopen("cli", db, initial, 60, writes=bad)
            worker.assert_not_called()
            for writes in (0, 1, 99, 100, 101):
                frames = list(default)
                frames[1] = dict(default[1], rows=[[1, 1_000_001 + writes]])
                frames[3] = dict(default[3], rows=[[2, 1_000_002 + writes]])
                with self.subTest(writes=writes):
                    self.assertEqual(latency.reopen_frames(initial, writes=writes), frames)
                    worker.return_value = metrics, b"".join(map(encode, frames)), ""
                    result = latency.reopen("cli", db, initial, 60, writes=writes)
                    self.assertEqual(result["verifiedNodes"], 3)
                    self.assertEqual(worker.call_args.kwargs["script"], latency.reopen_script())
                    with self.assertRaises(Failure):
                        latency.reopen("cli", db, initial, 60, writes=(writes + 1) % 102)

    def test_reopen_checks_both_changes_control_and_fresh_session(self):
        initial = dict(nodes=100, edges=1000, logicalBytes=10000)
        info = dict(initial, type="done", revision=0, pinnedRevision=None, hasIndexes=True,
                    audits=1, writable=False)
        replies = [info]
        for k, score in enumerate((1_000_101, 1_000_102, 1_000_003), 1):
            replies += [dict(type="batch", columns=["id", "score"], rows=[[k, score]]),
                        dict(type="done", revision=0)]
        frames = list(map(encode, replies))
        metrics = dict(exit=0, peakRssBytes=4096, streamFileBytes={"stderr": 0})
        with tempfile.TemporaryDirectory() as tmp, patch.object(latency.meter, "execute") as worker:
            db = Path(tmp) / "clone.pavo"
            db.write_bytes(b"closed")
            worker.return_value = metrics, b"".join(frames), ""
            actual = latency.reopen("cli", db, initial, 60)
            self.assertEqual(actual["verifiedNodes"], 3)
            self.assertEqual(actual["fileSha256"], hashlib.sha256(b"closed").hexdigest())
            argv, directory = worker.call_args.args
            self.assertEqual(directory, db.parent)
            self.assertEqual(argv, ["cli", "--disk-session", db, "--max-graph-bytes", "4294967296"])
            sent = list(map(json.loads, worker.call_args.kwargs["script"].splitlines()))
            self.assertEqual([f["op"] for f in sent], ["info"] + ["query", "next"] * 3)
            self.assertEqual([f["params"]["id"] for f in sent[1::2]], [1, 2, 3])
            for pos, field, value in ((0, "writable", True), (0, "revision", 100),
                                      (1, "rows", [[1, 1_000_001]]), (3, "rows", [[2, 1_000_002]]),
                                      (5, "rows", [[3, 1_000_103]]), (6, "revision", False)):
                trial = frames.copy()
                trial[pos] = encode(dict(replies[pos], **{field: value}))
                worker.return_value = metrics, b"".join(trial), ""
                with self.subTest(pos=pos, field=field), self.assertRaises(Failure):
                    latency.reopen("cli", db, initial, 60)
            raw = b"".join(frames)
            for wrong in (raw[:-1], raw + b"\n", raw.replace(b'"rows":', br'"r\u006fws":[],"rows":', 1)):
                worker.return_value = metrics, wrong, ""
                with self.assertRaises((ValueError, Failure)):
                    latency.reopen("cli", db, initial, 60)
            for m in (dict(metrics, exit=1), dict(metrics, timeoutSeconds=60),
                      dict(metrics, streamFileBytes={"stderr": 1}), dict(metrics, peakRssBytes=2**29)):
                worker.return_value = m, raw, ""
                with self.assertRaises(Failure):
                    latency.reopen("cli", db, initial, 60)

            def changed(*args, **kwargs):
                db.write_bytes(b"new")
                return metrics, raw, ""

            worker.side_effect = changed
            with self.assertRaises(Failure):
                latency.reopen("cli", db, initial, 60)

    def test_sparse_flag_rejects_links_wrong_file_and_unverified_result(self):
        def entry(flags=0, inode=1, links=1):
            return SimpleNamespace(st_mode=0o100600, st_nlink=links, st_dev=1, st_ino=inode,
                                   st_file_attributes=flags)

        with tempfile.TemporaryDirectory() as tmp, patch.object(latency.sys, "platform", "win32"), \
                patch.dict(latency.os.environ, SystemRoot=tmp), \
                patch.object(latency.subprocess, "run") as call, patch.object(Path, "lstat") as meta:
            path = Path(tmp) / "clone.pavo"
            sparse = latency.stat.FILE_ATTRIBUTE_SPARSE_FILE
            for target, old in ((path, entry(links=2)), (path, entry(latency.stat.FILE_ATTRIBUTE_REPARSE_POINT)),
                                (path.with_name("graph.pavo"), entry())):
                meta.return_value = old
                with self.assertRaises(Failure):
                    latency.mark_sparse(target)
            call.assert_not_called()
            meta.side_effect = [entry(), entry(sparse)]
            latency.mark_sparse(path)
            self.assertEqual(call.call_args.args[0], [Path(tmp) / "System32/fsutil.exe",
                                                      "sparse", "setflag", path])
            self.assertTrue(call.call_args.kwargs["check"])
            for after in (entry(), entry(sparse, inode=2), entry(sparse, links=2),
                          entry(sparse | latency.stat.FILE_ATTRIBUTE_REPARSE_POINT)):
                meta.side_effect = [entry(), after]
                with self.assertRaises(Failure):
                    latency.mark_sparse(path)
            meta.side_effect = [entry()]
            call.side_effect = subprocess.CalledProcessError(1, "fsutil")
            with self.assertRaises(subprocess.CalledProcessError):
                latency.mark_sparse(path)

    def test_invalid_pin_or_platform_does_not_create_a_report(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(latency.sys, "platform", "linux"), \
                patch.object(latency, "install") as install, redirect_stderr(io.StringIO()):
            out = Path(tmp) / "never.json"
            args = ["--workspace", tmp, "--scale", "small", "--distribution", "uniform",
                    "--report", str(out), "--revision", "a" * 40]
            for bad in (["--pin-writes", "-1"], ["--pin-writes", "101"], ["--windows-sparse-copy"]):
                with self.subTest(options=bad), self.assertRaises(SystemExit) as exc:
                    latency.main(args + bad)
                self.assertEqual(exc.exception.code, 2)
                self.assertFalse(out.exists())
            install.assert_not_called()

    def test_timeout_preserves_source_and_failure_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db, out = root / "graph.pavo", root / "result.json"
            db.write_bytes(b"test fixture")
            marker = root / "workload-input.json"
            marker.write_bytes(encode(state(db, self.spec)))
            argv = ["--cli", __file__, "--revision", "a" * 40, "--workspace", tmp,
                    "--scale", "small", "--distribution", "uniform", "--report", str(out),
                    "--statement-cache", "--timeout", "10"]

            def interrupted(command, cwd, plan, report, timeout):
                private = Path(command[command.index("--disk-session") + 1])
                self.assertIn("--statement-cache", command)
                self.assertFalse(private.samefile(db))
                self.assertEqual(private.read_bytes(), db.read_bytes())
                private.write_bytes(b"partial")
                raise subprocess.TimeoutExpired(command, timeout)

            with patch.object(latency, "install", return_value="mock") as install, \
                    patch.object(latency, "measure", side_effect=interrupted) as run, \
                    redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                self.assertEqual(latency.main(argv), 1)
                install.assert_called_once_with(128 * 2**20)
                self.assertEqual(db.read_bytes(), b"test fixture")
                raw = out.read_bytes()
                record = json.loads(raw)
                self.assertEqual(record["status"], "FAIL")
                self.assertIn("TimeoutExpired", record["error"])
                for field in ("sourceUnchanged", "markerUnchanged", "cliUnchanged"):
                    self.assertIs(record[field], True)
                self.assertEqual(latency.main(argv), 1)
                self.assertEqual(out.read_bytes(), raw)
                run.assert_called_once()
