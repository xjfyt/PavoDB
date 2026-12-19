import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from ntriples import (LANG_STRING, MAX_BYTES, MAX_LINE, XSD_STRING, PavoError, Session,
                      Term, dump, load, read_graph)

HERE = Path(__file__).resolve().parent
RUNNER = os.environ.get("PAVO_RUNNER", HERE.parents[1] / "target/debug/pavo-runner")


class Conversion(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.root / "input.nt"
        self.target = self.root / "result.nt"
        self.database = self.root / "test.pavo"

    def graph(self, text):
        self.source.write_bytes(text.encode("utf-8"))
        return read_graph([self.source])

    def cli(self, *args, success=True):
        result = subprocess.run(
            [sys.executable, "-X", "utf8", HERE / "ntriples.py", "--runner", RUNNER, *args],
            encoding="utf-8", capture_output=True, timeout=40)
        if success:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)
        self.assertNotEqual(result.returncode, 0)
        return result.stderr

    def test_unicode_escapes_whitespace_and_set_semantics(self):
        terms = self.graph(
            '# comment\r\n\t\r<urn:s><urn:p>"字\u2028#". # next\r'
            r'<urn:\u0073> <urn:p> "\u5b57\u2028#"^^<http://www.w3.org/2001/XMLSchema#string>.'
            '\n' + r'''_:名.2 <urn:p> "\t\b\n\r\f\"\'\\\U0001F331"@ZH-hans.''' +
            '\n<urn:a#b> <urn:p> _:名.2.')
        blank = Term("blank", "名.2")
        self.assertEqual(terms, {
            (Term("iri", "urn:s"), "urn:p", Term("literal", "字\u2028#", "", XSD_STRING)),
            (blank, "urn:p", Term("literal", "\t\b\n\r\f\"'\\🌱", "zh-hans", LANG_STRING)),
            (Term("iri", "urn:a#b"), "urn:p", blank),
        })

    def test_rejects_other_syntax_and_malformed_terms_with_location(self):
        for bad in (
            '"literal" <urn:p> <urn:o> .', '<relative> <urn:p> _:a .',
            '_:s _:p _:o .', '_:q <urn:p> _:bad..', '_:-s <urn:p> <urn:o> .',
            '_:q <urn:p> "unterminated .', '_:q <urn:p> "v"@en- .',
            f'_:s <urn:p> "v"^^<{LANG_STRING}> .', '_:s <urn:p> 42 .',
            '_:s <urn:p> <urn:x%YY> .', '_:s <urn:p> <urn:x y> .',
            '_:s <urn:p> _:q', '_:s <urn:p> _:q . trailing',
            r'_:s <urn:p> "\uD800" .', r'_:s <urn:p> "\U00110000" .',
            r'_:s <urn:p> "\u123" .', r'_:s <urn:p> "\v" .',
            '<urn:s> <urn:p> <urn:o> <urn:named> .',
            '@prefix ex: <urn:example> .', '<urn:s> <urn:p> << _:s <urn:p> _:s >> .',
        ):
            with self.subTest(text=bad), self.assertRaisesRegex(ValueError, r"input\.nt:2:\d+"):
                self.graph("# first line\n" + bad)

    def test_invalid_encoding_line_limit_and_combined_input_limit(self):
        self.source.write_bytes(b"#\xff")
        with self.assertRaises(UnicodeDecodeError):
            read_graph([self.source])
        with self.assertRaisesRegex(ValueError, "line too long"):
            self.graph("#" * (MAX_LINE + 1))
        self.source.write_bytes(b"\n" * 2)
        other = self.root / "huge.nt"
        other.write_bytes(b"\n" * MAX_BYTES)
        with self.assertRaisesRegex(ValueError, "4 MiB"):
            read_graph([self.source, other])

    def test_cli_reopen_query_and_round_trip_shared_and_distinct_blanks(self):
        self.graph(
            '_:a <urn:p> "词"@zh-CN .\n_:a <urn:p> "词"@zh-cn .\n'
            '<urn:s> <urn:child> _:a .\n_:a <urn:back> <urn:s> .\n')
        other = self.root / "more.nt"
        other.write_text(
            '_:a <urn:p> "001"^^<http://www.w3.org/2001/XMLSchema#integer> .\n'
            '_:a <urn:p> "001" .\n<urn:s> <urn:child> _:a .\n'
            r'<urn:s> <urn:text> "a\n\"\\\u0000" .', encoding="utf-8")
        expected = read_graph([self.source, other])
        self.assertEqual(self.cli("import", self.database, self.source, other)["triples"], 7)
        with Session(self.database, runner=RUNNER, read_only=True) as db:
            rows = db.query(
                "MATCH (s:RdfTerm)-[p:RdfTriple]->(o:RdfTerm) WHERE p.predicate=$iri "
                "RETURN s.value, p.predicate, o.value, o.lang", {"iri": "urn:p"}).rows
            self.assertEqual(len(rows), 3)
            self.assertIn(["d0_a", "urn:p", "词", "zh-cn"], rows)
            self.assertEqual(len([r for r in rows if r[0] == "d1_a"]), 2)
        before = self.database.read_bytes()
        self.assertEqual(self.cli("export", self.database, self.target)["triples"], 7)
        self.assertEqual(self.database.read_bytes(), before)
        self.assertEqual(read_graph([self.target]), expected)
        self.cli("import", self.database, self.source, success=False)
        self.cli("export", self.database, self.source, success=False)
        self.assertEqual(read_graph([self.source, other]), expected)
        self.assertEqual(self.database.read_bytes(), before)

    def test_rollback_on_schema_collision_and_malformed_input(self):
        graph = self.graph('_:a <urn:p> _:a .')
        with Session(runner=RUNNER) as db:
            with db.transaction(read_only=False):
                db.query("CREATE NODE TABLE RdfTriple(id INT64 PRIMARY KEY)")
            with self.assertRaises(PavoError):
                load(db, graph)
            self.assertEqual([r[0] for r in db.call("pavo.tables").rows], ["RdfTriple"])
        self.source.write_bytes(b"_:a <urn:p> _:a .\nBAD")
        self.cli("import", self.database, self.source, success=False)
        self.assertFalse(self.database.exists())

    def test_invalid_graph_cannot_publish_partial_output(self):
        with Session(runner=RUNNER) as db:
            load(db, self.graph('_:a <urn:p> _:a .'))
            with db.transaction(read_only=False):
                db.query("MATCH ()-[r:RdfTriple]->() SET r.predicate=$bad",
                         {"bad": "urn:invalid> .\n#"})
            with self.assertRaises(ValueError):
                dump(db, self.target)
        self.assertFalse(self.target.exists())

    def test_multibatch_and_pagination(self):
        graph = self.graph("".join(f'_:a <urn:p> "{i}" .\n' for i in range(550)))
        with Session(runner=RUNNER) as db:
            load(db, graph)
            self.assertEqual(dump(db, self.target), 550)
        self.assertEqual(read_graph([self.target]), graph)

    def test_empty_document(self):
        with Session(runner=RUNNER) as db:
            load(db, self.graph("# empty"))
            self.assertEqual(dump(db, self.target), 0)
        self.assertEqual(self.target.read_bytes(), b"")


if __name__ == "__main__":
    unittest.main()
