"""用公开 JSONL 协议逐帧验证，保留列序、数值类型、重复行和提交边界。"""

import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from scenarios import canonical


class Difference(Exception):
    """候选已运行，实际断言与清单不同。"""


class Inconclusive(Exception):
    """已运行但缺少预定观测。"""


def require(condition, message):
    if not condition:
        raise Difference(message)


def unique_pairs(pairs):
    value = dict(pairs)
    require(len(value) == len(pairs), "duplicate response field")
    return value


def compare(frame, case, index):
    expected = {"id": index, **case["expect"]}
    require(isinstance(frame, dict), f"step {index}: expected an object")
    frame = dict(frame)
    if expected["ok"] is False:
        require(frame.get("ok") is False and frame.get("stage") == expected["stage"],
                f"step {index}: expected {expected['stage']} error, received {canonical(frame)[:360]}")
        error = frame.pop("error", None)
        require(isinstance(error, str) and error.strip(), f"step {index}: missing diagnostic")
        if case["reason"]:
            require(case["reason"] in error, f"step {index}: unexpected diagnostic {error[:200]}")
    elif not case["ordered"]:
        require(isinstance(frame.get("rows"), list), f"step {index}: missing rows")
        for obj in (frame, expected):
            obj["rows"] = sorted(obj["rows"], key=canonical)
    require(canonical(frame) == canonical(expected),
            f"step {index}: expected {canonical(expected)[:360]}, received {canonical(frame)[:360]}")


def verify(raw, steps):
    require(raw.endswith(b"\n"), "unterminated response")
    lines = raw[:-1].split(b"\n")
    require(len(lines) == len(steps), f"expected {len(steps)} replies, received {len(lines)}")
    for index, (line, case) in enumerate(zip(lines, steps), 1):
        try:
            frame = json.loads(line.decode("utf-8"), object_pairs_hook=unique_pairs)
            compare(frame, case, index)
        except (ValueError, UnicodeError) as error:
            raise Difference(f"step {index}: invalid JSON response") from error
    return {"frames": len(lines), "stdoutSha256": hashlib.sha256(raw).hexdigest()}


def check_runner(runner, spec):
    steps = spec["steps"]
    with tempfile.TemporaryDirectory(prefix="pavo-core-") as tmp:
        requests = []
        for index, case in enumerate(steps, 1):
            command = {"id": index, **case["command"]}
            if command["op"] == "open" and command["path"] != ":memory:":
                require(command["path"] == "@db", "only isolated database paths are allowed")
                command["path"] = str(Path(tmp) / "graph")
            requests.append(canonical(command))
        result = subprocess.run([runner], input=("\n".join(requests) + "\n").encode("utf-8"),
                                capture_output=True, timeout=45, cwd=tmp, check=True)
        return verify(result.stdout, steps)
