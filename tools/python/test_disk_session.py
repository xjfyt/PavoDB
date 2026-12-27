"""Exercise ordinary commits, disk batches and write receipts over real pipes."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from pavodb import DiskSession, PavoError, Session


PEER = """
import json, sys
script = json.loads(sys.argv[1])
sys.stdout.reconfigure(newline="\\n")
for line in sys.stdin.buffer:
    op = json.loads(line)["op"]
    if op == "info" and not (isinstance(script, list) and script and script[0][0] == "info"):
        print('{"type":"done","revision":0}')
        continue
    if isinstance(script, list):
        expected, reply = script.pop(0)
        if op != expected:
            sys.exit(1)
    elif op == "set":
        reply = script
    else:
        sys.exit(1)
    if reply is None:
        break
    if "raw" in reply:
        print(reply["raw"])
        continue
    if "repeat" in reply:
        reply["rows"] *= reply.pop("repeat")
    stop = reply.pop("exitAfter", False)
    pad_to = reply.pop("padTo", 0)
    print(json.dumps(reply).ljust(pad_to))
    if stop:
        break
"""
DONE = {"type": "done", "revision": 0}
BATCH = {"type": "batch", "columns": ["id", "score"], "rows": [[1, 2]]}
EMPTY = dict(BATCH, rows=[])
BUDGET = {"type": "error", "code": "budget", "message": "limit"}
STORAGE = {"type": "error", "code": "storage", "message": "write failed"}
RUNNER = os.environ.get("PAVO_RUNNER", Path(__file__).resolve().parents[2] / "target/debug" /
                        ("pavo-runner.exe" if os.name == "nt" else "pavo-runner"))
CLI = os.environ.get("PAVO_CLI", Path(RUNNER).with_name("pavo.exe" if os.name == "nt" else "pavo"))
COMMIT_PEER = """
import json, sys, time
for op in ("open", "begin", "commit"):
    request = json.loads(input())
    if request["op"] != op or (op == "begin" and request["readOnly"] is not json.loads(sys.argv[1])):
        sys.exit(1)
    if op == "commit":
        print("commit", file=sys.stderr, flush=True)
        if sys.argv[2] == "timeout":
            time.sleep(8)
        elif sys.argv[2] == "duplicate":
            print('{"ok":false,"ok":true,"columns":[],"rows":[],"more":false,'
                  '"inTransaction":false,"id":%d}' % request["id"])
        break
    print(json.dumps(dict(id=request["id"], ok=True, columns=[], rows=[], more=False,
                          inTransaction=op == "begin")))
"""


class RunnerCommitErrors(unittest.TestCase):
    def test_lost_commit_reply_is_uncertain_only_for_a_writer(self):
        spawn = subprocess.Popen
        for read_only in (True, False):
            for stage in ("transport", "timeout", "duplicate"):
                def start(args, **kwargs):
                    kwargs["stderr"] = subprocess.PIPE
                    proc = spawn([sys.executable, "-I", "-S", "-u", "-c", COMMIT_PEER,
                                  json.dumps(read_only), stage], **kwargs)
                    self.addCleanup(proc.stderr.close)
                    return proc

                with self.subTest(read_only=read_only, stage=stage), patch("pavodb.subprocess.Popen", start):
                    with Session(runner=sys.executable, timeout=5) as db:
                        proc = db._proc
                        with self.assertRaises(PavoError) as failure:
                            with db.transaction(read_only=read_only):
                                if stage == "timeout":
                                    db._timeout = 0.15
                        self.assertEqual(failure.exception.stage, "transport" if stage == "duplicate" else stage)
                        self.assertIs(failure.exception.commit_unknown, not read_only)
                        self.assertIs("Reopen" in str(failure.exception), not read_only)
                        self.assertIsNotNone(proc.returncode)
                        self.assertEqual(proc.stderr.read().strip(), b"commit")
                        with self.assertRaisesRegex(RuntimeError, "closed"):
                            db.query("RETURN 1")

    def test_import_receipt_is_rejected_before_storage_commit(self):
        with Session(runner=RUNNER) as db:
            completed = False
            with self.assertRaises(PavoError) as failure:
                with db.transaction(read_only=False):
                    db.query("CREATE NODE TABLE PavoImportV1(ticket STRING PRIMARY KEY,digest STRING)")
                    db.query("CREATE (:PavoImportV1 {ticket:'format',digest:'pavodb/import/v1'})")
                    completed = True
            self.assertTrue(completed)
            self.assertEqual(failure.exception.stage, "import")
            self.assertFalse(failure.exception.commit_unknown)
            with self.assertRaisesRegex(RuntimeError, "closed"):
                db.query("RETURN 1")

    def test_storage_failure_at_write_commit_is_conservatively_unknown(self):
        for read_only, stage, unknown in [(False, "storage", True), (True, "storage", False),
                                          (False, "constraint", False)]:
            with self.subTest(read_only=read_only, stage=stage):
                with Session(runner=RUNNER) as db:
                    rpc = db._rpc

                    def lose_ack(op, **fields):
                        reply = rpc(op, **fields)
                        if op == "commit":
                            raise PavoError(stage, "simulated failure")
                        return reply

                    with patch.object(db, "_rpc", lose_ack), self.assertRaises(PavoError) as failure:
                        with db.transaction(read_only=read_only):
                            if not read_only:
                                db.query("CREATE NODE TABLE V(id INT64 PRIMARY KEY)")
                    self.assertEqual(failure.exception.stage, stage)
                    self.assertIs(failure.exception.commit_unknown, unknown)
                    with self.assertRaisesRegex(RuntimeError, "closed"):
                        db.query("RETURN 1")


class DiskPeer(unittest.TestCase):
    def peer(self, reply, *, profile_open=False, statement_cache=False):
        spawn = subprocess.Popen

        def start(args, **kwargs):
            self.assertEqual(args[1], "--disk-session")
            self.assertIs("--profile-open" in args, profile_open)
            self.assertEqual(args.count("--statement-cache"), int(statement_cache))
            return spawn([sys.executable, "-I", "-S", "-u", "-c", PEER, json.dumps(reply)], **kwargs)

        # Only the SDK's ordinary file preflight touches this local test file.
        with patch("pavodb.subprocess.Popen", start):
            db = DiskSession(__file__, cli=sys.executable, write=True, timeout=5,
                             profile_open=profile_open, statement_cache=statement_cache)
        self.addCleanup(db.close)
        return db


class DiskSnapshots(DiskPeer):
    def test_scoped_read_of_old_value_releases_on_error_and_keeps_committed_write(self):
        seed = (b"CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64);"
                b"CREATE (:V {id:1,score:42});")
        point = "MATCH (v:V {id:1}) RETURN v.score AS score"
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "scores.pavo"
            subprocess.run([CLI, "--create", path, "--script", "--atomic"], input=seed,
                           check=True, timeout=30, stdout=subprocess.DEVNULL)
            with DiskSession(path, cli=CLI, write=True) as db:
                with self.assertRaisesRegex(LookupError, "caller"):
                    with db.pinned() as revision:
                        self.assertEqual(revision, 0)
                        db.set("V", "score", [{"key": 1, "value": 41}])
                        self.assertEqual(db.info()["pinnedRevision"], revision)
                        with db.pages(point, pinned=True) as pages:
                            self.assertEqual(next(pages).rows, [[42]])
                            raise LookupError("caller")
                self.assertIsNone(db.info()["pinnedRevision"])
                self.assertEqual(db.query(point).rows, [[41]])
                with db.pinned() as revision:
                    self.assertEqual(revision, 1)
                    self.assertEqual(db.query(point, pinned=True).rows, [[41]])
                self.assertIsNone(db.info()["pinnedRevision"])

    def test_scope_only_releases_its_own_successful_pin(self):
        script = [("pin", BUDGET), ("pin", DONE), ("unpin", DONE),
                  ("pin", DONE), ("unpin", DONE), ("pin", DONE), ("unpin", DONE)]
        with self.peer(script) as db:
            with self.assertRaisesRegex(PavoError, "budget"), db.pinned():
                self.fail("rejected pin")
            db.pin()
            with self.assertRaisesRegex(PavoError, "transaction"), db.pinned():
                self.fail("borrowed manual pin")
            db.unpin()
            with db.pinned():
                with self.assertRaisesRegex(PavoError, "transaction"), db.pinned():
                    self.fail("nested pin")
                for op in (db.pin, db.unpin):
                    with self.assertRaisesRegex(PavoError, "transaction"):
                        op()
            db.pin()
            db.unpin()

    def test_release_failure_closes_session_without_masking_body_error(self):
        for reply, stage in [(BUDGET, "budget"), (None, "transport")]:
            for body_error in (None, LookupError("caller")):
                script = [("pin", DONE), ("unpin", reply)]
                with self.subTest(stage=stage, error=body_error), self.peer(script) as db:
                    with self.assertRaises(LookupError if body_error else PavoError) as failure:
                        with db.pinned():
                            if body_error:
                                raise body_error
                    if body_error:
                        self.assertIs(failure.exception, body_error)
                    else:
                        self.assertEqual(failure.exception.stage, stage)
                    with self.assertRaisesRegex(RuntimeError, "closed"):
                        db.info()

    def test_terminated_session_skips_release_and_preserves_unknown_commit(self):
        for reply, stage in [(dict(STORAGE, commitUnknown=True), "storage"), (None, "transport")]:
            with self.subTest(stage=stage), self.peer([("pin", DONE), ("set", reply)]) as db:
                with patch.object(db, "unpin", wraps=db.unpin) as release:
                    with self.assertRaises(PavoError) as failure, db.pinned():
                        db.set("V", "score", [{"key": 1, "value": 41}])
                    release.assert_not_called()
                self.assertEqual(failure.exception.stage, stage)
                self.assertTrue(failure.exception.commit_unknown)
                self.assertIsNone(db._proc)

    def test_closed_session_cannot_report_a_successful_release(self):
        with self.peer([("pin", DONE)]) as db:
            with self.assertRaisesRegex(PavoError, "transport"), db.pinned():
                db.close()
        with self.peer([("pin", DONE), ("set", None)]) as db:
            with self.assertRaisesRegex(PavoError, "transport"), db.pinned():
                with self.assertRaises(PavoError) as write:
                    db.set("V", "score", [{"key": 1, "value": 41}])
                self.assertTrue(write.exception.commit_unknown)

    def test_optional_info_pin_must_match_exactly(self):
        with self.assertRaisesRegex(PavoError, "transport"):
            self.peer([("info", dict(DONE, pinnedRevision=0))])
        for wrong in (None, 1, False, 0.0, "0"):
            script = [("pin", DONE), ("info", dict(DONE, pinnedRevision=wrong))]
            with self.subTest(wrong=wrong), self.peer(script) as db:
                with self.assertRaisesRegex(PavoError, "transport"), db.pinned():
                    db.info()
                self.assertIsNone(db._proc)


class DiskReadPages(DiskPeer):
    def assert_retired(self, db, proc, failure):
        self.assertEqual(failure.exception.stage, "transport")
        self.assertFalse(failure.exception.commit_unknown)
        self.assertIsNotNone(proc.returncode)
        self.assertFalse(db._watchdog.is_alive())
        with self.assertRaisesRegex(RuntimeError, "closed"):
            db.info()

    def test_invalid_batches_never_return_a_merged_result(self):
        for frames in ([DONE], [dict(BATCH, columns=[], rows=[])], [dict(BATCH, repeat=2)],
                       [BATCH, dict(BATCH, columns=["score", "id"])], [BATCH, EMPTY],
                       [EMPTY, BATCH], [BATCH, dict(DONE, revision=1)], [BATCH, None]):
            script = [("query", frames[0])] + [("next", f) for f in frames[1:] + [DONE]]
            with self.subTest(frames=frames), self.peer(script) as db:
                proc = db._proc
                with self.assertRaises(PavoError) as failure:
                    db.query("q", page_size=1)
                self.assert_retired(db, proc, failure)

    def test_nested_response_keys_are_unique_per_object_after_unescaping(self):
        doc = {"": "\\", 'key:[]"{\\': ['图:"', "\\\\", {"k": 1}, {"k": 2}]}
        good = dict(BATCH, columns=["doc"], rows=[[doc]])
        bad = {"raw": r'{"type":"batch","columns":["doc"],"rows":[[{"k":1,"\u006b":2}]]}'}
        script = [("query", good), ("next", DONE), ("query", bad), ("next", DONE)]
        with self.peer(script) as db:
            proc = db._proc
            self.assertEqual(db.query("q").rows, [[doc]])
            with self.assertRaises(PavoError) as failure:
                db.query("q")
            self.assert_retired(db, proc, failure)

    def test_rejects_nonfinite_numbers_and_byte_order_marks(self):
        for number in ("NaN", "Infinity", "-Infinity", "1e999", "-1e999", "bom"):
            bad = '{"type":"batch","columns":["x"],"rows":[[%s]]}'
            raw = "\ufeff" + (bad % "1") if number == "bom" else bad % number
            script = [("query", {"raw": raw}), ("next", DONE)]
            with self.subTest(number=number), self.peer(script) as db:
                proc = db._proc
                with self.assertRaises(PavoError) as failure:
                    db.query("q")
                self.assert_retired(db, proc, failure)

    def test_cancel_needs_an_ack_even_if_the_peer_has_already_exited(self):
        for reply in (DONE, BUDGET, None, "exit"):
            script = [("query", dict(BATCH, exitAfter=reply == "exit")), ("cancel", reply)]
            with self.subTest(reply=reply), self.peer(script) as db:
                proc = db._proc
                with self.assertRaises(PavoError) as failure:
                    with db.pages("q") as pages:
                        self.assertEqual(next(pages).rows, BATCH["rows"])
                        if reply == "exit":
                            proc.wait(timeout=5)
                self.assert_retired(db, proc, failure)

    def test_valid_cancel_and_late_budget_error_keep_session_usable(self):
        cancel = {"type": "error", "code": "cancelled", "message": "cancelled"}
        script = [("query", BATCH), ("cancel", cancel), ("query", BATCH), ("next", BUDGET),
                  ("query", EMPTY), ("next", DONE)]
        with self.peer(script) as db:
            with db.pages("q") as pages:
                next(pages)
            with self.assertRaises(PavoError) as failure:
                db.query("q")
            self.assertEqual(failure.exception.stage, "budget")
            result = db.query("empty")
            self.assertEqual((result.columns, result.rows), (EMPTY["columns"], []))

    def test_pages_do_not_share_mutable_schema_and_large_batches_preserve_order(self):
        batch = dict(BATCH, columns=["x", "x"], rows=[[None, 1]], repeat=4096)
        script = [("query", BATCH), ("next", BATCH), ("next", DONE),
                  ("query", batch), ("next", dict(batch, rows=[[2, 3]])), ("next", DONE)]
        with self.peer(script) as db:
            with db.pages("q", page_size=1) as pages:
                first = next(pages)
                first.columns.reverse()
                first.rows.clear()
                self.assertEqual(next(pages).columns, BATCH["columns"])
                self.assertIsNone(next(pages, None))
            result = db.query("big", page_size=4096)
            self.assertEqual(result.columns, ["x", "x"])
            self.assertEqual(result.rows, [[None, 1]] * 4096 + [[2, 3]] * 4096)

    def test_explain_is_one_batch_independent_of_query_page_size(self):
        plan = dict(BATCH, columns=["operator", "detail", "estimatedReads"],
                    rows=[["Scan", "", 1], ["Project", "", None]])
        script = [("explain", plan), ("next", DONE), ("explain", plan), ("next", plan), ("next", DONE)]
        with self.peer(script) as db:
            proc = db._proc
            self.assertEqual(db.query("q", explain=True, page_size=1).rows, plan["rows"])
            with self.assertRaises(PavoError) as failure:
                db.query("q", explain=True)
            self.assert_retired(db, proc, failure)

    def test_final_revision_matches_the_requested_snapshot_after_write_and_noop(self):
        current = dict(DONE, revision=1)
        script = [("pin", DONE), ("set", dict(current, changed=1, encodedBytes=32)),
                  ("set", dict(current, changed=0, encodedBytes=0)),
                  ("query", BATCH), ("next", DONE), ("query", BATCH), ("next", current),
                  ("query", BATCH), ("next", current)]
        with self.peer(script) as db:
            proc = db._proc
            db.pin()
            for _ in range(2):
                db.set("V", "score", [{"key": 1, "value": 20}])
            self.assertEqual(db.query("q", pinned=True).rows, BATCH["rows"])
            self.assertEqual(db.query("q").rows, BATCH["rows"])
            with self.assertRaises(PavoError) as failure:
                db.query("q", pinned=True)
            self.assert_retired(db, proc, failure)


STEP = dict(operator="NodeScan", detail="V", estimatedReads=2, calls=1, actualReads=1,
            nodeRecords=1, edgeRecords=0)
PROFILE = dict(complete=True, operators=[STEP], rows=1, matchedRows=1, batches=1,
               steps=5, bytes=49, timing=None)
TIMING = dict(firstRowNs=1, lastRowNs=2, consumerNs=3, elapsedNs=5)


class DiskProfiles(DiskPeer):
    def test_disk_frame_limits_exclude_lf_and_count_utf8_bytes(self):
        mib = 1024 * 1024
        req = dict(op="profile", query="图", params={}, batchRows=256, pinned=False, timing=False)
        size = len(json.dumps(req, ensure_ascii=False, separators=(",", ":")).encode())
        query = req["query"] + "x" * (mib - size)
        exact = dict(DONE, profile=PROFILE, padTo=16 * mib)
        script = [("profile", BATCH), ("next", exact),
                  ("profile", BATCH), ("next", dict(exact, padTo=16 * mib + 1))]
        with self.peer(script) as db:
            with self.assertRaisesRegex(ValueError, "exceeds 1 MiB"):
                db.profile(query + "x")
            self.assertEqual(db.profile(query).profile, PROFILE)
            observed = []
            with self.assertRaises(PavoError) as failure:
                db.query("q", on_profile=lambda *args: observed.append(args))
            self.assertEqual(failure.exception.stage, "transport")
            self.assertEqual(observed, [])
            with self.assertRaisesRegex(RuntimeError, "closed"):
                db.info()

    def test_conflicting_replies_never_invoke_a_profile_callback(self):
        success = dict(DONE, profile=PROFILE)
        partial = dict(PROFILE, complete=False)
        repeated = json.dumps(success).replace('"actualReads":', r'"\u0061ctualReads":0,"actualReads":')
        for page, reply in [
                (BATCH, {"raw": repeated}),
                (BATCH, dict(success, code="budget", message="limit")),
                (BATCH, dict(success, changed=0, encodedBytes=0)),
                (BATCH, dict(success, rows=[])),
                (BATCH, dict(success, complete=False)),
                (BATCH, dict(BUDGET, revision=0, profile=partial)),
                (dict(BATCH, error="failed"), success)]:
            with self.subTest(page=page, reply=reply), self.peer([("profile", page), ("next", reply)]) as db:
                observed = []
                with self.assertRaises(PavoError) as failure:
                    db.query("q", on_profile=lambda *args: observed.append(args))
                self.assertEqual(failure.exception.stage, "transport")
                self.assertFalse(failure.exception.commit_unknown)
                self.assertEqual(observed, [])
                with self.assertRaisesRegex(RuntimeError, "closed"):
                    db.info()

    def test_success_cancellation_and_error_are_scoped_to_one_operation(self):
        partial = dict(PROFILE, complete=False, rows=2, matchedRows=2, batches=2)
        cancel = dict(type="error", code="cancelled", message="cancelled", profile=partial)
        timed = dict(PROFILE, timing=TIMING)
        script = [("profile", BATCH), ("next", BATCH), ("cancel", cancel),
                  ("profile", BATCH), ("next", dict(DONE, profile=timed)),
                  ("profile", BATCH), ("next", dict(BUDGET, profile=partial)),
                  ("query", EMPTY), ("next", DONE)]
        with self.peer(script) as db:
            observed = []
            with db.pages("q", page_size=1, on_profile=lambda *p: observed.append(p)) as pages:
                next(pages).rows.clear()
                next(pages).columns.reverse()
                self.assertEqual(observed, [])
            self.assertEqual(observed, [(partial, None)])
            result = db.profile("q", timing=True)
            self.assertEqual((result.rows, result.revision, result.profile), (BATCH["rows"], 0, timed))
            # A callback for the next page exceeds the transport frame limit.
            with self.assertRaises(PavoError) as error:
                db.profile("q", page_size=1)
            self.assertEqual((error.exception.stage, error.exception.profile), ("budget", partial))
            self.assertEqual(db.query("empty").rows, [])

    def test_inconsistent_success_never_reaches_the_caller(self):
        invalid = [dict(complete=False), dict(rows=True), dict(batches=2), dict(bytes=-1),
                   dict(steps=6), dict(bytes=50), dict(operators=[]), dict(operators=[dict(STEP, calls=None)]),
                   dict(timing=dict(TIMING, firstRowNs=3)), dict(timing=dict(TIMING, consumerNs=6))]
        replies = [DONE, dict(DONE, revision=1, profile=PROFILE)]
        replies.extend(dict(DONE, profile=dict(PROFILE, **edits)) for edits in invalid)
        for reply in replies:
            timed = bool(reply.get("profile", {}).get("timing"))
            with self.subTest(reply=reply), self.peer([("profile", BATCH), ("next", reply)]) as db:
                with self.assertRaises(PavoError) as failure:
                    db.profile("q", timing=timed, steps=5, byte_limit=49)
                self.assertEqual(failure.exception.stage, "transport")
                with self.assertRaisesRegex(RuntimeError, "closed"):
                    db.info()

    def test_malformed_cancellation_cannot_deliver_a_successful_report(self):
        cancel = dict(type="error", code="cancelled", message="cancelled")
        for reply in [cancel, dict(cancel, profile=PROFILE), dict(cancel, profile=dict(PROFILE, complete=False, rows=0))]:
            with self.peer([("profile", BATCH), ("cancel", reply)]) as db:
                observed = []
                with self.assertRaises(PavoError) as failure:
                    with db.pages("q", on_profile=lambda *p: observed.append(p)) as pages:
                        next(pages)
                self.assertEqual(failure.exception.stage, "transport")
                self.assertEqual(observed, [])

    def test_open_audit_requires_consistent_counts_and_times(self):
        audit = dict(nodes=1, edges=1, primaryKeys=1, propertyKeys=0, outgoingKeys=1, incomingKeys=1,
                     endpointChecks=1, endpointHits=1, denseEdges=1, wideEdges=0, packedEdges=0,
                     directEdges=0, nodePassNs=1, edgePassNs=2, finishNs=3, auditNs=6, openNs=8)
        info = dict(DONE, nodes=1, edges=1, audits=1, propertyIndexes=[], openAudit=audit)
        for edits in [dict(incomingKeys=0), dict(wideEdges=1), dict(endpointHits=2),
                      dict(finishNs=4), dict(openNs=5), dict(propertyKeys=True)]:
            with self.subTest(edits=edits), self.assertRaisesRegex(PavoError, "transport"):
                self.peer([("info", dict(info, openAudit=dict(audit, **edits)))], profile_open=True)
        changed = dict(info, openAudit=dict(audit, openNs=9))
        script = [("info", info), ("info", info), ("info", info), ("info", changed)]
        with self.peer(script, profile_open=True) as db:
            db.info()["openAudit"]["openNs"] = 9
            self.assertEqual(db.info()["openAudit"], audit)
            with self.assertRaisesRegex(PavoError, "transport"):
                db.info()
            with self.assertRaisesRegex(RuntimeError, "closed"):
                db.info()


class StatementCache(DiskPeer):
    empty = dict(entries=0, bytes=0, maxEntries=2, maxBytes=128,
                 hits=0, misses=0, evictions=0, skipped=0)

    def test_opt_in_requires_a_fresh_cache(self):
        with patch("pavodb.subprocess.Popen") as launch:
            with self.assertRaisesRegex(ValueError, "statement_cache"):
                DiskSession(__file__, cli=sys.executable, statement_cache=1)
            launch.assert_not_called()
        info = dict(DONE, statementCache=self.empty)
        for enabled, frame in [(False, info), (True, DONE),
                               (True, dict(DONE, statementCache=dict(self.empty, misses=1)))]:
            with self.subTest(frame=frame), self.assertRaises(PavoError) as error:
                self.peer([("info", frame)], statement_cache=enabled)
            self.assertEqual(error.exception.stage, "transport")

    def test_cache_counters_are_bounded_and_independent_of_returned_frames(self):
        first = ("info", dict(DONE, statementCache=self.empty))
        stats = dict(self.empty, entries=1, bytes=63, misses=1)
        warm = ("info", dict(DONE, statementCache=stats))
        for edits in [dict(entries=3, misses=3), dict(bytes=129), dict(bytes=0), dict(hits=True),
                      dict(misses=2**53), dict(skipped=1), dict(evictions=-1), dict(maxBytes=129),
                      dict(entries=0, bytes=0, misses=0)]:
            last = ("info", dict(DONE, statementCache=dict(stats, **edits)))
            script = [first, ("query", BATCH), ("next", DONE), warm, warm, last]
            with self.subTest(edits=edits), self.peer(script, statement_cache=True) as db:
                db.query("q")
                db.info()["statementCache"]["misses"] += 1
                self.assertEqual(db.info()["statementCache"], stats)
                with self.assertRaises(PavoError) as error:
                    db.info()
                self.assertEqual(error.exception.stage, "transport")
                with self.assertRaisesRegex(RuntimeError, "closed"):
                    db.info()


class DiskWriteErrors(DiskPeer):
    def test_unknown_or_legacy_storage_error_closes_cleanly(self):
        for reply in (dict(STORAGE, commitUnknown=True), STORAGE):
            with self.subTest(reply=reply), self.peer(reply) as db:
                proc = db._proc
                with self.assertRaises(PavoError) as failure:
                    db.set("V", "score", [{"key": 1, "value": 20}])
                self.assertEqual(failure.exception.stage, "storage")
                self.assertTrue(failure.exception.commit_unknown)
                self.assertIn("Reopen", str(failure.exception))
                self.assertEqual(proc.returncode, 0)
                with self.assertRaisesRegex(RuntimeError, "closed"):
                    db.info()

    def test_precommit_rejection_keeps_session_usable(self):
        for reply in (dict(STORAGE, commitUnknown=False), dict(STORAGE, code="transaction")):
            with self.subTest(reply=reply), self.peer(reply) as db:
                with self.assertRaises(PavoError) as failure:
                    db.set("V", "score", [{"key": 1, "value": 20}])
                self.assertEqual(failure.exception.stage, reply["code"])
                self.assertFalse(failure.exception.commit_unknown)
                self.assertEqual(db.info()["revision"], 0)

    def test_missing_or_invalid_receipt_is_uncertain(self):
        for reply in (None, dict(STORAGE, commitUnknown=0), dict(STORAGE, commitUnknown="false"),
                      {"raw": '{"type":"error","type":"done","revision":1,"changed":1,"encodedBytes":32}'},
                      {"raw": '{"type":"error","code":"storage","message":"failed",'
                              r'"commitUnknown":true,"commit\u0055nknown":false}'},
                      dict(STORAGE, changed=0, commitUnknown=False),
                      dict(DONE, changed=0, encodedBytes=0, statementCache=StatementCache.empty),
                      dict(DONE, revision=1, changed=1, encodedBytes=32, code="storage"),
                      {"type": "done", "revision": 1},
                      {"type": "done", "revision": 1, "changed": True, "encodedBytes": 32},
                      {"type": "done", "revision": 1, "changed": 1, "encodedBytes": 0},
                      {"type": "done", "revision": 1, "changed": 2, "encodedBytes": 64},
                      {"type": "done", "revision": 0, "changed": 1, "encodedBytes": 32},
                      {"type": "done", "revision": 1, "changed": 0, "encodedBytes": 0},
                      {"type": "batch", "columns": [], "rows": []}):
            with self.subTest(reply=reply), self.peer(reply) as db:
                with self.assertRaises(PavoError) as failure:
                    db.set("V", "score", [{"key": 1, "value": 20}])
                self.assertEqual(failure.exception.stage, "transport")
                self.assertTrue(failure.exception.commit_unknown)
                with self.assertRaisesRegex(RuntimeError, "closed"):
                    db.info()
