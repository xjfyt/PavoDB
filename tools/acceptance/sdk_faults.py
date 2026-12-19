"""Run seven fault-injection checks separately from the frozen core corpus."""

import argparse
import json
from pathlib import Path

from registry import ROOT, text_hash
from run_core import Executor, measure, metadata, utc, verify_identity
from scenarios import Scenario, python_test


CASES = [
    python_test("PY1", "Python 超时后释放子进程", "tools/python",
                "test_pavodb.Client.test_stalled_runner_is_terminated"),
    python_test("PY2", "Python 拒绝错误响应编号", "tools/python",
                "test_pavodb.Client.test_wrong_response_id_is_rejected"),
    python_test("PY3", "Python 提交确认丢失后关闭会话", "tools/python",
                "test_pavodb.Client.test_lost_commit_acknowledgement_retires_session"),
    Scenario("TS1", "TypeScript 超时后释放子进程", "typescript",
             {"name": "a stalled child is terminated"}),
    Scenario("TS2", "TypeScript 拒绝错误响应编号", "typescript",
             {"name": "a response with the wrong id is rejected"}),
    Scenario("TS3", "TypeScript 提交确认丢失后关闭会话", "typescript",
             {"name": "lost commit acknowledgements retire the session"}),
    python_test("MCP1", "MCP 取消停滞调用后没有迟到响应", "tools/mcp",
                "test_mcp.Stdio.test_cancellation_kills_stalled_runner_without_late_result"),
]


def run(directory):
    executor = Executor(directory)
    report = metadata(executor)
    del report["expectedManifestSha256"]
    report["suite"] = "sdk-faults-v1"
    report["sources"] = {
        path: text_hash(ROOT / path)
        for path in ["tools/acceptance/fixtures/fault_runner.rs", "tools/acceptance/fixtures/fault_runner.py",
                     "tools/python/test_pavodb.py",
                     "tools/typescript/pavodb.test.ts", "tools/mcp/test_mcp.py"]
    }
    report["cases"] = [
        {"id": case.id, "title": case.title, "kind": case.kind, **measure(executor, case)}
        for case in CASES
    ]
    verify_identity(report, executor.digests())
    report["finishedUtc"] = utc()
    report["passed"] = sum(row["status"] == "pass" for row in report["cases"])
    report["status"] = "pass" if report["passed"] == len(CASES) == 7 else "fail"
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    with args.report.open("x", encoding="utf-8") as output:
        result = run(args.bin_dir)
        json.dump(result, output, ensure_ascii=False, allow_nan=False, indent=2)
        output.write("\n")
    print(f"sdk-faults-v1 {result['status']}: {result['passed']}/7")
    raise SystemExit(int(result["status"] != "pass"))
