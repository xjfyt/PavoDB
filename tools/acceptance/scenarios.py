"""固定输入和断言。场景编号、标题不参与输入指纹，避免换名重复计数。"""

from dataclasses import dataclass
import hashlib
import json


GROUPS = {
    "C": ("目录与类型", 30),
    "R": ("读查询", 40),
    "W": ("写与约束", 30),
    "P": ("路径", 30),
    "T": ("事务恢复", 25),
    "M": ("迁移", 20),
    "H": ("SDK 与宿主", 25),
}


def canonical(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, allow_nan=False, separators=(",", ":"))


def digest(value):
    return hashlib.sha256(canonical(value).encode("utf-8")).hexdigest()


@dataclass(frozen=True)
class Scenario:
    id: str
    title: str
    kind: str
    spec: dict

    def fingerprint(self):
        return digest([self.kind, self.spec])


def step(op, *, columns=(), rows=(), fail=None, reason=None, tx=False, more=False,
         ordered=True, extra=None, **fields):
    """每个成功响应都检查空表头、空行、事务和分页状态，失败检查阶段与诊断。"""
    if fail is not None:
        expected = {"ok": False, "stage": fail}
    else:
        expected = {"ok": True, "columns": list(columns), "rows": list(rows),
                    "inTransaction": tx, "more": more, **(extra or {})}
        if reason or any(len(row) != len(columns) for row in rows):
            raise ValueError(f"invalid expectation for {op}")
    return {"command": {"op": op, **fields}, "expect": expected, "ordered": ordered,
            "reason": reason}


def query(text, columns=(), rows=(), **kwargs):
    return step("execute", query=text, columns=columns, rows=rows, **kwargs)


def reject(text, stage, reason=None, **kwargs):
    return query(text, fail=stage, reason=reason, **kwargs)


def flow(key, title, *steps, path=":memory:", **options):
    if path not in (":memory:", "@db"):
        raise ValueError("only isolated databases are allowed")
    return Scenario(key, title, "runner", {"steps": [
        step("open", path=path, **options), *steps, step("close")
    ]})


def rust(key, title, package, target, test, features=()):
    return Scenario(key, title, "rust", {"package": package, "target": target, "test": test,
                                          "features": list(features)})


def python_test(key, title, directory, name):
    return Scenario(key, title, "unittest", {"directory": directory, "name": name})
