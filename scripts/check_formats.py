"""Check a trusted pavo CLI and compatibility_fixtures from one revision (Python 3.11+)."""
import argparse
from collections import Counter
from contextlib import contextmanager
import hashlib
import json
import math
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from typing import NamedTuple


MAX = 2**63 - 1
V1 = b"PavoDB\r\n" + (1).to_bytes(8, "little")
V2 = b"PavoDB\r\n" + (2).to_bytes(8, "little") + b"RECORDS\0"
READ = "MATCH (a:V)-[:E]->(b:V) RETURN a.id AS src,a.name AS title,b.id AS dst,b.score AS score"
WRITE = "CREATE (:V {id:5,score:30,name:'delta'})"
NODES = "MATCH (n:V) RETURN n.id AS k,n.score AS score,n.name AS title ORDER BY k"
POINT = f"MATCH (n:V {{id:{MAX}}}) RETURN n.score AS score"
INFO = b'{"op":"info"}\n'
SET = b'{"op":"set","label":"V","field":"score","updates":[{"key":-4,"value":21}]}\n'
BATCH = b'{"nodes":[{"label":"V","properties":{"id":5,"score":30,"name":"delta"}}],"edges":[]}\n'
FORMATS = ("indexed", "base", "legacy", "future", "magic", "marker", "empty")
POINT_MODES = {"point", "point-profiled"}
WRITERS = {"write-existing", "write-default", "rebuild", *POINT_MODES}
BAD = {
    "future": "unsupported PavoDB format version",
    "magic": "not a PavoDB file",
    "marker": "invalid v2 format marker",
    "empty": "missing redb payload",
}


def commands(p, batch, target):
    return {
        "full": (["--read-only", p, "-c", READ], b""),
        "bounded": (["--read-only", p, "--max-open-records", "3", "-c", READ], b""),
        "guarded": (["--read-only", p, "-c", WRITE], b""),
        "write-existing": (["--existing", p, "-c", WRITE], b""),
        "write-default": ([p, "-c", WRITE], b""),
        "records": (["--records", "info", p], b""),
        "query": (["--disk-query", p, "--profile", "--timing", "-c", POINT], b""),
        "verify": (["--indexes", "verify", p, "--profile"], b""),
        "session": (["--disk-session", p, "--profile-open"], INFO),
        "point": (["--disk-session", p, "--write"], INFO + SET),
        "point-profiled": (["--disk-session", p, "--write", "--profile-open"], INFO + SET),
        "preview": (["--disk-import-preview", p, "--source", "control", "--sequence", "1",
                     "--input", batch], b""),
        "rebuild": (["--indexes", "rebuild", p], b""),
        "copy": (["--copy", p, target], b""),
    }


def rejection(kind, mode):
    if kind in BAD:
        return "storage: " + BAD[kind]
    if mode == "guarded" or (kind == "legacy" and mode.startswith("write-")):
        return "transaction: read-only database"
    if kind == "legacy":
        if mode == "bounded":
            return "storage: max_open_records requires v2 record counts"
        if mode in POINT_MODES or mode == "rebuild":
            return "storage: index maintenance requires a v2 file"
        if mode not in {"copy", "full"}:
            return "storage: record access requires a v2 file"
    if kind == "base":
        if mode in POINT_MODES:
            return "storage: point writer requires current v2 indexes; rebuild offline"
        if mode in {"verify", "session", "preview"}:
            return "storage: v2 indexes unavailable"
    return None


class Failure(Exception):
    """Only fixed labels and expected values belong in diagnostics."""


def require(condition, message):
    if not condition:
        raise Failure(message)


@contextmanager
def phase(label):
    try:
        yield
    except Failure as error:
        raise Failure(f"{label} / {error}") from None
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        # Exception messages may include local paths, command lines or raw child output.
        raise Failure(f"{label} / {type(error).__name__}") from None


class Stamp(NamedTuple):
    sha256: str
    size: int
    mtime: int
    identity: tuple[int, int]


def digest(p):
    with p.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def stamp(p):
    require(p.resolve(strict=True) == p and p.is_file(), "expected a regular file")
    s = p.stat()
    return Stamp(digest(p), s.st_size, s.st_mtime_ns, (s.st_dev, s.st_ino))


def invoke(exe, cwd, args, stdin=b"", reason=None):
    child = subprocess.run([exe, *args], cwd=cwd, input=stdin, capture_output=True, timeout=45)
    expected = 0 if reason is None else 1
    require(child.returncode == expected, f"exit {child.returncode}, expected {expected}")
    if reason is None:
        require(not child.stderr, "unexpected stderr on success")
    else:
        require(not child.stdout, "unexpected stdout on rejection")
        require(child.stderr.splitlines() == [("pavo: " + reason).encode()],
                f"wrong rejection, expected {reason}")
    return child.stdout


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON key")
    return obj


def finite(token):
    value = float(token)
    require(math.isfinite(value), "non-finite JSON number")
    return value


def parse(data):
    obj = json.loads(data.decode("utf-8"), object_pairs_hook=unique,
                     parse_float=finite, parse_constant=finite)
    require(isinstance(obj, dict), "expected a JSON object")
    return obj


def exact(actual, expected):
    # Python considers 1, 1.0 and True equal, but the wire types matter here.
    return json.dumps(actual, sort_keys=True, allow_nan=False) == json.dumps(expected, sort_keys=True)


def fields(obj, **pairs):
    require(isinstance(obj, dict), "missing JSON object")
    for key, expected in pairs.items():
        require(key in obj and exact(obj[key], expected), f"unexpected {key}")


def match_edge(r, score=20):
    expected = {"columns": ["src", "title", "dst", "score"], "rows": [[MAX, "云🦚", -4, score]]}
    require(exact(r, expected), "wrong edge result")


def audit(a, nodes=2):
    fields(a, primaryKeys=nodes, nodes=nodes, propertyKeys=0, incomingKeys=1, outgoingKeys=1, edges=1)
    for key in ("openNs", "auditNs", "edgePassNs", "nodePassNs", "finishNs"):
        require(type(a.get(key)) is int and a[key] >= 0, f"invalid {key}")


def post_read(cli, p, indexed, *, inserted=False, score=20):
    """Check a fresh process sees the exact expected graph after each write or copy."""
    before = stamp(p)
    names = set(p.parent.iterdir())

    def get(*args):
        data = parse(invoke(cli, p.parent, args))
        require(stamp(p) == before and set(p.parent.iterdir()) == names, "reopen changed input")
        return data

    match_edge(get("--read-only", p, "-c", READ), score)
    nodes = [[-4, score, None]] + ([[5, 30, "delta"]] if inserted else []) + [[MAX, 10, "云🦚"]]
    expected = {"columns": ["k", "score", "title"], "rows": nodes}
    require(exact(get("--read-only", p, "-c", NODES), expected), "wrong node result after reopen")
    fields(get("--records", "info", p), format=2, hasIndexes=indexed, nodes=len(nodes), edges=1)
    if indexed:
        checked = get("--indexes", "verify", p, "--profile")
        fields(checked, operation="verify", ok=True)
        audit(checked.get("openAudit"), len(nodes))


def session(data, mode):
    writing = mode in POINT_MODES
    frames = data.splitlines()
    require(len(frames) == (2 if writing else 1), "wrong number of session frames")
    info = parse(frames[0])
    fields(info, type="done", format=2, nodes=2, edges=1, writable=writing, hasIndexes=True,
           revision=0, audits=1)
    if mode == "point":
        require("openAudit" not in info, "unexpected audit without --profile-open")
    else:
        audit(info.get("openAudit"))
    if writing:
        fields(parse(frames[1]), type="done", changed=1, revision=1)


def positive(cli, kind, mode, p, target, data):
    if mode == "copy":
        out = target / "graph.pavo"
        require(data.decode("utf-8").splitlines() == [str(out)], "wrong copy destination")
        require(set(target.iterdir()) == {out} and out.read_bytes().startswith(V2), "invalid v2 copy")
        post_read(cli, out, True)
        return
    if mode == "session" or mode in POINT_MODES:
        session(data, mode)
        if mode in POINT_MODES:
            post_read(cli, p, True, score=21)
        return
    r = parse(data)
    if mode in {"full", "bounded"}:
        match_edge(r)
    elif mode in {"write-default", "write-existing"}:
        require(r == {"columns": [], "rows": []}, "unexpected insert result")
        post_read(cli, p, True, inserted=True)
    elif mode == "records":
        fields(r, format=2, nodes=2, edges=1, hasIndexes=kind == "indexed")
    elif mode == "query":
        fields(r, columns=["score"], rows=[[10]])
        require(type(r.get("openNs")) is int and r["openNs"] >= 0, "invalid openNs")
        profile = r.get("profile")
        fields(profile, complete=True, rows=1)
        require(isinstance(profile.get("timing"), dict), "missing timing profile")
        operators = profile.get("operators")
        require(isinstance(operators, list) and operators, "missing operators")
        fields(operators[0], operator="PrimaryKeySeek" if kind == "indexed" else "PrimaryKeyScan")
    elif mode == "verify":
        fields(r, operation="verify", ok=True)
        audit(r.get("openAudit"))
    elif mode == "preview":
        expected = dict(status="ready", position=0, inserted=1, unchanged=0, updated=0, rejections=[])
        require(exact(r, expected), "wrong import preview")
    elif mode == "rebuild":
        require(exact(r, {"operation": "rebuild", "ok": True}), "wrong rebuild result")
        post_read(cli, p, True)
    else:
        raise Failure("unexpected success")


def generate(cli, fixture, root):
    seed, target = root / "seed", root / "control"
    require(not invoke(fixture, root, [seed]), "unexpected fixture output")
    v1, v2, future = (seed / n for n in ("v1.pavo", "v2.pavo", "unknown.pavo"))
    require(set(seed.iterdir()) == {v1, v2, future}, "unexpected fixture files")
    original = {p: stamp(p) for p in (v1, v2, future)}
    legacy, base, unknown = (p.read_bytes() for p in (v1, v2, future))
    require(legacy.startswith(V1) and len(legacy) > len(V1), "bad v1 fixture")
    require(base.startswith(V2) and len(base) > len(V2), "bad v2 fixture")
    require(unknown == V2[:8] + b"\xff" * 8 + base[16:], "bad future fixture")
    positive(cli, "legacy", "copy", v1, target, invoke(cli, root, ["--copy", v1, target]))
    require(original == {p: stamp(p) for p in seed.iterdir()}, "copy changed fixtures")
    require(set(root.iterdir()) == {seed, target}, "unexpected generator output")
    return {
        "indexed": (target / "graph.pavo").read_bytes(),
        "base": base, "legacy": legacy, "future": unknown,
        "magic": b"OtherFmt" + base[8:], "marker": base[:16] + b"NOTDATA\0" + base[24:],
        "empty": V2,
    }


def one(cli, sandbox, kind, mode, raw, batch):
    # Always begin with fresh bytes. A previous rebuild must not hide a rejection.
    p, out = sandbox / "input.pavo", sandbox / "output"
    with p.open("xb") as f:
        f.write(raw)
    before = stamp(p)
    args, stdin = commands(p, batch, out)[mode]
    reason = rejection(kind, mode)
    data = invoke(cli, sandbox, args, stdin, reason)
    after = stamp(p)
    expected = {p, out} if mode == "copy" and reason is None else {p}
    require(set(sandbox.iterdir()) == expected, "unexpected directory contents")
    immutable = reason is not None or mode not in WRITERS
    same = dict(bytesSame=before.sha256 == after.sha256, sizeSame=before.size == after.size,
                mtimeSame=before.mtime == after.mtime, identitySame=before.identity == after.identity)
    if immutable:
        for name, unchanged in same.items():
            require(unchanged, f"input changed ({name} failed)")
        require(p.read_bytes() == raw, "input bytes changed")
    if reason is None:
        positive(cli, kind, mode, p, out, data)
    require(stamp(p) == after and set(sandbox.iterdir()) == expected, "post-check changed input")

    # Record the original refusal before deliberately writing to this one disposable copy.
    retried = kind == "base" and mode in POINT_MODES
    if retried:
        with phase("rebuild and retry"):
            post_read(cli, p, False)
            rebuilt = invoke(cli, sandbox, ["--indexes", "rebuild", p])
            positive(cli, kind, "rebuild", p, out, rebuilt)
            require(set(sandbox.iterdir()) == expected, "rebuild left unexpected files")
            positive(cli, "indexed", mode, p, out, invoke(cli, sandbox, args, stdin))
            require(set(sandbox.iterdir()) == expected, "retry left unexpected files")
    return dict(layout=kind, mode=mode, result="denied" if reason else "accepted", reason=reason,
                immutableRequired=immutable, rebuiltAndWrote=retried, **same)


def check(cli, fixture):
    with phase("executables"):
        cli, fixture = (p.resolve(strict=True) for p in (cli, fixture))
        require(cli.is_file() and fixture.is_file() and not cli.samefile(fixture),
                "provide two distinct executable files")
        binaries = [digest(p) for p in (cli, fixture)]
    modes = tuple(commands(None, None, None))
    rows = []
    with TemporaryDirectory(prefix="pavodb-formats-") as name:
        root = Path(name).resolve(strict=True)
        with phase("fixtures"):
            inputs = generate(cli, fixture, root)
            require(tuple(inputs) == FORMATS, "missing layout")
            batch = root / "batch.json"
            with batch.open("xb") as stream:
                stream.write(BATCH)
            initial = stamp(batch)
        for kind, raw in inputs.items():
            for mode in modes:
                with phase(f"{kind}/{mode}"), TemporaryDirectory(dir=root) as sandbox:
                    rows.append(one(cli, Path(sandbox), kind, mode, raw, batch))
                    require(stamp(batch) == initial, "import batch changed")
    counts = Counter(row["result"] for row in rows)
    immutable = sum(row["immutableRequired"] for row in rows)
    retried = sum(row["rebuiltAndWrote"] for row in rows)
    require(len(rows) == 98 and counts == {"accepted": 23, "denied": 75}
            and immutable == 90 and retried == 2, "incomplete format matrix")
    require(binaries == [digest(p) for p in (cli, fixture)], "executable changed during checks")
    return dict(status="pass", layouts=FORMATS, modes=modes, cases=len(rows), counts=dict(counts),
                immutableCases=immutable, rebuiltCases=retried, cliSha256=binaries[0],
                fixturesSha256=binaries[1], rows=rows)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--cli", type=Path, required=True, help="compiled pavo executable")
    parser.add_argument("--fixtures", type=Path, required=True, help="compiled compatibility_fixtures")
    parser.add_argument("--report", type=Path, help="new JSON file for a passing matrix")
    args = parser.parse_args(argv)
    if sys.version_info < (3, 11):
        parser.error("Python 3.11+ required")
    try:
        if args.report is not None:
            with phase("report"):
                require(args.report.parent.is_dir() and not args.report.exists()
                        and not args.report.is_symlink(), "expected a new file in an existing directory")
        with phase("matrix"):
            result = check(args.cli, args.fixtures)
        if args.report is not None:
            with phase("report"):
                with args.report.open("x", encoding="utf-8", newline="\n") as stream:
                    json.dump(result, stream, indent=2, ensure_ascii=False, allow_nan=False)
                    stream.write("\n")
    except Failure as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    print("PASS format matrix", result["cases"], result["counts"],
          "immutable", result["immutableCases"], "rebuilt and wrote", result["rebuiltCases"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
