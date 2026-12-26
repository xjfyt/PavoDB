"""Extract a bounded, offline plan report from pavo's local JSONL responses."""
import argparse
import json
import math
from pathlib import Path

from profile_page import render

MAX_FRAME = 16 * 1024 * 1024
MAX_TOTAL = 64 * 1024 * 1024
MAX_FILES = 32
MAX_REPORTS = 512

ROOTS = ("Empty", "NodeScan", "PrimaryKeySeek", "PrimaryKeyScan", "PropertySeek")
HOPS = ("AdjacencySeek", "EdgeScan")
RESULTS = ("NodeProjection", "FilteredNodeProjection", "NodeCount", "FilteredNodeCount",
           "NonNullCount", "FilteredNonNullCount")
READS = ("calls", "actualReads", "nodeRecords", "edgeRecords")


def require(test, message="帧与按需查询协议不符"):
    if not test:
        raise ValueError(message)


def integer(value):
    require(type(value) is int and 0 <= value < 2**64, "计数或时间超出范围")
    return value


def counters(obj, *keys):
    require(isinstance(obj, dict))
    return {key: integer(obj[key]) for key in keys}


def audit(obj):
    data = counters(obj, "nodes", "edges", "primaryKeys", "propertyKeys", "outgoingKeys",
                    "incomingKeys", "endpointChecks", "endpointHits", "denseEdges", "packedEdges",
                    "wideEdges", "directEdges", "nodePassNs", "edgePassNs", "finishNs",
                    "auditNs", "openNs")
    edges = data["edges"]
    require(data["nodes"] == data["primaryKeys"]
            and edges == data["outgoingKeys"] == data["incomingKeys"]
            and edges == sum(data[k] for k in ("denseEdges", "packedEdges", "wideEdges", "directEdges"))
            and edges <= data["endpointChecks"] <= edges * 2
            and data["endpointHits"] <= data["endpointChecks"], "审计计数不一致")
    require(data["nodePassNs"] + data["edgePassNs"] + data["finishNs"]
            <= data["auditNs"] <= data["openNs"], "审计时间不一致")
    return data


def operators(rows, success):
    require(isinstance(rows, list) and len(rows) <= 6)
    if not rows:
        require(not success, "成功查询缺少执行计划")
        return []
    require(all(isinstance(row, dict) for row in rows))
    names = [row["operator"] for row in rows]
    require(names[0] in ROOTS)
    start = 1
    while start < len(rows) and names[start] in HOPS:
        start += 1
    if names[0] == "Empty":
        require(len(rows) == 1)
    else:
        require(start <= 3 and start < len(rows) and names[start] in RESULTS
                and names[start + 1:] in ([], ["Slice"], ["TopK", "Slice"]))
    result = []
    for i, (row, name) in enumerate(zip(rows, names)):
        require(isinstance(row["detail"], str))
        step = {"operator": name}
        if i < start:
            step.update(counters(row, *READS))
            step["estimatedReads"] = row["estimatedReads"]
            if name == "AdjacencySeek":
                require(step["estimatedReads"] is None)
            else:
                integer(step["estimatedReads"])
            if name in HOPS:
                require(row["detail"] in ("in", "out"))
                step["direction"] = row["detail"]
        else:
            require(all(row[k] is None for k in (*READS, "estimatedReads")))
        result.append(step)
    return result


def timing(obj, rows, success):
    if obj is None:
        return None
    data = counters(obj, "elapsedNs", "consumerNs")
    require(data["consumerNs"] <= data["elapsedNs"])
    # A failed request can have produced a row but never delivered a full page.
    if obj["firstRowNs"] is None:
        require(obj["lastRowNs"] is None and rows == 0)
    else:
        data.update(counters(obj, "firstRowNs", "lastRowNs"))
        require((not success or rows > 0)
                and data["firstRowNs"] <= data["lastRowNs"] <= data["elapsedNs"])
    return data


class Replies:
    """One process per file. Hold just the current column layout and page totals."""

    def __init__(self):
        self.clear()
        self.opened = None
        self.family = None

    def clear(self):
        self.columns = None
        self.rows = self.batches = self.first = self.last = 0

    def page(self, frame):
        names, rows = frame["columns"], frame["rows"]
        require(isinstance(names, list) and names and all(isinstance(name, str) for name in names))
        require(isinstance(rows, list) and all(isinstance(row, list) and len(row) == len(names)
                                               for row in rows), "分页列数不符")
        if self.family == "session":
            require(len(rows) <= 4096)
        if self.columns is None:
            self.columns = names
            self.first = len(rows)
        else:
            require(names == self.columns and self.last == self.first
                    and 0 < len(rows) <= self.first, "分页不连续")
        self.last = len(rows)
        self.rows += self.last
        self.batches += 1

    def incomplete(self):
        return dict(status="interrupted", received=self.rows, pages=self.batches)

    def query(self, frame, success):
        if success:
            require(not ({"code", "message", "error"} & frame.keys()))
        else:
            require(not ({"revision", "rows", "complete"} & frame.keys()))
        obj = frame["profile"]
        result = counters(obj, "rows", "batches", "matchedRows", "steps", "bytes")
        require(obj["complete"] is success, "结束帧和执行状态冲突")
        result["operators"] = operators(obj["operators"], success)
        result["timing"] = timing(obj["timing"], result["rows"], success)
        if success:
            require(self.batches > 0, "缺少结果批次")
            result["status"] = "complete"
            if self.family == "session":
                result["revision"] = integer(frame["revision"])
            else:
                result["openNs"] = integer(frame["openNs"])
        else:
            code = frame["code"]
            require(isinstance(code, str) and code and isinstance(frame["message"], str))
            result["status"] = code if code in ("budget", "cancelled") else "error"
            if code == "cancelled":
                require(self.family == "session" and self.batches > 0)
        result.update(received=self.rows, pages=self.batches)
        # deliver() charges the callback before the session encodes its frame.
        # A frame over 16 MiB can fail without reaching the channel.
        missing = result["batches"] - self.batches
        delta = result["rows"] - self.rows
        require((missing == 0 and delta == 0)
                or (self.family == "session" and result["status"] == "budget"
                    and missing == 1 and 0 <= delta <= 4096), "实际分页和统计不一致")
        return result

    def session(self, frame):
        kind = frame["type"]
        require(kind in ("batch", "done", "error"))
        if kind == "batch":
            require(set(frame) == {"type", "columns", "rows"})
            self.page(frame)
            return None
        if "profile" in frame:
            require(not ({"rows", "columns", "complete", "openAudit", "commitUnknown",
                          "changed", "encodedBytes"} & frame.keys()))
            result = self.query(frame, kind == "done")
            self.clear()
            return result
        if kind == "error":
            require("openAudit" not in frame)
            result = self.incomplete() if self.batches else None
            self.clear()
            return result
        revision = integer(frame["revision"])
        if "openAudit" in frame:
            require(not self.batches and integer(frame["audits"]) == 1)
            data = audit(frame["openAudit"])
            require(data["nodes"] == integer(frame["nodes"]) and data["edges"] == integer(frame["edges"]))
            if self.opened is not None:
                require(data == self.opened, "同一会话开库统计变化")
                return None
            self.opened = data
            return dict(status="audit", audit=data, revision=revision)
        # Ignore ordinary reads and control/write replies. Never report them as
        # successful queries or infer commit status from a session revision.
        require(not self.batches or set(frame) == {"type", "revision"})
        self.clear()
        return None

    def accept(self, frame, diagnostic=False):
        require(isinstance(frame, dict))
        family = "session" if "type" in frame else "once"
        require(self.family in (None, family), "同一文件混入其他进程")
        self.family = family
        if family == "session":
            require(not diagnostic)
            return self.session(frame)
        if diagnostic:
            required = {"code", "message", "profile"}
            require(set(frame) in (required, required | {"openNs"}))
            result = self.query(frame, False)
            if "openNs" in frame:
                result["openNs"] = integer(frame["openNs"])
        elif frame.get("operation") == "verify":
            require(not self.batches and frame["ok"] is True and "profile" not in frame)
            result = dict(status="audit", audit=audit(frame["openAudit"]))
        else:
            if "rows" in frame:
                require(not ({"complete", "rowCount", "batchCount"} & frame.keys())
                        and not ("profile" in frame and self.batches))
                self.page(frame)
                if "profile" not in frame:
                    return None
            else:
                require(frame["complete"] is True and integer(frame["rowCount"]) == self.rows
                        and integer(frame["batchCount"]) == self.batches, "批次数或行数不符")
            result = self.query(frame, True)
        self.clear()
        self.family = "finished"
        return result


def object_pairs(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "JSON 键重复")
    return obj


def finite(token):
    number = float(token)
    require(math.isfinite(number), "JSON 数值无效")
    return number


def entries(paths):
    require(1 <= len(paths) <= MAX_FILES, "需要 1 至 32 个输入")
    items = []
    total = 0
    for source, path in enumerate(paths, 1):
        replies = Replies()
        require(path.is_file(), f"输入 {source} 需要普通文件")
        with path.open("rb") as stream:
            line = 0
            while raw := stream.readline(MAX_FRAME + 3):
                line += 1
                total += len(raw)
                require(total <= MAX_TOTAL, "输入合计超过 64 MiB")
                try:
                    require(raw.endswith(b"\n"), "行过长或缺少 LF 结束符")
                    raw = raw[:-2] if raw.endswith(b"\r\n") else raw[:-1]
                    require(len(raw) <= MAX_FRAME, "单帧超过 16 MiB")
                    text = raw.decode("utf-8-sig" if line == 1 else "utf-8")
                    prefix = "pavo: "
                    frame = json.loads(text.removeprefix(prefix), object_pairs_hook=object_pairs,
                                       parse_constant=finite, parse_float=finite)
                    entry = replies.accept(frame, text.startswith(prefix))
                    del raw, text, frame
                except (KeyError, ValueError, TypeError, RecursionError, OverflowError):
                    # Never echo a path, a field name or an arbitrary JSON value.
                    raise ValueError(f"输入 {source} 第 {line} 行无效，检查帧长度、格式与统计") from None
                if entry is not None:
                    items.append(dict(entry, source=source))
                    require(len(items) <= MAX_REPORTS, "报告超过 512 项")
            require(line, f"输入 {source} 为空")
            if replies.batches:
                items.append(dict(replies.incomplete(), source=source))
                require(len(items) <= MAX_REPORTS, "报告超过 512 项")
    require(items, "输入没有统计或未结束的分页")
    return items


def generate(paths, output):
    page = render(entries(paths))
    with output.open("x", encoding="utf-8", newline="\n") as target:
        target.write(page)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", nargs="+", type=Path, metavar="FILE.jsonl")
    parser.add_argument("--output", required=True, type=Path, metavar="NEW.html")
    args = parser.parse_args(argv)
    try:
        generate(args.inputs, args.output)
    except ValueError as exc:
        parser.error(str(exc))
    except FileExistsError:
        parser.error("输出已存在，请指定新文件")
    except OSError:
        parser.error("无法读写本地文件，请检查目录和权限")


if __name__ == "__main__":
    main()
