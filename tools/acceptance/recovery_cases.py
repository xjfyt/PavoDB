"""每个故障在新建的隔离目录发生，复核提交边界、文件和索引。"""

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

from runner_cases import Difference, Inconclusive, require
from rust_cases import ROOT
from scenarios import Scenario, flow, query as q, reject, rust, step
from write_cases import ONE, V, ids


BEGIN = step("begin", tx=True)
WRITE = q("CREATE (:V {id:1})", tx=True)
COMMIT = step("commit")
ROLLBACK = step("rollback")
ONLY_ROLLBACK = step("commit", fail="transaction", reason="rollback required")
REOPEN = [step("close"), step("open", path="@db", existing=True)]
PAGED = q("UNWIND [1,2] AS x RETURN x", ["x"], [[1]], tx=True, more=True, pageSize=1)
NO_HANDLE = step("execute", handle=1, fail="protocol", reason="unknown prepared handle")


def storage(key, title, name):
    return rust(key, title, "pavodb-storage", "lib", "tests::" + name)


CASES = [
    flow("T01", "写事务可读自身数据且回滚后立即消失", V, BEGIN, WRITE,
         q("MATCH (n:V) RETURN n.id", ["n.id"], [[1]], tx=True), ROLLBACK, ids()),
    flow("T02", "同一事务的建表和数据在关闭重开后同时可见", BEGIN,
         q("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", tx=True), WRITE,
         COMMIT, *REOPEN, ids(1), path="@db"),
    flow("T03", "剩余页阻止提交直至最后一页已读", V, BEGIN, WRITE, PAGED,
         step("commit", fail="protocol", reason="pending"),
         step("fetch", columns=["x"], rows=[[2]], tx=True), COMMIT, ids(1)),
    flow("T04", "取消未取完结果会释放游标并回滚显式写入", V, BEGIN, WRITE, PAGED,
         step("cancel"), step("fetch", fail="protocol"), BEGIN, ROLLBACK, ids()),
    flow("T05", "取消分页无法撤销已自动提交的整句",
         V, q("UNWIND [1,2] AS x CREATE (n:V {id:x}) RETURN n.id",
              ["n.id"], [[1]], more=True, pageSize=1), step("cancel"), *REOPEN, ids(1, 2), path="@db"),
    flow("T06", "只读事务拒绝写入且要求回滚", V, step("begin", readOnly=True, tx=True),
         reject("CREATE (:V {id:1})", "transaction", "read-only"), ONLY_ROLLBACK, ROLLBACK, ids()),
    flow("T07", "预编译语法错误撤销前序写入并阻止提交", V, BEGIN, WRITE,
         step("prepare", query="RETURN (", fail="parse"), ONLY_ROLLBACK, ROLLBACK, ids()),
    flow("T08", "无效句柄属于协议错误且不破坏现有事务", V, BEGIN, WRITE,
         NO_HANDLE, COMMIT, ids(1)),
    flow("T09", "关闭未提交事务清理旧句柄且新连接不复用编号", V,
         step("prepare", query="RETURN 1", extra={"handle": 1}), BEGIN, WRITE, *REOPEN,
         step("prepare", query="RETURN 2", extra={"handle": 2}), NO_HANDLE, ids(), path="@db"),
    flow("T10", "低于文件逻辑大小的打开预算失败且不改变文件内容", V, ONE, step("close"),
         step("open", path="@db", existing=True, maxGraphBytes=1, fail="storage", reason="max_graph_bytes"),
         step("open", path="@db", existing=True), ids(1), path="@db"),
    flow("T11", "重复开启失败保留原事务且无事务时拒绝提交", V,
         step("commit", fail="transaction", reason="no active"), BEGIN, WRITE,
         step("begin", fail="transaction", reason="already active"), ROLLBACK, ids()),
    rust("T12", "会话固定读快照并排斥第二写者", "pavodb", "sessions", "snapshot_and_writer_exclusion"),
    rust("T13", "并发读者跨越相同提交边界", "pavodb", "transaction_model",
         "concurrent_readers_cross_the_same_commit_boundary"),
    storage("T14", "刷盘后丢确认封存所有克隆并靠重开恢复",
            "concurrency::lost_ack_seals_clones_even_when_reopen_finds_the_commit"),
    storage("T15", "暂存阶段失败不会发布部分目录与记录",
            "failed_staging_aborts_partial_catalog_and_data_writes"),
    rust("T16", "等体积索引替换可检出且中断重建保持原状态", "pavodb-storage", "lib",
         "index::tests::same_size_swaps_require_full_verification_and_rebuild_is_atomic"),
    rust("T17", "多轮提交、失败、重开与外部多重图模型逐轮比对", "pavodb", "transaction_model",
         "committed_multigraph_matches_model_after_failures_and_reopens"),
    storage("T18", "旧格式保持只读且不会原地提升", "legacy_is_read_only_and_never_promoted_in_place"),
    rust("T19", "错误属性倒排与统计可以被验证并修复", "pavodb-storage", "lib",
         "index::tests::property_indexes::swapped_postings_and_bad_statistics_are_detected_and_repaired"),
    storage("T20", "同步中创建的读者固定上一提交且不阻塞",
            "concurrency::readers_pin_the_previous_commit_while_sync_is_in_flight"),
    Scenario("T21", "提交前强制终止进程后找不到私有写入", "fault", {"point": "preCommitKill"}),
    Scenario("T22", "确认提交后强制终止进程仍可双向遍历", "fault", {"point": "C29"}),
    Scenario("T23", "未来版本头被拒绝且原文件字节与时间戳不变", "fault", {"point": "C30"}),
    Scenario("T24", "未知魔数被拒绝且不产生旁文件", "fault", {"point": "unknownMagic"}),
    Scenario("T25", "提交响应未确认时只允许完整新旧快照且可继续追加", "interrupted",
             {"nodes": 1024, "delays": [0, 1, 8]}),
]


def check_fault(runner, spec):
    loader = importlib.util.spec_from_file_location("pavo_faults", ROOT / "tools/bench/bench.py")
    bench = importlib.util.module_from_spec(loader)
    loader.loader.exec_module(bench)
    args = SimpleNamespace(runner=runner, deadline=time.monotonic() + 60, timeout=15)
    result = bench.run_case(args, spec["point"])
    if result["status"] == "timeout":
        raise TimeoutError("fault injection timed out")
    require(result["status"] == "pass", f"fault {spec['point']} failed: {result.get('error')}")
    key = "fixtureSha256" if spec["point"] in ("C30", "unknownMagic") else "reopenMs"
    return {"point": spec["point"], key: result[key]}


def check_interrupted(runner, spec):
    with tempfile.TemporaryDirectory(prefix="pavo-interrupt-") as tmp:
        report = Path(tmp) / "interrupt.json"
        args = [sys.executable, ROOT / "tools/bench/commit_crash.py", "--runner", runner,
                "--report", report, "--nodes", str(spec["nodes"]), "--delays-ms", *map(str, spec["delays"])]
        result = subprocess.run(args, capture_output=True, timeout=150)
        if not report.exists():
            result.check_returncode()
            raise Difference("no crash report")
        data = json.loads(report.read_text(encoding="utf-8"))
    cases = data["cases"]
    require([c["trigger"] for c in cases] == ["before", *spec["delays"], "ack"], "missing crash points")
    require(data["failed"] == 0 and all(c["status"] == "pass" and c["phase"] == "complete" for c in cases),
            "recovery or append failed after interruption")
    require(cases[0]["recovered"] == "old" and cases[-1]["recovered"] == "new", "wrong control snapshot")
    if data["status"] == "inconclusive":
        raise Inconclusive("did not observe an unacknowledged commit")
    require(data["status"] == "pass" and bool(data["unconfirmed"]),
            "missing unconfirmed commit observation")
    result.check_returncode()
    return {"unconfirmed": data["unconfirmed"], "triggers": [c["trigger"] for c in cases]}
