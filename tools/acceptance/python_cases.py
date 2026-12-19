"""Python 脚本和单项 unittest 的启动与完成条件。"""

import importlib.metadata
import os
import re
import subprocess
import sys

from runner_cases import Difference, require
from rust_cases import ROOT


class Blocked(Exception):
    """外部依赖或冻结的输入缺失。"""


def require_package(name, version):
    try:
        found = importlib.metadata.version(name)
    except importlib.metadata.PackageNotFoundError as exc:
        raise Blocked(f"missing {name}=={version}") from exc
    if found != version:
        raise Blocked(f"require {name}=={version}, found {found}")


def invoke(args, cwd=ROOT, runner=None, timeout=120):
    env = dict(os.environ, PYTHONUTF8="1", PYTHONIOENCODING="utf-8", NO_COLOR="1")
    env.pop("PYTHONOPTIMIZE", None)
    if runner is not None:
        env["PAVO_RUNNER"] = str(runner)
    return subprocess.run([sys.executable, *args], cwd=cwd, env=env, capture_output=True, timeout=timeout)


def verify_unittest(output, name):
    owner, method = name.rsplit(".", 1)
    # CPython 3.11 起括号内一般含完整限定测试名，早期仅显示测试类。
    names = {f"{method} ({qualifier}) ... ok" for qualifier in (owner, name)}
    lines = output.strip().splitlines()
    require(sum(line in names for line in lines) == 1, f"missing or skipped Python test {name}")
    require(len(re.findall(r"(?m)^Ran 1 test in [\d.]+s$", output)) == 1 and lines[-1] == "OK",
            "unittest did not confirm exactly one successful test")


def check_python(runner, spec):
    name = spec["name"]
    directory = spec["directory"]
    if directory == "prototypes/hosts":
        result = invoke(["test_viewer.py", "--runner", runner, name.rsplit("_", 1)[1]],
                        cwd=ROOT / directory)
    else:
        result = invoke(["-m", "unittest", "-v", name], cwd=ROOT / directory, runner=runner)
    output = result.stderr.decode("utf-8", errors="replace").replace("\r\n", "\n")
    if result.returncode and "FAILED (" in output:
        raise Difference(f"Python assertion failed: {name}")
    result.check_returncode()
    verify_unittest(output, name)
    return {"exact": name}
