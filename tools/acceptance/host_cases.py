"""SDK 和宿主。仅连接测试进程新开的回环端口。"""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from migration_cases import ORIGINS
from python_cases import Blocked, invoke, require_package
from runner_cases import Difference, require, unique_pairs
from scenarios import Scenario, python_test, rust
from rust_cases import ROOT


DRIVER_CASES = [
    "handshake", "bad-auth", "typed-parameters", "unsupported-types", "paged-stream",
    "commit-discard", "rollback", "error-recovery", "multiplex", "read-mode", "bookmarks",
    "database", "budgets", "writer-timeout", "pool-switch", "projection", "procedures",
    "algorithms", "retrieval", "proofs", "stale-page", "revocation", "reopen",
]


def sdk(key, title, name):
    return python_test(key, title, "tools/python", "test_pavodb.Client.test_" + name)


def ts(key, title, name):
    return Scenario(key, title, "typescript", {"name": name})


def viewer(key, title, point):
    return python_test(key, title, "prototypes/hosts", "__main__.Viewer.test_" + point)


CASES = [
    rust("H01", "命令行脚本正确处理引号和注释内的分隔符", "pavodb", "cli",
         "script_delimiters_preserve_quoted_text_and_comments"),
    rust("H02", "命令行原子脚本失败或未结束时回滚", "pavodb", "cli",
         "atomic_and_unfinished_writes_roll_back_on_errors"),
    rust("H03", "命令行表格和 CSV 分别保留控制字符及引号", "pavodb", "cli",
         "csv_quotes_records_and_table_escapes_controls"),
    rust("H04", "磁盘查询命令支持参数和格式且拒绝不支持的形状", "pavodb", "disk_cli",
         "disk_query_formats_parameters_and_rejections"),
    sdk("H05", "Python 仅允许显式写入并固定只读事务", "explicit_write_only_and_pinned_reads"),
    sdk("H06", "Python 重开后拒绝跨连接预编译句柄", "reopen_prepared_and_foreign_handle"),
    sdk("H07", "Python 用户异常与已捕获的引擎错误均触发回滚",
        "user_exception_and_caught_engine_failure_rollback"),
    sdk("H08", "Python 分页保持空值和重复结果", "pages_preserve_null_and_duplicates"),
    sdk("H09", "Python 单线程所有权和关闭行为", "thread_ownership_and_close"),
    sdk("H10", "Python 图检索保留来源与排序", "graphrag_provenance_and_rank"),
    ts("H11", "TypeScript 大整数、只读文件和跨会话计划",
       "explicit writes, high INT64 keys, unchanged read-only file and foreign plans"),
    ts("H12", "TypeScript 预编译分页跨帧保留列和字符",
       "prepared fetch retains duplicate rows, NULL, columns and UTF-8 across frames"),
    ts("H13", "TypeScript 回调失败和挂起请求中止事务",
       "client errors fail closed; pending statements and callback errors roll back"),
    ts("H14", "TypeScript 事务句柄不允许逃逸或重叠", "transaction handles cannot escape or overlap"),
    ts("H15", "TypeScript 分析过程使用当前事务快照与参数",
       "analysis reads the current transaction snapshot and accepts parameters"),
    Scenario("H16", "C11 编译客户程序及 ctypes 验证句柄、读写和错误", "native", {
        "script": "crates/pavodb-ffi/tests/smoke.py",
        "lines": ["PavoDB C ABI v1: C11 and Python ctypes passed"],
    }),
    Scenario("H17", "动态库导出、重定位及两种原版各自的双向加载顺序", "native", {
        "script": "crates/pavodb-ffi/tests/coexist.py", "wheels": ORIGINS,
        "lines": ["12 versioned exports, no extra definitions", "C client ran with relocated library",
                  "pavo + kuzu passed", "kuzu + pavo passed", "pavo + ladybug passed", "ladybug + pavo passed"],
    }),
    viewer("H18", "只读浏览器加载真实目录统计和页面资源", "C36"),
    viewer("H19", "浏览器搜索后邻居行与平行边保持方向和身份", "C37"),
    viewer("H20", "浏览器分组统计与图实体载荷严格区分", "C38"),
    viewer("H21", "浏览器拒绝任意语句、切库及非回环来源", "C39"),
    viewer("H22", "未加载快照时健康检查与浏览入口分离", "C40"),
    Scenario("H23", "HTTP 回环服务复核认证、并发、原子批次和容量预算", "server", {
        "script": "crates/pavodb-server/tests/smoke.py", "lines": ["HTTP smoke passed"],
    }),
    Scenario("H24", "Bolt 直连原始帧覆盖中断、超时、错误恢复与断连", "server", {
        "script": "crates/pavodb-server/tests/bolt_smoke.py", "lines": ["Bolt 5.4 loopback smoke passed"],
    }),
    Scenario("H25", "官方驱动完整复验直连、角色视图和运行中撤权", "driver", {
        "script": "tools/conformance/bolt_candidate.py", "version": "6.0.3", "cases": DRIVER_CASES,
    }),
]


def verify_tap(output, name):
    lines = output.splitlines()
    for text in [f"ok 1 - {name}", "1..1", "# tests 1", "# pass 1", "# fail 0",
                 "# cancelled 0", "# skipped 0", "# todo 0"]:
        require(lines.count(text) == 1, f"Node TAP missing {text}")


def check_ts(runner, spec):
    name = spec["name"]
    args = ["node", "--test", "--test-reporter=tap", "--test-name-pattern=^" + re.escape(name) + "$",
            "tools/typescript/pavodb.test.ts"]
    result = subprocess.run(args, cwd=ROOT, env=dict(os.environ, PAVO_RUNNER=str(runner)),
                            capture_output=True, timeout=90)
    if result.returncode and b"not ok " in result.stdout:
        raise Difference(f"Node test failed: {name}")
    result.check_returncode()
    verify_tap(result.stdout.decode("utf-8"), name)
    return {"exact": name}


def check_smoke(binary, spec):
    args = [spec["script"], binary]
    if "pavodb-ffi" in spec["script"]:
        if sys.platform == "win32" and not (binary / "pavodb_ffi.dll.lib").is_file():
            raise Blocked("missing pavodb_ffi.dll.lib")
        compiler = "cl.exe" if sys.platform == "win32" else os.environ.get("CC", "cc")
        if not shutil.which(compiler):
            raise Blocked("missing C compiler")
    if "wheels" in spec:
        tool = "dumpbin.exe" if sys.platform == "win32" else "nm"
        if not shutil.which(tool):
            raise Blocked(f"missing {tool}")
        for name, version in spec["wheels"].items():
            require_package(name, version)
        args.append("--wheels")
    result = invoke(args, timeout=240)
    if result.returncode and b"AssertionError" in result.stderr:
        raise Difference(f"script assertion failed: {spec['script']}")
    if result.returncode and b"requires a shared console" in result.stderr:
        raise Blocked("Windows server checks require a shared console")
    result.check_returncode()
    lines = result.stdout.decode("utf-8", errors="replace").splitlines()
    for expected in spec["lines"]:
        require(lines.count(expected) == 1, f"missing completion line: {expected}")
    return {"checks": spec["lines"]}


def check_driver(server, spec):
    require_package("neo4j", spec["version"])
    with tempfile.TemporaryDirectory(prefix="pavo-driver-check-") as tmp:
        report = Path(tmp) / "report.json"
        result = invoke([spec["script"], "--server", server, "--report", report], timeout=180)
        if not report.exists():
            result.check_returncode()
            raise Difference("missing Bolt report")
        data = json.loads(report.read_bytes(), object_pairs_hook=unique_pairs)
    cases = data["cases"]
    require(data.get("driver") == spec["version"] and data.get("analytics") is True,
            "wrong driver or feature profile")
    require(cases == dict.fromkeys(spec["cases"], "pass") and data.get("passed") is True,
            "Bolt incomplete: " + ", ".join(key for key in spec["cases"] if cases.get(key) != "pass"))
    result.check_returncode()
    return {"driver": data["driver"], "cases": cases}
