"""Synchronous client for a trusted local PavoDB runner. Python 3.9+, stdlib only."""
from __future__ import annotations

import json
import math
import os
from pathlib import Path
import re
import subprocess
import threading
import weakref
from contextlib import contextmanager, suppress
from dataclasses import dataclass, field
from time import monotonic
from typing import Any, Callable, Iterator, Optional, Union

__all__ = ["DiskSession", "PavoError", "Prepared", "ProfiledResult", "Result", "Session",
           "preview_import_series"]
PathLike = Union[str, os.PathLike]
Options = Optional[dict[str, Any]]
_MAX_REQUEST = 4 * 1024 * 1024
_MAX_FRAME = 16 * 1024 * 1024 + 1024
# Disk limits count only the UTF-8 JSON payload. Our buffers also include LF.
_DISK_REQUEST_LINE = 1024 * 1024 + 1
_DISK_RESPONSE_LINE = 16 * 1024 * 1024 + 1
_PROCEDURE = re.compile(r"[A-Za-z_][A-Za-z_0-9]*\.[A-Za-z_][A-Za-z_0-9]*")


class PavoError(RuntimeError):
    """The stage is a runner error category, 'transport' or 'timeout'."""

    def __init__(self, stage: str, message: str, *, commit_unknown: bool = False,
                 profile: Options = None):
        if commit_unknown:
            message += " Commit outcome unknown. Reopen and check before retrying."
        super().__init__(f"{stage}: {message}")
        self.stage = stage
        self.message = message
        self.commit_unknown = commit_unknown
        self.profile = profile


@dataclass
class Result:
    """All pages in original order, including duplicate rows."""
    columns: list[str]
    rows: list[list[Any]]

    def records(self) -> Iterator[dict[str, Any]]:
        if len(set(self.columns)) != len(self.columns):
            raise ValueError("use distinct column aliases for records()")
        for row in self.rows:
            yield dict(zip(self.columns, row))


@dataclass
class ProfiledResult(Result):
    """Rows, the revision they came from and measurements from that same read."""
    revision: int
    profile: dict[str, Any]


@dataclass(frozen=True)
class Prepared:
    """A parsed statement owned by the session that prepared it."""
    _session: Session = field(repr=False)
    _handle: int

    def query(self, params: Options = None, *, page_size: int = 256) -> Result:
        return self._session.query(self, params, page_size=page_size)


def _value(obj: Any, depth: int = 0) -> None:
    """Reject implicit key coercion, large integer rounding and non-JSON values."""
    if depth > 64:
        raise ValueError("parameter nesting exceeds 64")
    if obj is None or type(obj) in (bool, str):
        return
    if type(obj) is int:
        if not -(1 << 63) <= obj < (1 << 63):
            raise ValueError("integer outside INT64")
    elif type(obj) is float:
        if not math.isfinite(obj):
            raise ValueError("expected a finite float")
    elif isinstance(obj, (list, tuple)):
        for item in obj:
            _value(item, depth + 1)
    elif isinstance(obj, dict):
        for k, v in obj.items():
            if not isinstance(k, str):
                raise TypeError("parameter object keys must be strings")
            _value(v, depth + 1)
    else:
        raise TypeError(f"unsupported parameter type {type(obj).__name__}")


def _params(params: Options) -> dict:
    if params is None:
        return {}
    if not isinstance(params, dict):
        raise TypeError("expected a parameter dictionary")
    _value(params)
    return params


def _unique_fields(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    # The decoder has already resolved escapes in every key at this depth.
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON field in response")
    return obj


def _finite_number(token: str) -> float:
    # Reject non-standard constants and finite-looking exponents that overflow.
    number = float(token)
    if not math.isfinite(number):
        raise ValueError("non-finite number in response")
    return number


def _load_frame(raw: bytes) -> Any:
    return json.loads(raw.decode("utf-8"), object_pairs_hook=_unique_fields,
                      parse_float=_finite_number, parse_constant=_finite_number)


def _decode(frame: bytes, token: int, in_tx: bool) -> dict:
    if not frame.endswith(b"\n") or len(frame) > _MAX_FRAME:
        raise ValueError("missing or oversized response")
    data = _load_frame(frame)
    if (not isinstance(data, dict) or type(data.get("id")) is not int
            or data["id"] != token or type(data.get("ok")) is not bool):
        raise ValueError("unexpected response envelope")
    if not data["ok"]:
        if not isinstance(data.get("error"), str) or not isinstance(data.get("stage"), str):
            raise ValueError("malformed error response")
        raise PavoError(data["stage"], data["error"])
    columns, rows = data.get("columns"), data.get("rows")
    if (data.get("inTransaction") is not in_tx
            or not isinstance(columns, list) or any(not isinstance(c, str) for c in columns)
            or not isinstance(rows, list)
            or any(not isinstance(r, list) or len(r) != len(columns) for r in rows)
            or type(data.get("more")) is not bool or (data["more"] and not rows)):
        raise ValueError("inconsistent transaction state or result")
    return data


class _Watchdog(threading.Thread):
    """One serial session. A timeout is terminal, so the worker fires at most once."""

    def __init__(self):
        super().__init__(name="pavodb-watchdog", daemon=True)
        self._condition = threading.Condition()
        self._proc = None
        self._expired = self._closed = False

    def arm(self, proc, timeout):
        with self._condition:
            self._proc = proc
            self._deadline = monotonic() + timeout
            self._condition.notify()

    def disarm(self):
        # Disarming and claiming a timeout use the same lock. A late wakeup
        # can only inspect the current deadline, never kill a later request.
        with self._condition:
            self._proc = None
            return self._expired

    def close(self):
        with self._condition:
            self._closed = True
            self._condition.notify()
        if self.ident is not None:
            self.join()

    def run(self):
        with self._condition:
            while not self._closed:
                if self._proc is None:
                    self._condition.wait()
                    continue
                remaining = self._deadline - monotonic()
                if remaining > 0:
                    self._condition.wait(min(remaining, threading.TIMEOUT_MAX))
                    continue
                self._expired = True
                proc = self._proc
                break
            else:
                return
        proc.kill()


class _Child:
    """One blocking JSONL connection. Retire both ends on transport failure."""

    def _launch(self, args, timeout):
        self._owner = threading.current_thread()
        self._pid, self._timeout = os.getpid(), timeout
        self._watchdog = _Watchdog()
        self._proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL)
        # The worker must not retain an abandoned session or its file lock.
        self._cleanup = weakref.finalize(self, _Child._reap, self._pid, self._proc, self._watchdog)
        try:
            self._watchdog.start()
        except BaseException:
            self._dispose()
            raise

    def _check_owner(self) -> None:
        if threading.current_thread() is not self._owner or self._pid != os.getpid():
            raise RuntimeError("a session cannot be shared across threads or processes")

    def _dispose(self) -> None:
        self._check_owner()
        self._proc = None
        self._cleanup()

    @staticmethod
    def _reap(pid, proc, watchdog):
        if pid != os.getpid():
            return
        watchdog.close()
        # Close stdin first so a healthy idle runner exits via EOF. Never flush a
        # broken frame after a timeout or interruption.
        try:
            try:
                proc.stdin.close()
            except OSError:
                pass
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        finally:
            proc.stdout.close()

    def _exchange(self, op, data, decode):
        proc = self._proc
        if proc is None:
            raise RuntimeError("session is closed")
        # A stalled write can also block the caller, so guard both pipe directions.
        expired = False
        try:
            self._watchdog.arm(proc, self._timeout)
            try:
                proc.stdin.write(data)
                proc.stdin.flush()
                frame = proc.stdout.readline(_MAX_FRAME + 1)
            finally:
                expired = self._watchdog.disarm()
            if expired:
                raise TimeoutError()
            return decode(frame)
        except (ValueError, RecursionError, OSError) as error:
            if not expired:
                proc.kill()
            self._dispose()
            # Only Session.transaction knows whether a commit could write.
            uncertain = op == "set"
            if expired:
                raise PavoError("timeout", f"{op} timed out.", commit_unknown=uncertain) from error
            raise PavoError("transport", f"{op} failed.", commit_unknown=uncertain) from error
        except PavoError as error:
            if error.commit_unknown:
                self._dispose()
            raise
        except BaseException:
            proc.kill()
            self._dispose()
            raise


class Session(_Child):
    """One runner, file owner and thread. Use as a context manager.

    Queries are read-only unless wrapped in transaction(read_only=False).
    Pass read_only=True to open an existing file with a read-only handle.
    max_graph_bytes limits v2 record values at file open and commit. If omitted,
    the runner applies its default limit.
    """

    def __init__(self, path: PathLike = ":memory:", *, runner: Optional[PathLike] = None,
                 create: bool = False, read_only: bool = False, timeout: float = 30.0,
                 max_graph_bytes: Optional[int] = None):
        if type(timeout) not in (float, int) or not math.isfinite(timeout) or timeout <= 0:
            raise ValueError("expected a positive finite timeout in seconds")
        if type(create) is not bool or type(read_only) is not bool:
            raise TypeError("create and read_only must be bool")
        if runner is None:
            runner = os.environ.get("PAVO_RUNNER")
        if not runner:
            raise ValueError("supply a trusted runner path or set PAVO_RUNNER")
        db = os.fspath(path)
        self._file_read_only = read_only
        if read_only and (create or db == ":memory:"):
            raise ValueError("read_only requires an existing database file")
        flags: dict[str, Union[bool, int]] = {}
        if max_graph_bytes is not None:
            if type(max_graph_bytes) is not int:
                raise TypeError("max_graph_bytes must be an integer")
            # The runner (which may differ in bitness) enforces its own lower ceiling.
            if not 1 <= max_graph_bytes <= 2**32:
                raise ValueError("max_graph_bytes must be between 1 and 4294967296")
            if db == ":memory:":
                raise ValueError("max_graph_bytes requires a database file")
            flags["maxGraphBytes"] = max_graph_bytes
        if db != ":memory:":
            file = Path(db).absolute()
            if file.is_symlink():
                raise ValueError("database must not be a symlink")
            if not file.is_file() and not create:
                raise FileNotFoundError(file)
            if create and file.exists():
                raise FileExistsError(file)
            db = str(file)
            if not create:
                flags["existing"] = True
            if read_only:
                flags["readOnly"] = True
        self._seq = 0
        self._in_tx = False
        self._failed = False
        self._launch([str(Path(runner).absolute())], timeout)
        try:
            self._rpc("open", path=db, **flags)
        except BaseException:
            self._dispose()
            raise

    def _ready(self) -> None:
        self._check_owner()
        if self._proc is None:
            raise RuntimeError("session is closed")
        if self._failed:
            raise PavoError("transaction", "transaction failed, rollback required")

    def __enter__(self) -> Session:
        self._ready()
        return self

    def __exit__(self, kind, value, trace) -> None:
        if kind is None:
            self.close()
        else:
            self._dispose()

    def close(self) -> None:
        """Release the runner. Dropping an outstanding transaction rolls it back."""
        self._check_owner()
        if self._proc is not None:
            try:
                self._rpc("close")
            finally:
                self._dispose()

    def _rpc(self, op: str, **fields) -> dict:
        proc = self._proc
        if proc is None:
            raise RuntimeError("session is closed")
        self._seq += 1
        data = json.dumps(dict(fields, id=self._seq, op=op), ensure_ascii=False,
                          separators=(",", ":"), allow_nan=False).encode("utf-8") + b"\n"
        if len(data) > _MAX_REQUEST:
            raise ValueError("request exceeds 4 MiB")
        expected = op == "begin" or (self._in_tx and op not in ("close", "commit", "rollback"))
        return self._exchange(op, data, lambda frame: _decode(frame, self._seq, expected))

    @contextmanager
    def transaction(self, *, read_only: bool = True) -> Iterator[Session]:
        """A pinned snapshot or a single writer. Exceptions roll back all writes."""
        self._ready()
        if type(read_only) is not bool:
            raise TypeError("read_only must be bool")
        if self._in_tx:
            raise PavoError("transaction", "nested transactions are not supported")
        if self._file_read_only and not read_only:
            raise PavoError("transaction", "read-only database file")
        self._rpc("begin", readOnly=read_only)
        self._in_tx = True
        try:
            yield self
            self._ready()
        except BaseException:
            if self._proc is not None:
                try:
                    self._rpc("rollback")
                except Exception:
                    self._dispose()
            raise
        else:
            try:
                self._rpc("commit")
            except PavoError as error:
                self._dispose()
                # A storage error or missing acknowledgment cannot prove a
                # write was rolled back. Read-only commits never persist data.
                uncertain = error.stage in ("storage", "transport", "timeout")
                if not read_only and uncertain and not error.commit_unknown:
                    raise PavoError(error.stage, error.message, commit_unknown=True) from error
                raise
            except BaseException:
                self._dispose()
                raise
        finally:
            self._in_tx = self._failed = False

    def prepare(self, query: str) -> Prepared:
        self._ready()
        try:
            if not isinstance(query, str):
                raise TypeError("expected a Cypher string")
            handle = self._rpc("prepare", query=query).get("handle")
            if type(handle) is not int or handle <= 0:
                self._dispose()
                raise PavoError("transport", "invalid prepared handle")
            return Prepared(self, handle)
        except BaseException:
            self._failed = self._in_tx
            raise

    def query(self, query: Union[str, Prepared], params: Options = None, *,
              page_size: int = 256) -> Result:
        """Execute Cypher or a prepared statement and collect all transport pages."""
        self._ready()
        if not self._in_tx:
            with self.transaction():
                return self.query(query, params, page_size=page_size)
        try:
            if type(page_size) is not int or not 1 <= page_size <= 2**31 - 1:
                raise ValueError("page_size must be a positive 32-bit integer")
            if isinstance(query, str):
                fields = {"query": query}
            elif isinstance(query, Prepared) and query._session is self:
                fields = {"handle": query._handle}
            else:
                raise TypeError("expected Cypher or a statement from this session")
            reply = self._rpc("execute", params=_params(params), pageSize=page_size, **fields)
            result = Result(reply["columns"], reply["rows"])
            while reply["more"]:
                reply = self._rpc("fetch")
                if reply["columns"] != result.columns:
                    self._dispose()
                    raise PavoError("transport", "result schema changed during fetch")
                result.rows.extend(reply["rows"])
            return result
        except BaseException:
            self._failed = True
            raise

    def call(self, name: str, options: Options = None, *, page_size: int = 256) -> Result:
        """Call a namespaced read procedure, binding all user data as parameters."""
        self._ready()
        try:
            if not isinstance(name, str) or not _PROCEDURE.fullmatch(name):
                raise ValueError("expected a procedure name such as algo.pagerank")
            if options is None:
                return self.query(f"CALL {name}() RETURN *", page_size=page_size)
            return self.query(f"CALL {name}($options) RETURN *", {"options": _params(options)},
                              page_size=page_size)
        except BaseException:
            self._failed = self._in_tx
            raise


def _count(value: Any) -> bool:
    return type(value) is int and 0 <= value < 2**64


def _series_shape(path: Path) -> list[tuple[int, int, int]]:
    # A valid prefix is not a complete series. Keep the expected sequence and
    # row bounds, releasing the input objects before starting the CLI.
    with path.open("rb") as stream:
        raw = stream.read(_MAX_REQUEST + 1)
    if len(raw) > _MAX_REQUEST:
        raise ValueError("series input exceeds 4 MiB")
    try:
        doc = _load_frame(raw)
    except (ValueError, RecursionError) as exc:
        raise ValueError("invalid JSON import series") from exc
    if (not isinstance(doc, dict) or doc.keys() != {"batches"}
            or not isinstance(doc["batches"], list) or not 1 <= len(doc["batches"]) <= 64):
        raise ValueError("expected 1..64 batches")
    shape = []
    total = 0
    for item in doc["batches"]:
        if (not isinstance(item, dict) or item.keys() != {"sequence", "nodes", "edges"}
                or not _count(item["sequence"]) or not isinstance(item["nodes"], list)
                or not isinstance(item["edges"], list)):
            raise ValueError("invalid import batch")
        nodes, edges = len(item["nodes"]), len(item["edges"])
        total += nodes + edges
        if nodes + edges > 4096 or total > 65536:
            raise ValueError("too many import rows")
        shape.append((item["sequence"], nodes, edges))
    return shape


def _series_report(raw: bytes, shape: list[tuple[int, int, int]], rejected: bool) -> dict:
    if (len(raw) > 16 * 1024 * 1024 or not raw.endswith(b"\n") or raw.count(b"\n") != 1
            or raw.find(b"\r", 0, -2) >= 0):
        raise ValueError("expected one complete series report")
    doc = _load_frame(raw)
    if (not isinstance(doc, dict) or doc.keys() != {"position", "projectedPosition", "batches"}
            or not _count(doc["position"]) or not _count(doc["projectedPosition"])
            or not isinstance(doc["batches"], list) or len(doc["batches"]) != len(shape)):
        raise ValueError("invalid series envelope")
    cursor = doc["position"]
    failed = False
    counts = ("inserted", "updated", "unchanged")
    numbers = (*counts, "position", "projectedPosition", "sequence")
    for row, (seq, nodes, edges) in zip(doc["batches"], shape):
        if (not isinstance(row, dict) or row.keys() != {*numbers, "status", "rejections"}
                or not all(_count(row[k]) for k in numbers) or row["position"] != doc["position"]
                or row["sequence"] != seq or not isinstance(row["rejections"], list)):
            raise ValueError("inconsistent batch fields")
        status, errors = row["status"], row["rejections"]
        changed = sum(row[k] for k in counts)
        if status == "ready":
            if seq != cursor + 1 or not changed or changed != nodes + edges or errors:
                raise ValueError("invalid ready batch")
            cursor = seq
        elif status == "duplicate":
            if not 1 <= seq <= cursor or nodes + edges == 0 or changed or errors:
                raise ValueError("invalid duplicate batch")
        elif status == "rejected" and 1 <= len(errors) <= max(1, nodes + edges) and not changed:
            failed = True
            previous = 0
            for err in errors:
                if (not isinstance(err, dict) or err.keys() != {"group", "row", "stage", "message"}
                        or err["stage"] not in ("import", "constraint", "bind")
                        or not isinstance(err["message"], str) or not err["message"].encode("utf-8")):
                    raise ValueError("invalid rejection")
                group, index = err["group"], err["row"]
                if group == "batch" and index is None and len(errors) == 1:
                    break
                if (seq != cursor + 1 or group not in ("node", "edge") or not _count(index)
                        or not 1 <= index <= (nodes if group == "node" else edges)):
                    raise ValueError("invalid rejection position")
                offset = index if group == "node" else nodes + index
                if offset <= previous:
                    raise ValueError("out-of-order rejection")
                previous = offset
        else:
            raise ValueError("invalid batch status")
        if row["projectedPosition"] != cursor:
            raise ValueError("inconsistent projected position")
    if cursor != doc["projectedPosition"] or failed != rejected:
        raise ValueError("incomplete or contradictory series result")
    return doc


def preview_import_series(database: PathLike, source: str, input_file: PathLike, *,
                          cli: Optional[PathLike] = None, timeout: float = 120,
                          max_graph_bytes: Optional[int] = None, max_open_records: Optional[int] = None,
                          query_steps: Optional[int] = None, query_bytes: Optional[int] = None) -> dict:
    """Read-only cumulative preview. Rejected batches remain in a complete report."""
    if cli is None:
        cli = os.environ.get("PAVO_CLI")
    if not cli:
        raise ValueError("supply a trusted CLI path or set PAVO_CLI")
    if type(timeout) not in (int, float) or not 0 < timeout <= (2**31 - 1) / 1000:
        raise ValueError("expected a positive finite timeout in seconds")
    if (not isinstance(source, str) or not source.strip() or source.startswith("--")
            or len(source.encode("utf-8")) > 1024 or re.search(r"[\x00-\x1f\x7f-\x9f]", source)):
        raise ValueError("invalid import source")
    if any(os.fspath(p) == ":memory:" for p in (database, input_file, cli)):
        raise ValueError("expected file paths on disk")
    db, path = Path(database).absolute(), Path(input_file).absolute()
    for file in (db, path):
        if file.is_symlink():
            raise ValueError("expected a regular file, not a symlink")
        if not file.is_file():
            raise FileNotFoundError(file)
    args = [str(Path(cli).absolute()), "--import-series-preview", str(db),
            "--source", source, "--input", str(path)]
    for flag, value, low, high in (
        ("--max-graph-bytes", max_graph_bytes, 1, 2**32),
        ("--max-open-records", max_open_records, 0, 2**64 - 1),
        ("--query-steps", query_steps, 1, 2**64 - 1),
        ("--query-bytes", query_bytes, 1, 2**64 - 1),
    ):
        if value is not None:
            if type(value) is not int:
                raise TypeError(f"{flag} must be an integer")
            if not low <= value <= high:
                raise ValueError(f"invalid {flag}")
            args.extend([flag, str(value)])
    shape = _series_shape(path)
    try:
        result = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired as exc:
        raise PavoError("timeout", "import preview timed out") from exc
    try:
        error = result.stderr.decode("utf-8")
        rejected = result.returncode == 1 and error in (
            "pavo: batch rejected", "pavo: batch rejected\n", "pavo: batch rejected\r\n")
        if result.returncode == 1 and not result.stdout and not rejected:
            match = re.fullmatch(r"pavo: (?:(budget|storage|import|constraint|bind): )?([^\r\n]+)(?:\r?\n)?", error)
            if match:
                raise PavoError(match[1] or "import", match[2])
        if not rejected and (result.returncode != 0 or error):
            raise ValueError("unexpected import preview exit")
        return _series_report(result.stdout, shape, rejected)
    except (ValueError, RecursionError) as exc:
        raise PavoError("transport", str(exc)) from exc


def _audit(info: dict, opening: dict) -> None:
    audit = info.get("openAudit")
    paths = ("denseEdges", "packedEdges", "wideEdges", "directEdges")
    times = ("nodePassNs", "edgePassNs", "finishNs")
    fields = ("nodes", "edges", "primaryKeys", "propertyKeys", "outgoingKeys", "incomingKeys",
              "endpointChecks", "endpointHits", "auditNs", "openNs", *paths, *times)
    indexes = info.get("propertyIndexes")
    if (not isinstance(audit, dict) or not all(_count(audit.get(k)) for k in fields)
            or not all(_count(info.get(k)) for k in ("nodes", "edges", "audits"))
            or info["audits"] != 1 or not isinstance(indexes, list)
            or not all(isinstance(i, dict) and _count(i.get("nonNull")) for i in indexes)
            or not info["nodes"] == audit["nodes"] == audit["primaryKeys"]
            or not info["edges"] == audit["edges"] == audit["outgoingKeys"] == audit["incomingKeys"]
            or sum(audit[k] for k in paths) != audit["edges"]
            or sum(i["nonNull"] for i in indexes) != audit["propertyKeys"]
            or not audit["edges"] <= audit["endpointChecks"] <= 2 * audit["edges"]
            or audit["endpointHits"] > audit["endpointChecks"]
            or not sum(audit[k] for k in times) <= audit["auditNs"] <= audit["openNs"]):
        raise ValueError("inconsistent disk audit")
    # Subsequent info replies describe this same open, even after a write.
    # Save just the counters so callers can freely edit their returned frame.
    if not opening:
        opening.update((k, audit[k]) for k in fields)
    elif any(opening[k] != audit[k] for k in fields):
        raise ValueError("disk opening audit changed")


def _statement_cache(info: dict, previous: dict) -> None:
    stats = info.get("statementCache")
    limits = ("maxEntries", "maxBytes")
    totals = ("hits", "misses", "evictions", "skipped")
    fields = ("entries", "bytes", *limits, *totals)
    if (not isinstance(stats, dict)
            or not all(_count(stats.get(k)) and stats[k] < 2**53 for k in fields)
            or not stats["maxEntries"] or not stats["maxBytes"]
            or stats["entries"] > stats["maxEntries"] or stats["bytes"] > stats["maxBytes"]
            or bool(stats["entries"]) != bool(stats["bytes"])
            or stats["entries"] + stats["evictions"] + stats["skipped"] > stats["misses"]):
        raise ValueError("inconsistent statement cache")
    # Opening a new child always starts with info, before the first read.
    if not previous:
        if any(stats[k] for k in totals):
            raise ValueError("statement cache was not empty at open")
    elif (any(stats[k] != previous[k] for k in limits)
          or any(stats[k] < previous[k] for k in totals)):
        raise ValueError("statement cache limits changed or counters decreased")
    previous.update((k, stats[k]) for k in (*limits, *totals))


def _check_operator(step: dict, first: bool) -> None:
    counters = ("calls", "actualReads", "nodeRecords", "edgeRecords")
    access = ("Empty", "NodeScan", "PrimaryKeySeek", "PrimaryKeyScan",
              "PropertySeek", "AdjacencySeek", "EdgeScan")
    if (not isinstance(step, dict) or not isinstance(step.get("operator"), str)
            or not step["operator"] or not isinstance(step.get("detail"), str)
            or "estimatedReads" not in step
            or (step["estimatedReads"] is not None and not _count(step["estimatedReads"]))):
        raise ValueError("invalid disk operator")
    if step["operator"] in access:
        if not all(_count(step.get(k)) for k in counters):
            raise ValueError("missing disk read counters")
    elif first or any(k not in step or step[k] is not None for k in counters):
        raise ValueError("unexpected disk read counters")


@dataclass
class _Trace:
    """Count what was actually received, before yielding mutable pages."""
    timing: bool
    page_size: int
    steps: Optional[int]
    byte_limit: Optional[int]
    rows: int = 0
    batches: int = 0
    report: Options = None
    revision: Optional[int] = None

    def finish(self, frame: dict) -> None:
        p = frame.get("profile")
        done = frame["type"] == "done"
        if (not isinstance(p, dict) or p.get("complete") is not done
                or not all(_count(p.get(k)) for k in ("steps", "bytes", "matchedRows", "rows", "batches"))
                or not isinstance(p.get("operators"), list) or (p["batches"] and not p["operators"])
                or (_count(self.steps) and p["steps"] > self.steps)
                or (_count(self.byte_limit) and p["bytes"] > self.byte_limit)
                or "timing" not in p):
            raise ValueError("invalid disk profile")
        # An oversized frame can charge one attempted callback before serialization fails.
        rejected = (not done and frame["code"] == "budget" and p["batches"] == self.batches + 1
                    and self.rows <= p["rows"] <= self.rows + self.page_size)
        if not rejected and (p["rows"] != self.rows or p["batches"] != self.batches):
            raise ValueError("profile disagrees with received batches")
        for i, step in enumerate(p["operators"]):
            _check_operator(step, i == 0)
        t = p["timing"]
        if self.timing:
            if (not isinstance(t, dict) or not _count(t.get("consumerNs")) or not _count(t.get("elapsedNs"))
                    or t["consumerNs"] > t["elapsedNs"] or "firstRowNs" not in t or "lastRowNs" not in t):
                raise ValueError("invalid disk timing")
            first, last = t["firstRowNs"], t["lastRowNs"]
            # A failed read may have produced rows without delivering its pending batch.
            if first is None and last is None:
                if p["rows"]:
                    raise ValueError("missing row timing")
            elif (not _count(first) or not _count(last) or not first <= last <= t["elapsedNs"]
                  or (done and p["rows"] == 0)):
                raise ValueError("inconsistent row timing")
        elif t is not None:
            raise ValueError("unexpected disk timing")
        self.report = p
        self.revision = frame["revision"] if done else None


def _disk_frame(raw: bytes, op: str, revision: Optional[int], updates: int,
                trace: Optional[_Trace] = None, opening: Options = None, cache: Options = None,
                pinned_revision: Optional[int] = None) -> dict:
    if not raw.endswith(b"\n") or len(raw) > _DISK_RESPONSE_LINE:
        raise ValueError("invalid disk frame")
    frame = _load_frame(raw)
    if not isinstance(frame, dict):
        raise ValueError("invalid disk response")
    kind = frame.get("type")
    # An ambiguous terminal must never publish a profile or confirm a write.
    # The disk session uses type, not the standalone CLI's complete flag.
    if ("complete" in frame or "error" in frame
            or (kind != "error" and ("code" in frame or "message" in frame))
            or (kind != "batch" and ("columns" in frame or "rows" in frame))
            or (kind != "done" and "revision" in frame)
            or ((kind != "done" or op != "set") and ("changed" in frame or "encodedBytes" in frame))):
        raise ValueError("conflicting disk response fields")
    if "profile" in frame and (trace is None or kind == "batch"):
        raise ValueError("unexpected disk profile")
    if "openAudit" in frame and (opening is None or kind != "done"):
        raise ValueError("unexpected disk audit")
    if "statementCache" in frame and (cache is None or kind != "done"):
        raise ValueError("unexpected statement cache")
    if op == "cancel" and (kind != "error" or frame.get("code") != "cancelled"):
        raise ValueError("invalid cancellation reply")
    storage_write = op == "set" and kind == "error" and frame.get("code") == "storage"
    if "commitUnknown" in frame and (not storage_write or type(frame["commitUnknown"]) is not bool):
        raise ValueError("invalid disk commit status")
    if kind == "error" and isinstance(frame.get("code"), str) and isinstance(frame.get("message"), str):
        # Old disk peers did not distinguish a rejected write from a failed refresh.
        unknown = storage_write and frame.get("commitUnknown", True)
        # A malformed or unsupported request can fail before profile dispatch.
        if trace and ("profile" in frame or trace.batches or frame["code"] != "protocol"):
            trace.finish(frame)
        raise PavoError(frame["code"], frame["message"], commit_unknown=unknown, profile=frame.get("profile"))
    if kind == "done" and _count(frame.get("revision")):
        if op == "set":
            changed, size = frame.get("changed"), frame.get("encodedBytes")
            if (revision is None or not 1 <= updates <= 4096
                    or type(changed) is not int or not 0 <= changed <= updates
                    or type(size) is not int or size < 0 or (changed == 0) != (size == 0)):
                raise ValueError("invalid disk write receipt")
            revision += int(changed != 0)
        # Even an empty read must deliver its column names before completion.
        if op in ("query", "explain", "profile") or frame["revision"] != revision:
            raise ValueError("unexpected disk completion")
        if op == "info" and "pinnedRevision" in frame:
            pinned = frame["pinnedRevision"]
            if pinned != pinned_revision or (pinned is not None and not _count(pinned)):
                raise ValueError("inconsistent pinned revision")
        if trace:
            trace.finish(frame)
        if opening is not None:
            _audit(frame, opening)
        if cache is not None:
            _statement_cache(frame, cache)
        return frame
    if kind == "batch" and op in ("query", "explain", "profile", "next"):
        columns, rows = frame.get("columns"), frame.get("rows")
        if (isinstance(columns, list) and columns and all(isinstance(c, str) for c in columns)
                and isinstance(rows, list) and (op != "next" or rows)
                and all(isinstance(r, list) and len(r) == len(columns) for r in rows)):
            if trace:
                trace.rows += len(rows)
                trace.batches += 1
            return frame
    raise ValueError("invalid disk response")


class DiskSession(_Child):
    """One trusted indexed v2 file. Reads use a single audited handle."""

    def __init__(self, path: PathLike, *, cli: PathLike, write: bool = False,
                 max_graph_bytes: Optional[int] = None, timeout: float = 120,
                 profile_open: bool = False, statement_cache: bool = False):
        db = Path(path).absolute()
        if db.is_symlink() or not db.is_file():
            raise ValueError("expected an existing regular database file")
        if type(write) is not bool or not math.isfinite(timeout) or timeout <= 0:
            raise ValueError("invalid write or timeout")
        args = [str(Path(cli).absolute()), "--disk-session", str(db)]
        if write:
            args.append("--write")
        if type(profile_open) is not bool:
            raise ValueError("invalid profile_open")
        self._opening: Options = {} if profile_open else None
        if profile_open:
            args.append("--profile-open")
        if type(statement_cache) is not bool:
            raise ValueError("invalid statement_cache")
        self._cache: Options = {} if statement_cache else None
        if statement_cache:
            args.append("--statement-cache")
        if max_graph_bytes is not None:
            if type(max_graph_bytes) is not int or not 1 <= max_graph_bytes <= 2**32:
                raise ValueError("invalid graph capacity")
            args.extend(["--max-graph-bytes", str(max_graph_bytes)])
        self._busy = False
        self._revision = 0
        self._pinned_revision = None
        self._pin_scope = False
        self._launch(args, timeout)
        try:
            self.info()
        except BaseException:
            self._dispose()
            raise

    def __enter__(self) -> DiskSession:
        self._available()
        return self

    def __exit__(self, kind, value, trace) -> None:
        if kind is None:
            self.close()
        else:
            # A caller error does not undo acknowledged writes. Give the
            # writer the same chance to finish without hiding that error.
            with suppress(BaseException):
                self.close()

    def close(self) -> None:
        """Finish an idle disk session by EOF, allowing one full request timeout."""
        self._check_owner()
        proc = self._proc
        if proc is None:
            return
        if self._busy:
            self._dispose()
            return
        # Refuse new requests and make close idempotent even during the wait.
        self._proc = None
        try:
            self._watchdog.arm(proc, self._timeout)
            try:
                proc.stdin.close()
                code = proc.wait()
            finally:
                expired = self._watchdog.disarm()
            if expired:
                raise PavoError("timeout", "disk session close timed out.")
            if code:
                raise PavoError("transport", f"disk session exited with code {code}.")
        except OSError as error:
            raise PavoError("transport", "disk session close failed.") from error
        finally:
            self._dispose()

    def _available(self):
        self._check_owner()
        if self._proc is None or self._busy:
            raise RuntimeError("session closed or already streaming")

    def _send(self, op, *, snapshot=False, trace=None, **fields):
        self._check_owner()
        _value(fields)
        line = json.dumps(dict(fields, op=op), ensure_ascii=False, separators=(",", ":")).encode() + b"\n"
        if len(line) > _DISK_REQUEST_LINE:
            raise ValueError("request exceeds 1 MiB")
        revision = self._pinned_revision if snapshot else self._revision
        updates = fields.get("updates")
        count = len(updates) if isinstance(updates, (list, tuple)) else 0
        opening = self._opening if op == "info" else None
        cache = self._cache if op == "info" else None
        return self._exchange(op, line, lambda raw: _disk_frame(
            raw, op, revision, count, trace, opening, cache, self._pinned_revision))

    def _done(self, op, **fields):
        self._available()
        if self._pin_scope and op in ("pin", "unpin"):
            raise PavoError("transaction", "snapshot managed by pinned()")
        result = self._send(op, **fields)
        self._revision = result["revision"]
        if op == "pin":
            self._pinned_revision = self._revision
        elif op == "unpin":
            self._pinned_revision = None
        return result

    def info(self):
        return self._done("info")

    def pin(self):
        return self._done("pin")

    def unpin(self):
        return self._done("unpin")

    @contextmanager
    def pinned(self) -> Iterator[int]:
        """Hold one revision for reads with pinned=True. Writes still commit individually."""
        self._available()
        if self._pinned_revision is not None:
            raise PavoError("transaction", "snapshot already pinned")
        revision = self.pin()["revision"]
        self._pin_scope = True
        completed = False
        try:
            yield revision
            completed = True
        finally:
            self._pin_scope = False
            if self._proc is None:
                if completed:
                    raise PavoError("transport", "session closed before snapshot release")
            else:
                try:
                    self.unpin()
                except BaseException:
                    # Never reuse a session with an uncertain release. Preserve
                    # the body error, or the release error on normal return.
                    with suppress(BaseException):
                        self._dispose()
                    if completed:
                        raise

    def set(self, label: str, field: str, updates: list[dict]):
        return self._done("set", label=label, field=field, updates=updates)

    @contextmanager
    def pages(self, query: str, params: Options = None, *, page_size: int = 256,
              pinned: bool = False, explain: bool = False, steps: Optional[int] = None,
              byte_limit: Optional[int] = None, timing: bool = False,
              on_profile: Optional[Callable[[dict, Optional[int]], None]] = None) -> Iterator[Iterator[Result]]:
        """A pending batch is cancelled on exit. on_profile receives (report, revision or None)."""
        self._available()
        if type(timing) is not bool or (timing and on_profile is None):
            raise ValueError("timing requires a profiled read")
        if on_profile is not None and (explain or not callable(on_profile)):
            raise ValueError("expected a profile callback without explain")
        fields = dict(query=query, params=_params(params), batchRows=page_size, pinned=pinned)
        trace = None
        if on_profile is not None:
            trace = _Trace(timing, page_size, steps, byte_limit)
            fields["timing"] = timing
        if steps is not None:
            fields["steps"] = steps
        if byte_limit is not None:
            fields["bytes"] = byte_limit

        def stream():
            op = "profile" if trace else ("explain" if explain else "query")
            frame = self._send(op, trace=trace, **fields)
            # Keep the schema and whether the batch was empty independent
            # of mutations to the lists handed to the caller.
            columns = frame["columns"].copy()
            last = False
            while frame["type"] == "batch":
                rows = frame["rows"]
                if (last or frame["columns"] != columns or (not explain and len(rows) > page_size)):
                    self._dispose()
                    raise PavoError("transport", "inconsistent disk batches")
                last = explain or not rows
                try:
                    yield Result(frame["columns"], rows)
                except BaseException:
                    if self._proc is not None:
                        try:
                            self._send("cancel", trace=trace)
                        except PavoError as error:
                            if error.stage != "cancelled":
                                raise
                    raise
                frame = self._send("next", snapshot=pinned, trace=trace)

        it = stream()
        self._busy = True
        try:
            yield it
        finally:
            try:
                it.close()
            finally:
                self._busy = False
                if trace and trace.report is not None:
                    on_profile(trace.report, trace.revision)

    def query(self, query: str, params: Options = None, **options) -> Result:
        result = Result([], [])
        with self.pages(query, params, **options) as pages:
            for page in pages:
                result.columns = page.columns
                result.rows.extend(page.rows)
        return result

    def profile(self, query: str, params: Options = None, **options) -> ProfiledResult:
        """Collect rows and measurements in one read. Add timing=True for row times."""
        measurement = None

        def capture(report, revision):
            nonlocal measurement
            measurement = (revision, report)

        result = self.query(query, params, on_profile=capture, **options)
        if measurement is None:
            self._dispose()
            raise PavoError("transport", "missing profile completion")
        revision, report = measurement
        return ProfiledResult(result.columns, result.rows, revision, report)
