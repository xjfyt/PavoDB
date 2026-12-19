"""Transactionally convert small RDF 1.1 N-Triples graphs using a local PavoDB runner."""
from __future__ import annotations

import argparse
import io
import json
import os
from pathlib import Path
import re
import sys
import tempfile
from typing import NamedTuple

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from pavodb import PavoError, Session

XSD_STRING = "http://www.w3.org/2001/XMLSchema#string"
LANG_STRING = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString"
MAX_BYTES = 4 * 1024 * 1024
MAX_LINE = 65536
MAX_TRIPLES = 10000
LANG = re.compile(r"[a-zA-Z]+(?:-[a-zA-Z0-9]+)*")
# PN_CHARS_U, PN_CHARS and BLANK_NODE_LABEL from RDF 1.1 N-Triples §7.
PN = (r"A-Za-z_:\u00C0-\u00D6\u00D8-\u00F6\u00F8-\u02FF\u0370-\u037D"
      r"\u037F-\u1FFF\u200C-\u200D\u2070-\u218F\u2C00-\u2FEF\u3001-\uD7FF"
      r"\uF900-\uFDCF\uFDF0-\uFFFD\U00010000-\U000EFFFF")
BLANK = re.compile(rf"[0-9{PN}][0-9{PN}.\u00B7\u0300-\u036F\u203F\u2040-]*")
BAD_IRI = re.compile(r'[\x00-\x20<>"{}|^\\\x60\x7f-\x9f\ud800-\udfff]|%(?![0-9a-fA-F]{2})')
ESCAPES = {"n": "\n", "r": "\r", "t": "\t", "b": "\b", "f": "\f",
           "'": "'", '"': '"', "\\": "\\"}


def iri(value: str) -> str:
    if (not re.match(r"[A-Za-z][A-Za-z0-9+.-]*:", value)
            or BAD_IRI.search(value) or value.count("#") > 1):
        raise ValueError("expected absolute IRI")
    return f"<{value}>"


class Term(NamedTuple):
    kind: str
    value: str
    lang: str = ""
    datatype: str = ""

    def render(self) -> str:
        """Validate stored fields before using them as N-Triples syntax."""
        if not all(isinstance(x, str) for x in self):
            raise ValueError("missing or invalid RDF term field")
        if self.kind == "literal":
            quoted = json.dumps(self.value, ensure_ascii=False)
            if self.lang:
                if self.datatype != LANG_STRING or not LANG.fullmatch(self.lang):
                    raise ValueError("invalid language literal")
                return quoted + "@" + self.lang.lower()
            if self.datatype == LANG_STRING:
                raise ValueError("rdf:langString requires a language tag")
            if self.datatype == XSD_STRING:
                return quoted
            return quoted + "^^" + iri(self.datatype)
        if not self.lang and not self.datatype:
            if self.kind == "iri":
                return iri(self.value)
            if self.kind == "blank" and BLANK.fullmatch(self.value) and not self.value.endswith("."):
                return "_:" + self.value
        raise ValueError("invalid RDF term")


class Parser:
    """A single physical line. Delimiters and comment markers inside terms are data."""

    def __init__(self, line: str, scope: str):
        self.line, self.scope, self.i = line, scope, 0

    def take(self, token: str) -> bool:
        if self.line.startswith(token, self.i):
            self.i += len(token)
            return True
        return False

    def ws(self):
        while self.take(" ") or self.take("\t"):
            pass

    def escaped(self, end: str) -> str:
        chars = []
        while self.i < len(self.line):
            c = self.line[self.i]
            self.i += 1
            if c == end:
                return "".join(chars)
            if c != "\\":
                chars.append(c)
                continue
            code = self.line[self.i:self.i + 1]
            self.i += 1
            if end == '"' and code in ESCAPES:
                chars.append(ESCAPES[code])
                continue
            if code not in ("u", "U"):
                raise ValueError("unknown escape")
            width = 4 if code == "u" else 8
            digits = self.line[self.i:self.i + width]
            if len(digits) != width or not re.fullmatch("[0-9a-fA-F]+", digits):
                raise ValueError("malformed Unicode escape")
            self.i += width
            number = int(digits, 16)
            if 0xD800 <= number <= 0xDFFF or number > 0x10FFFF:
                raise ValueError("invalid Unicode scalar")
            chars.append(chr(number))
        raise ValueError("unterminated term")

    def resource(self) -> str:
        if not self.take("<"):
            raise ValueError("expected IRI in angle brackets")
        value = self.escaped(">")
        iri(value)
        return value

    def term(self, literal: bool) -> Term:
        if self.take("_:"):
            label = BLANK.match(self.line, self.i)
            if not label:
                raise ValueError("invalid blank node")
            name = label.group().rstrip(".")
            self.i += len(name)
            return Term("blank", self.scope + name)
        if literal and self.take('"'):
            value = self.escaped('"')
            self.ws()
            if self.take("@"):
                language = LANG.match(self.line, self.i)
                if not language:
                    raise ValueError("invalid language tag")
                self.i = language.end()
                return Term("literal", value, language.group().lower(), LANG_STRING)
            if self.take("^^"):
                self.ws()
                datatype = self.resource()
                if datatype == LANG_STRING:
                    raise ValueError("rdf:langString requires a language tag")
            else:
                datatype = XSD_STRING
            return Term("literal", value, "", datatype)
        return Term("iri", self.resource())

    def parse(self):
        self.ws()
        if self.i == len(self.line) or self.take("#"):
            return None
        subject = self.term(False)
        self.ws()
        predicate = self.resource()
        self.ws()
        obj = self.term(True)
        self.ws()
        if not self.take("."):
            raise ValueError("expected terminating dot")
        self.ws()
        if self.i != len(self.line) and not self.take("#"):
            raise ValueError("unexpected data after triple")
        return subject, predicate, obj


def read_graph(paths):
    """Parse a union of documents. Scope blank labels before set deduplication."""
    triples = set()
    left = MAX_BYTES
    for index, path in enumerate(paths):
        with Path(path).open("rb") as stream:
            raw = stream.read(left + 1)
        left -= len(raw)
        if left < 0:
            raise ValueError("combined N-Triples input exceeds 4 MiB")
        # splitlines() would incorrectly break literals containing U+2028 etc.
        lines = io.StringIO(raw.decode("utf-8"), newline=None)
        scope = f"d{index}_" if len(paths) > 1 else ""
        for number, line in enumerate(lines, 1):
            parser = Parser(line.rstrip("\n"), scope)
            try:
                if len(parser.line) > MAX_LINE:
                    raise ValueError("line too long")
                triple = parser.parse()
                if triple is not None:
                    triples.add(triple)
                    if len(triples) > MAX_TRIPLES:
                        raise ValueError("more than 10000 distinct triples")
            except ValueError as exc:
                raise ValueError(f"{path}:{number}:{parser.i + 1}: {exc}") from exc
    return triples


def _encoded(ordered):
    """Bound even a high-degree node shared by thousands of statements."""
    left = MAX_BYTES
    for a, p, b in ordered:
        line = f"{a.render()} {iri(p)} {b.render()} ."
        data = (line + "\n").encode("utf-8")
        left -= len(data)
        if left < 0 or len(line) > MAX_LINE:
            raise ValueError("normalized RDF exceeds reimport limits")
        yield data


def _insert(db, statement, rows):
    """Limit both the number and encoded size of rows sent over JSONL."""
    batch, size = [], 0
    for row in rows:
        length = len(json.dumps(row, ensure_ascii=False).encode("utf-8")) + 1
        if size + length > 1024 * 1024 or len(batch) == 256:
            db.query(statement, {"batch": batch})
            batch, size = [], 0
        batch.append(row)
        size += length
    if batch:
        db.query(statement, {"batch": batch})


def _snapshot(db):
    tables = {row["name"]: row for row in db.call("pavo.tables").records()}
    terms = tables.get("RdfTerm", {})
    links = tables.get("RdfTriple", {})
    if (terms.get("primaryKey") != "id" or links.get("endpoints") != [["RdfTerm", "RdfTerm"]]
            or links["count"] > MAX_TRIPLES or terms["count"] > MAX_TRIPLES * 2):
        raise ValueError("missing, incompatible or oversized RDF tables")
    for label, columns in (("RdfTerm", {"id", "kind", "value", "lang", "datatype"}),
                           ("RdfTriple", {"predicate"})):
        fields = db.query("CALL table_info($label) RETURN *", {"label": label}).rows
        if {row[1]: row[2] for row in fields} != dict.fromkeys(columns, "STRING"):
            raise ValueError("unexpected RDF schema")
    nodes = {}
    for key, *fields in db.query(
            "MATCH (n:RdfTerm) RETURN n.id, n.kind, n.value, n.lang, n.datatype").rows:
        if not isinstance(key, str):
            raise ValueError("expected string RdfTerm.id")
        term = Term(*fields)
        term.render()
        nodes[key] = term
    graph, used = set(), set()
    for a, pred, b in db.query(
            "MATCH (a:RdfTerm)-[p:RdfTriple]->(b:RdfTerm) RETURN a.id, p.predicate, b.id").rows:
        if not isinstance(pred, str) or a not in nodes or b not in nodes or nodes[a].kind == "literal":
            raise ValueError("invalid RDF triple")
        iri(pred)
        graph.add((nodes[a], pred, nodes[b]))
        used.update((a, b))
    if (len(graph) != links["count"] or len(used) != terms["count"]
            or len(set(nodes.values())) != terms["count"]):
        raise ValueError("duplicate terms/triples or isolated RDF terms")
    return graph


def load(db: Session, graph):
    """Create both tables and verify the RDF graph within the write transaction."""
    ordered = sorted(graph)
    for _ in _encoded(ordered):
        pass  # Check that the normalized export fits before any writes.
    ids = {}
    for a, _, b in ordered:
        for term in (a, b):
            if term not in ids:
                ids[term] = f"t{len(ids) + 1}"
    with db.transaction(read_only=False):
        db.query("CREATE NODE TABLE RdfTerm(id STRING PRIMARY KEY, kind STRING, "
                 "value STRING, lang STRING, datatype STRING)")
        db.query("CREATE REL TABLE RdfTriple(FROM RdfTerm TO RdfTerm, predicate STRING)")
        _insert(db, "UNWIND $batch AS x CREATE (:RdfTerm {id:x.id, kind:x.kind, "
                    "value:x.value, lang:x.lang, datatype:x.datatype})",
                (dict(term._asdict(), id=key) for term, key in ids.items()))
        _insert(db, "UNWIND $batch AS x MATCH (a:RdfTerm {id:x.src}), (b:RdfTerm {id:x.dst}) "
                    "CREATE (a)-[:RdfTriple {predicate:x.pred}]->(b)",
                (dict(src=ids[a], dst=ids[b], pred=p) for a, p, b in ordered))
        if _snapshot(db) != graph:
            raise ValueError("RDF graph mismatch before commit")


def dump(db: Session, target: Path) -> int:
    """Publish a complete file without replacing an existing destination."""
    with db.transaction():
        graph = _snapshot(db)
    with tempfile.TemporaryDirectory(dir=target.parent) as work:
        staged = Path(work) / "graph.nt"
        with staged.open("xb") as stream:
            stream.writelines(_encoded(sorted(graph)))
        os.link(staged, target)
    return len(graph)


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--runner", help="trusted local pavo-runner path or set PAVO_RUNNER")
    sub = cli.add_subparsers(dest="action", required=True)
    load_cmd = sub.add_parser("import", help="load one or more documents into a new file")
    load_cmd.add_argument("database", type=Path)
    load_cmd.add_argument("inputs", nargs="+", type=Path)
    save_cmd = sub.add_parser("export", help="export a closed graph to a new N-Triples file")
    save_cmd.add_argument("database", type=Path)
    save_cmd.add_argument("output", type=Path)
    args = cli.parse_args(argv)
    try:
        if args.action == "import":
            graph = read_graph(args.inputs)
            with Session(args.database.absolute(), runner=args.runner, create=True) as db:
                load(db, graph)
            count = len(graph)
        else:
            with Session(args.database.absolute(), runner=args.runner, read_only=True) as db:
                count = dump(db, args.output)
    except (ValueError, OSError, PavoError) as exc:
        cli.exit(1, f"ntriples: {exc}\n")
    print(json.dumps({"action": args.action, "triples": count}))


if __name__ == "__main__":
    main()
