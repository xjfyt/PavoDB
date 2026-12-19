"""Round-trip one synthetic journal through two native pavo-knowledge binaries."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import platform
import subprocess
import sys

STREAM = "portable-book-v1"
RULES = {"version": 1, "enabled": ["subProperty"]}
GRAPH = "<urn:词表>"
AXIOM = f"<urn:label> <http://www.w3.org/2000/01/rdf-schema#subPropertyOf> <urn:tag> {GRAPH} ."
A = {"dataset": "中文", "system": "demo", "document": "甲"}
B = dict(A, document="乙")
PRIVATE = {"only": ["editor"]}
READER = dict(principal="reader", knownAt=50, validAt=50)
EDITOR = dict(READER, principal="editor")
TEXT = {"Alpha": '"Alpha 青鸟"@zh', "Beta": '"Beta 夜莺"@zh', "Gamma": '"Gamma 蓝鸟"@zh'}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha(path):
    h = hashlib.sha256()
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def quad(word):
    subject = "乙" if word == "Beta" else "甲"
    return f"<urn:{subject}> <urn:label> {TEXT[word]} {GRAPH} ."


def imported(word):
    origin, rev, seq = {"Alpha": (A, 1, 1), "Beta": (B, 1, 2), "Gamma": (A, 2, 3)}[word]
    args = dict(id=f"load-{seq}", recordedAt=seq * 10, origin=origin, revision=rev,
                format="nq", text=AXIOM + "\n" + quad(word) + "\n")
    if rev == 1:
        args["access"] = dict(origin=origin, revision=1, audience=PRIVATE if origin == B else "public")
    return args


class Book:
    def __init__(self, cli, file):
        self.cli, self.file = cli, file

    def call(self, op, *, reject=None, **kwargs):
        request = dict(path=str(self.file), op=op, **kwargs)
        data = json.dumps(request, ensure_ascii=False, allow_nan=False).encode("utf-8")
        proc = subprocess.run([self.cli], input=data, capture_output=True, timeout=30)
        reply = json.loads(proc.stdout)
        if reject:
            require(proc.returncode == 1 and reply["ok"] is False and reply["stage"] == reject,
                    f"{op}: expected rejection at {reject}")
            return
        require(proc.returncode == 0 and reply["ok"] is True, f"{op}: {reply.get('stage')}")
        return reply["result"]

    def copy(self, directory):
        file = Path(self.call("backup", directory=str(directory))["copy"])
        require(file.resolve().parent == directory.resolve() and file.is_file(), "missing backup")
        return Book(self.cli, file)

    def head(self, n):
        data = self.call("head")["head"]
        require(data["seq"] == n and data["stream"] == STREAM, "unexpected checkpoint")
        return data

    def view(self, seq, view, words):
        head = self.head(seq)
        expected = sorted([quad(word) for word in words] + ([AXIOM] if words else []))
        options = dict(view=view, format="nq")
        require(self.call("export", **options).get("text") is None, "projection not acknowledged")
        data = self.call("export", **options, acceptProjection=True)
        require(sorted(data["text"].splitlines()) == expected, "wrong graph or linguistic terms")
        proof = self.call("infer", view=view, rules=RULES)
        evidence = self.call("evidence", view=view)
        require(proof["checkpoint"] == head and proof["evidence"] == evidence,
                "proof used different evidence")
        require(len(evidence) == len(words) * 2, "missing or extra parallel evidence")
        derived = [c["fact"] for c in proof["conclusions"] if c["fact"]["predicate"] == "<urn:tag>"]
        require(sorted(f["object"] for f in derived) == sorted(TEXT[w] for w in words)
                and all(f["graph"] == GRAPH for f in derived), "wrong consequences")
        community = self.call("communities", view=view, rules=RULES)
        cov = community["coverage"]
        require(cov["checkpoint"] == head and cov["documents"] == len(words)
                and all(cov[k] == seq for k in ("lexical", "vector", "reasoning", "communities")),
                "different coverage")
        for word in TEXT:
            found = self.call("search", view=view, required=head, request=dict(query=word, topK=3))
            require(found["checkpoint"] == head and len(found["hits"]) == int(word in words),
                    "stale or missing search result")
            if word in words:
                hit = found["hits"][0]
                version = imported(word)
                require((hit["origin"], hit["revision"]) == (version["origin"], version["revision"]),
                        "wrong search attribution")

    def verify(self, seq):
        before = sha(self.file)
        self.view(seq, READER, ["Alpha"] if seq == 2 else [])
        self.view(seq, EDITOR, ["Alpha", "Beta"] if seq == 2 else ["Gamma"])
        if seq == 5:
            self.view(seq, dict(EDITOR, knownAt=20), ["Alpha", "Beta"])
            self.view(seq, dict(READER, knownAt=20), [])
        require(sha(self.file) == before, "queries changed the journal")
        return self.head(seq)


def seed(cli, root):
    book = Book(cli, root / "起点.pavo")
    book.call("create", stream=STREAM)
    for word in ("Alpha", "Beta"):
        for written in (True, False):
            result = book.call("import", **imported(word))
            require(result["written"] is written, "revision not idempotent")
    book.verify(2)
    return book.copy(root / "初始副本")


def advance(source, root):
    start = source.verify(2)
    book = source.copy(root / "已更正")
    directory = str(root / "旧索引")
    book.call("index", view=READER, rules=RULES, directory=directory)
    query = dict(view=READER, request=dict(query="Alpha", topK=2), directory=directory, rules=RULES)
    require(len(book.call("search", **query)["hits"]) == 1, "missing original")
    book.call("import", **imported("Gamma"))
    book.view(3, READER, ["Gamma"])
    book.call("search", **query, reject="stale")
    book.call("append", batch=dict(id="restrict", recordedAt=40,
                                   access=[dict(origin=A, revision=2, audience=PRIVATE)]))
    book.view(4, READER, [])
    book.call("append", batch=dict(id="withdraw", recordedAt=50,
                                   revisions=[dict(origin=B, revision=2, body=None)]))
    book.call("search", view=EDITOR, request=query["request"], required=start, reject="stale")
    return book


def restore(source, root):
    head = source.verify(5)
    original = seed(source.cli, root)
    cursor = original.head(2)
    events = source.call("changes", after=cursor, limit=3)
    require(len(events) == 3, "expected three updates")
    copy = original.copy(root / "恢复")
    copy.call("search", view=EDITOR, request=dict(query="Gamma", topK=1), required=head, reject="stale")
    for i, event in enumerate(events):
        update = copy.call("catchUp", source=str(source.file), limit=1)
        require(update["applied"] == 1 and update["current"] is (i == 2)
                and copy.head(i + 3) == update["checkpoint"], "wrong replay cursor")
        require(copy.call("replay", change=event)["written"] is False, "duplicate replay")
    require(copy.head(5) == head and original.head(2) == cursor, "divergent or mutated source")
    return copy


def exercise(stage, cli, root, source=None, expected=None):
    require(stage in {"seed", "advance", "restore"}, "unknown step")
    if stage == "seed":
        require(source is None and expected is None, "seed takes no files")
    else:
        require(source and source.is_file() and not source.is_symlink() and sha(source) == expected,
                "need the original file and its sender's SHA-256")
    root.mkdir(exist_ok=False)
    if stage == "seed":
        result = seed(cli, root)
    else:
        book = Book(cli, source)
        result = (advance if stage == "advance" else restore)(book, root)
        require(sha(source) == expected, "incoming file changed")
    checkpoint = result.verify(2 if stage == "seed" else 5)
    return dict(status="PASS", stage=stage, os=platform.platform(), cliSha256=sha(cli),
                received=expected, sha256=sha(result.file), checkpoint=checkpoint,
                file=result.file.relative_to(root).as_posix(), utc=datetime.now(timezone.utc).isoformat())


def main():
    cli = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    cli.add_argument("stage", choices=("seed", "advance", "restore"))
    cli.add_argument("--cli", type=Path, required=True)
    cli.add_argument("--output", type=Path, required=True)
    cli.add_argument("--source", type=Path)
    cli.add_argument("--sha256")
    args = cli.parse_args()
    try:
        result = exercise(args.stage, args.cli.resolve(strict=True), args.output.absolute(),
                          args.source, args.sha256)
        with (args.output / "receipt.json").open("x", encoding="utf-8") as out:
            json.dump(result, out, indent=2, ensure_ascii=False)
        print(json.dumps(result, ensure_ascii=True))
    except (KeyError, TypeError, ValueError, OSError, subprocess.SubprocessError) as exc:
        print(f"{args.stage}: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
