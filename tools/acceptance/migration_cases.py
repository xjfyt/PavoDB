"""五条跨引擎断言均要求两种原版通过，另有十五条本地迁移检查。"""

import json
import re
import shlex
import subprocess
import sys

from python_cases import Blocked, invoke, require_package
from runner_cases import Difference, require, unique_pairs
from rust_cases import ROOT
from scenarios import Scenario, python_test


ORIGINS = {"kuzu": "0.11.1", "ladybug": "0.21.2"}


def both(key, title, point):
    return Scenario(key, title, "roundtrip", {"origins": ORIGINS, "point": point})


def local(key, title, name):
    return python_test(key, title, "tools/acceptance", "migration_checks.Migration.test_" + name)


CASES = [
    both("M01", "原版经候选库回导后大整数、空值及标量不变", "C31"),
    both("M02", "原版多端点关系按标签分流到候选库", "C32"),
    both("M03", "恢复断点后回导平行边逐条保留且不重放", "C33"),
    both("M04", "尾分片损坏时在建立目标目录前拒绝", "C34"),
    both("M05", "往返及失败导入均不改变原版源文件摘要", "C35"),
    local("M06", "导出受约束表明确拒绝语义降级", "constraints"),
    local("M07", "非空日志旁文件阻止快照导出", "dirty_snapshot"),
    local("M08", "外部保存的清单摘要不匹配时禁止导入", "manifest"),
    local("M09", "全新导入拒绝覆盖已有目标", "destination"),
    local("M10", "断点标记不属于当前清单时保留暂存库", "identity"),
    local("M11", "目录尚未建完却已有数据时拒绝自动补表", "incomplete_schema"),
    local("M12", "同数量但不同值不能冒充已提交分片", "changed_content"),
    local("M13", "部分分片不会被当作完整断点", "partial_shard"),
    local("M14", "恢复前发现额外目标行时保持原状", "extra_rows"),
    local("M15", "无序的完整前缀可续传且重复恢复幂等", "resume"),
    local("M16", "混合端点键类型和空关系流均可还原", "mixed_keys"),
    local("M17", "同一分片内主键冲突撤销整片", "duplicate_key"),
    local("M18", "缺失端点导致少边时重开校验禁止错误成功", "missing_endpoint"),
    local("M19", "带引号的多行文本作为值往返并与空串区分", "text_as_value"),
    local("M20", "全量校验之后分片被更改时读取前再次拒绝", "recheck_before_use"),
]


def failure_detail(stderr):
    """Only carry fixed labels from the synthetic worker, never data or paths."""
    exceptions = {
        "TimeoutExpired", "TimeoutError", "PermissionError", "FileNotFoundError",
        "OSError", "FileExistsError", "BrokenPipeError", "RuntimeError",
        "ValueError", "AssertionError", "MemoryError", "UnicodeDecodeError",
    }
    assertions = {
        "wrong node values", "wrong bool/double values", "wrong edge counts V -> V",
        "wrong edge counts V -> W", "source file changed", "corruption not detected",
        "wrong rejection",
    }
    for line in reversed(stderr.decode("utf-8", errors="replace").splitlines()):
        kind, _, message = line.partition(": ")
        if kind not in exceptions:
            continue
        if kind in ("ValueError", "AssertionError") and message in assertions:
            return f"{kind} ({message})"
        if kind == "RuntimeError":
            if message == ("open/storage: No mapping for the Unicode character exists "
                           "in the target multi-byte code page."):
                return "RuntimeError (open/storage, code page mapping)"
            stage = re.match(r"(open|close|execute|fetch)/(storage|protocol|constraint|parse|"
                             r"bind|execute|budget|transaction|unsupported):", message)
            if stage:
                return f"{kind} ({stage[1]}/{stage[2]})"
        if kind in ("ValueError", "TimeoutError"):
            failure = re.fullmatch(r"runner (closed|timed out) at (open|close|execute|fetch)", message)
            if failure:
                return f"{kind} (runner {failure[1]} at {failure[2]})"
        if kind in ("PermissionError", "FileNotFoundError", "OSError", "FileExistsError"):
            code = re.match(r"\[(WinError|Errno) ([0-9]{1,5})\]", message)
            if code:
                return f"{kind} ({code[1]} {code[2]})"
        return kind
    return "no classified diagnostic"


def roundtrip(runner, name, version, diagnostics):
    require_package(name, version)
    worker = ("tools/acceptance/reference_worker.py" if sys.platform == "win32"
              else "tools/conformance/reference.py")
    source = shlex.join([sys.executable, str(ROOT / worker), name])
    result = invoke(["tools/migration/roundtrip.py", "--source-runner", source,
                     "--runner", shlex.join([str(runner)])], timeout=240)
    if result.returncode not in (0, 1):
        result.check_returncode()
    observations = verify_roundtrip(result.stdout, result.returncode)
    if result.returncode:
        diagnostics[name] = failure_detail(result.stderr)
    return observations


def verify_roundtrip(output, status):
    data = json.loads(output, object_pairs_hook=unique_pairs)
    require(isinstance(data, dict) and set(data) == {f"C{i}" for i in range(31, 36)}
            and all(type(v) is bool for v in data.values()), "incomplete round-trip report")
    require(all(data.values()) == (status == 0), "round-trip exit status disagrees with report")
    return data


class RoundTrips:
    """每次验收复用两次完整往返的五个独立观察点，不跨验收复用结果。"""

    def __init__(self, runner):
        self.runner = runner
        self.results = {}
        self.diagnostics = {}

    def check(self, spec):
        problem = {}
        point = spec["point"]
        for engine, version in spec["origins"].items():
            if engine not in self.results:
                try:
                    self.results[engine] = roundtrip(self.runner, engine, version, self.diagnostics)
                except (Blocked, Difference, OSError, ValueError, subprocess.SubprocessError) as error:
                    self.results[engine] = error
            data = self.results[engine]
            if isinstance(data, Exception):
                problem[engine] = data
            elif not data[point]:
                detail = self.diagnostics.get(engine, "no classified diagnostic")
                problem[engine] = Difference(f"{engine} {point} failed or not reached ({detail})")
        if problem:
            if all(isinstance(error, Difference) for error in problem.values()):
                raise Difference(", ".join(str(error) for error in problem.values()))
            for error in problem.values():
                if not isinstance(error, Blocked):
                    raise error
            raise Blocked(", ".join(str(error) for error in problem.values()))
        return {"point": point, "origins": spec["origins"]}
