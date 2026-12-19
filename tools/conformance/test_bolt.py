"""Offline, standard-library tests of the local Bolt reference harness."""
import json
from types import SimpleNamespace
import subprocess
import sys
import unittest
from unittest.mock import MagicMock, patch

import bolt
import bolt_reference as ref


def result(keys, rows, created=0, deleted=0):
    output = MagicMock()
    output.keys.return_value = keys
    output.__iter__.return_value = [SimpleNamespace(values=lambda row=row: row) for row in rows]
    output.consume.return_value.counters = SimpleNamespace(
        nodes_created=created, nodes_deleted=deleted)
    return output


class Missing(Exception):
    code = ref.MISSING


def transaction(name="pavotest", count=0):
    tx = MagicMock()
    tx.__enter__.return_value = tx

    def run(query, params=None):
        if query == "CALL db.info() YIELD name RETURN name":
            return result(["name"], [[name]])
        if query == "MATCH (n) RETURN count(*) AS n":
            return result(["n"], [[count + tx.inserts]])
        if query == "RETURN $p AS v":
            return result(["v"], [[params["p"]]])
        if query == "UNWIND $items AS i RETURN i ORDER BY i":
            return result(["i"], [[i] for i in sorted(params["items"])])
        if query == "CREATE (p:PavoBoltProbe {k: $k}) RETURN p.k AS k":
            tx.inserts += 1
            return result(["k"], [[params["k"]]], created=1)
        if query == "RETURN $missing AS v":
            raise Missing("not for the report")
        if query == "CREATE (p:PavoBoltProbe) DELETE p":
            return result([], [], created=1, deleted=1)
        raise AssertionError(query)

    tx.run.side_effect = run
    tx.inserts = 0
    return tx


def fixture(txs):
    driver = MagicMock()
    driver.get_server_info.return_value = SimpleNamespace(agent="Neo4j/5.26.0",
                                                         protocol_version=(5, 8))
    session = driver.session.return_value.__enter__.return_value
    session.begin_transaction.side_effect = txs
    session.last_bookmarks.return_value.raw_values = {"not for the report"}
    return driver, session


class BoltTests(unittest.TestCase):
    def test_reference_and_clean_commit(self):
        txs = [transaction() for _ in range(8)]
        driver, session = fixture(txs)
        api = MagicMock()
        api.driver.return_value.__enter__.return_value = driver
        with patch.dict(sys.modules, neo4j=SimpleNamespace(GraphDatabase=api)), \
             patch.object(ref.importlib.metadata, "version", return_value="5.26.0"):
            evidence = ref.reference(7688, "synthetic")
        self.assertEqual(api.driver.call_args.args, ("bolt://127.0.0.1:7688",))
        self.assertEqual(evidence["status"], "complete")
        self.assertEqual(evidence["protocol"], "5.8")
        self.assertEqual(evidence["cases"]["error-recovery"]["errorCode"], ref.MISSING)
        self.assertNotIn("not for the report", json.dumps(evidence))
        self.assertEqual([i for i, tx in enumerate(txs) if tx.commit.called], [6])
        self.assertTrue(all(tx.rollback.called for i, tx in enumerate(txs) if i != 6))
        driver.session.assert_called_with(database="pavotest",
                                          bookmarks=session.last_bookmarks.return_value)
        with patch.object(bolt, "observe", return_value=evidence):
            report = bolt.inspect(7688, "synthetic")
            self.assertTrue(report["referencePassed"])
            self.assertEqual(report["pavodb"]["status"], "unsupported")
            del evidence["cases"]["commit-bookmark"]
            self.assertFalse(bolt.inspect(7688, "synthetic")["referencePassed"])

    def test_nonempty_database_or_alias_cannot_be_written(self):
        for tx in (transaction("different"), transaction(count=1)):
            _, session = fixture([tx])
            with self.assertRaises(ref.NotEmpty):
                ref.commit_bookmark(session, None)
            tx.commit.assert_not_called()
            self.assertTrue(all(call.args[0].startswith(("CALL db.info", "MATCH"))
                                for call in tx.run.call_args_list))

    def test_recheck_required_after_error_and_rollback(self):
        for probe in (ref.error_recovery, ref.rollback):
            _, session = fixture([transaction(), transaction(count=1)])
            with self.assertRaises(ref.NotEmpty):
                probe(session)

    def test_wrong_driver_error_blocks_commit(self):
        tx = transaction()
        run = tx.run.side_effect

        def wrong(query, params=None):
            if query == "RETURN $missing AS v":
                raise RuntimeError("sensitive content")
            return run(query, params)

        tx.run.side_effect = wrong
        driver, _ = fixture([transaction(), transaction(), transaction(), transaction(), tx])
        report = ref.exercise(driver, dict(status="blocked", cases={}))
        self.assertEqual(report["status"], "blocked")
        self.assertEqual(report["cases"]["error-recovery"]["reason"], "RuntimeError")
        self.assertNotIn("sensitive content", json.dumps(report))
        tx.commit.assert_not_called()

    def test_require_bookmark(self):
        driver, session = fixture([transaction()])
        session.last_bookmarks.return_value.raw_values = set()
        with self.assertRaises(ref.Difference):
            ref.commit_bookmark(session, driver)

    def test_type_changes_and_order_cannot_pass(self):
        self.assertFalse(ref.equal({"i": [1]}, {"i": [True]}))
        self.assertFalse(ref.equal([1], [1.0]))
        self.assertFalse(ref.equal([1, 2], [2, 1]))
        self.assertTrue(ref.equal(bytearray(b"abc"), b"abc"))

    def test_local_opt_in_and_sanitized_timeout(self):
        with patch.object(bolt.subprocess, "run") as spawn:
            for port, password in ((7687, None), (0, "private"), (65536, "private")):
                self.assertFalse(bolt.inspect(port, password)["referencePassed"])
            spawn.assert_not_called()
            spawn.side_effect = subprocess.TimeoutExpired("private", 120)
            report = bolt.inspect(7687, "private")
            self.assertFalse(report["referencePassed"])
            self.assertEqual(report["neo4j"]["status"], "timeout")
            self.assertNotIn("private", json.dumps(report))
            self.assertNotIn("private", spawn.call_args.args[0])


if __name__ == "__main__":
    unittest.main()
