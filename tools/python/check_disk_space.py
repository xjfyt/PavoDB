"""Manual Linux ENOSPC regression for a private, empty 24 MiB tmpfs only."""
import argparse
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from time import monotonic

from pavodb import DiskSession, PavoError


CAPACITY = 24 * 1024 * 1024
COUNT = 1024
UPDATES = [{"key": key, "value": 11} for key in range(1, COUNT + 1)]
CLI_SET = dict(op="set", label="V", field="score", updates=UPDATES)
READ = "MATCH (v:V) RETURN v.id,v.score"
PEER = Path(__file__).resolve().parents[1] / "typescript/disk_space.ts"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def check_mount(path, mountinfo, capacity):
    """Reject ordinary directories, bind-mounted subtrees and unrelated tmpfs volumes."""
    require(capacity == CAPACITY, "expected exactly 24 MiB")
    for line in mountinfo.splitlines():
        before, sep, after = line.partition(" - ")
        fields, backing = before.split(), after.split()
        if (sep and fields[3:5] == ["/", str(path)] and len(backing) >= 3
                and backing[:2] == ["tmpfs", "pavo-session-enospc"]
                and "size=24576k" in backing[2].split(",")):
            return
    raise RuntimeError("expected the dedicated pavo-session-enospc mount")


def require_fixture():
    root = Path.cwd()
    require(sys.platform == "linux" and os.geteuid() != 0, "run as an ordinary Linux user")
    stat = root.stat()
    require(root.is_mount() and stat.st_uid == os.geteuid()
            and (stat.st_mode & 0o777) == 0o700 and not any(root.iterdir()),
            "expected a new empty private mount owned by the test user")
    check_mount(root, Path("/proc/self/mountinfo").read_text(), shutil.disk_usage(root).total)
    return root


@contextmanager
def full(directory):
    # The pad has no persistent name. Closing its descriptor releases the space
    # even on an exception. Never allocate more than the dedicated volume.
    with tempfile.TemporaryFile(dir=directory) as pad:
        usage = shutil.disk_usage(directory)
        require(usage.total == CAPACITY and 0 < usage.free <= CAPACITY, "unexpected volume")
        os.posix_fallocate(pad.fileno(), 0, usage.free)
        require(shutil.disk_usage(directory).free == 0, "tmpfs still has free space")
        yield


def python_client(cli, path):
    with DiskSession(path, cli=cli, write=True) as db:
        db.pin()
        with full(path.parent):
            try:
                db.set("V", "score", UPDATES)
            except PavoError as error:
                require(error.stage == "storage" and error.commit_unknown
                        and "os error 28" in str(error), "unexpected Python write failure")
            else:
                raise RuntimeError("Python write unexpectedly succeeded")
        try:
            db.info()
        except RuntimeError as error:
            require("closed" in str(error), "expected a closed Python session")
        else:
            raise RuntimeError("Python session survived an uncertain commit")


def pin_reply(stream):
    # Readiness of one byte does not guarantee that a whole line will arrive.
    deadline = monotonic() + 30
    frame = bytearray()
    while not frame.endswith(b"\n"):
        remaining = deadline - monotonic()
        require(remaining > 0 and select.select([stream], [], [], remaining)[0], "pin timed out")
        chunk = stream.read1(4096)
        require(chunk, "pin response interrupted")
        frame.extend(chunk)
        require(len(frame) <= 65536, "oversized pin response")
    require(frame.count(b"\n") == 1, "unexpected extra pin response")
    return bytes(frame)


def pipe_client(cli, path, *, raw):
    # Wait for the writer to open and pin a snapshot before exhausting space.
    command = ([cli, "--disk-session", path, "--write"] if raw
               else ["node", PEER, cli, path, str(COUNT)])
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        try:
            if raw:
                proc.stdin.write(b'{"op":"pin"}\n')
                proc.stdin.flush()
            ready = pin_reply(proc.stdout)
            if raw:
                require(json.loads(ready)["type"] == "done", "pin failed")
                # A sealed session must ignore the pending info request.
                request = json.dumps(CLI_SET).encode() + b'\n{"op":"info"}\n'
            else:
                require(ready == b"ready\n", "TypeScript pin failed")
                request = b"go\n"
            with full(path.parent):
                output, _ = proc.communicate(request, timeout=30)
            require(proc.returncode == 0, "child failed")
            if raw:
                error = json.loads(output)
                require(error["type"] == "error" and error["code"] == "storage"
                        and error["commitUnknown"] is True and "os error 28" in error["message"],
                        "unexpected disk write failure")
        finally:
            if proc.poll() is None:
                proc.kill()


def exercise(cli, name):
    root = require_fixture()
    with tempfile.TemporaryDirectory(dir=root) as temp:
        path = Path(temp) / "graph.pavo"
        script = ("CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64);"
                  f"UNWIND range(1,{COUNT}) AS i CREATE (:V {{id:i,score:10}});")
        subprocess.run([cli, "--create", path, "--script", "--atomic"], input=script.encode(),
                       check=True, timeout=30, stdout=subprocess.DEVNULL)
        if name == "python":
            python_client(cli, path)
        else:
            pipe_client(cli, path, raw=name == "cli")
        old = [[i, 10] for i in range(1, COUNT + 1)]
        new = [[i, 11] for i in range(1, COUNT + 1)]
        with DiskSession(path, cli=cli, write=True) as db:
            rows = sorted(db.query(READ).rows)
            require(rows in (old, new), "partial write after reopen")
            if rows == old:
                require(db.set("V", "score", UPDATES)["changed"] == COUNT, "retry failed")
        with DiskSession(path, cli=cli) as db:
            require(sorted(db.query(READ).rows) == new, "final values changed after reopen")
        print(name, "PASS", COUNT, "rows", "retried" if rows == old else "already committed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    args = parser.parse_args()
    try:
        cli = args.cli.resolve(strict=True)
        for client in ("cli", "python", "typescript"):
            exercise(cli, client)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
