"""Local PavoDB snapshot viewer. No query text crosses the HTTP boundary."""
import argparse
from collections import Counter
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import subprocess
from threading import Timer


NODE_CAP, EDGE_CAP = 2000, 4000
MAX_LINE = 8 * 1024 * 1024
MAX_RESPONSE = 2 * 1024 * 1024
ASSETS = {"/": ("index.html", "text/html"), "/graph.js": ("graph.js", "text/javascript"),
          "/graph.css": ("graph.css", "text/css")}


def encode(data):
    return json.dumps(data, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode()


def exchange(runner, database, requests, *, read_only=False):
    """Bound the whole exchange and each response. Keep only complete results."""
    options = {"existing": True, "readOnly": True, "ordinaryOnly": True} if read_only else {}
    commands = [dict(op="open", path=str(database), **options), *requests, dict(op="close")]
    results = []
    with subprocess.Popen([runner], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        deadline = Timer(30, proc.kill)
        deadline.start()
        try:
            for i, request in enumerate(commands):
                proc.stdin.write(encode(dict(id=i, **request)) + b"\n")
                proc.stdin.flush()
                line = proc.stdout.readline(MAX_LINE + 1)
                if len(line) > MAX_LINE or not line.endswith(b"\n"):
                    raise ValueError("结果超过大小限制或运行器中断")
                response = json.loads(line)
                if response["id"] != i or not response["ok"]:
                    raise ValueError(f"第 {i} 次调用失败，阶段 {response.get('stage')}")
                if response.get("more"):
                    raise ValueError("快照需要完整结果，运行器返回了分页")
                results.append(response["rows"])
            proc.stdin.close()
            if proc.wait() != 0:
                raise ValueError("运行器异常退出")
        finally:
            deadline.cancel()
            if proc.poll() is None:
                proc.kill()
    return results[1:-1]


def safe_value(value):
    """Keep 64-bit integers exact when a client uses JavaScript Number."""
    if isinstance(value, int) and abs(value) >= 2 ** 53:
        return {"$int64": str(value)}
    if isinstance(value, dict):
        return {k: safe_value(v) for k, v in value.items()}
    if isinstance(value, list):
        return [safe_value(v) for v in value]
    return value


def identity(prefix, number):
    if type(number) is not int or number < 0:
        raise ValueError("无效图身份")
    return prefix + str(number)


def element(row, edge=False):
    data = dict(row)
    label = data.pop("_label")
    identifier = identity("r:" if edge else "n:", data.pop("_id"))
    if edge:
        return dict(id=identifier, label=label, source=identity("n:", data.pop("_src")),
                    target=identity("n:", data.pop("_dst")), properties=safe_value(data))
    if "_labels" in data:
        raise ValueError("属性与浏览器保留字段 _labels 冲突")
    return dict(id=identifier, properties={"_labels": [label], **safe_value(data)})


class Snapshot:
    def __init__(self, runner, database):
        if not Path(database).is_file():
            raise ValueError("仅支持已有的数据库文件")
        _, catalog, nodes, edges, _ = exchange(runner, database, [
            dict(op="begin", readOnly=True),
            dict(op="execute", query="CALL show_tables() RETURN *"),
            dict(op="execute", query=f"MATCH (n) RETURN n LIMIT {NODE_CAP+1}"),
            dict(op="execute", query=f"MATCH (a)-[r]->(b) RETURN r LIMIT {EDGE_CAP+1}"),
            dict(op="rollback"),
        ], read_only=True)
        if len(nodes) > NODE_CAP or len(edges) > EDGE_CAP:
            raise ValueError("超出本地浏览器的快照规模")
        self.nodes, self.edges = {}, {}
        labels, types = Counter(), Counter()
        for _, name, kind, *_ in catalog:
            (labels if kind == "NODE" else types)[name] = 0
        for (item,) in nodes:
            node = element(item)
            self.nodes[node["id"]] = node
            labels[item["_label"]] += 1
        for (item,) in edges:
            edge = element(item, edge=True)
            if edge["source"] not in self.nodes or edge["target"] not in self.nodes:
                raise ValueError("关系端点缺失")
            self.edges[edge["id"]] = edge
            types[edge["label"]] += 1
        if len(nodes) != len(self.nodes) or len(edges) != len(self.edges):
            raise ValueError("重复图身份")
        self.stats = dict(total_nodes=len(nodes), total_edges=len(edges), truncated=False,
                          labels=[dict(name=k, count=v) for k, v in labels.items()],
                          rel_types=[dict(name=k, count=v) for k, v in types.items()])

    def browse(self, request):
        if not isinstance(request, dict):
            raise ValueError
        template = request.get("template")
        allowed = {"nodes": "label", "relationships": "type", "neighbors": "ids",
                   "search": "text", "stats": None}
        if not isinstance(template, str) or template not in allowed:
            raise PermissionError
        key = allowed[template]
        if request.keys() - {"template", key}:
            raise PermissionError
        value = request.get(key)
        if template == "neighbors":
            if not isinstance(value, list) or not 1 <= len(value) <= 25 or not all(
                isinstance(k, str) and k in self.nodes for k in value
            ):
                raise ValueError
        elif key in request and (not isinstance(value, str) or not 1 <= len(value) <= 128):
            raise ValueError
        if template == "stats":
            rows = [[e["name"], e["count"]] for e in self.stats["labels"]]
            return dict(nodes=[], edges=[], columns=["label", "count"], rows=rows, truncated=False)
        if template in ("nodes", "search"):
            items = self.nodes.values()
            if template == "search":
                if not value or not value.strip():
                    raise ValueError
                term = value.strip().casefold()
                items = (n for n in items if any(
                    term in str(n["properties"].get(prop, "")).casefold()
                    for prop in ("name", "code", "id")))
            elif value:
                items = (n for n in items if value in n["properties"]["_labels"])
            rows = [[n] for n in items]
            return dict(nodes=[n for n, in rows[:25]], edges=[], columns=["n"], rows=rows[:25],
                        truncated=len(rows) > 25)
        selected, rows, edges = {}, [], []
        for edge in self.edges.values():
            a, b = edge["source"], edge["target"]
            if template == "neighbors":
                if a not in value and b not in value:
                    continue
            elif value and edge["label"] != value:
                continue
            selected[a], selected[b] = self.nodes[a], self.nodes[b]
            rows.append([selected[a], edge, selected[b]])
            edges.append(edge)
            if len(rows) == 51:
                break
        if len(rows) > 50:
            selected = {n["id"]: n for a, _, b in rows[:50] for n in (a, b)}
        return dict(nodes=list(selected.values()), edges=edges[:50], columns=["a", "r", "b"],
                    rows=rows[:50], truncated=len(rows) > 50)


def serve(snapshot, port=0):
    class Handler(BaseHTTPRequestHandler):
        timeout = 5

        def log_message(self, *args):
            pass  # Never record user input or database contents.

        def reply(self, status, body, mime="application/json"):
            body = body if isinstance(body, bytes) else encode(body)
            self.send_response(status)
            self.send_header("Content-Type", mime + "; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Cross-Origin-Resource-Policy", "same-origin")
            self.send_header("Content-Security-Policy",
                             "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def post_body(self):
            lengths = self.headers.get_all("Content-Length", [])
            if len(lengths) != 1 or self.headers.get("Transfer-Encoding") is not None:
                return None
            raw = lengths[0].strip(" \t")
            if not raw.isascii() or not raw.isdecimal():
                return None
            digits = raw.lstrip("0")
            if not digits or len(digits) > 4 or int(digits) > 8192:
                return None
            length = int(digits)
            data = self.rfile.read(length)
            return data if len(data) == length else None

        def reject(self, status, message):
            self.reply(status, {"error": message})
            if self.command == "POST":
                # Closing with unread data can reset a Windows loopback connection.
                # Discard only a bounded, unambiguous body. Never parse a refused request.
                self.post_body()

        def dispatch(self):
            host = f"127.0.0.1:{self.server.server_port}"
            if (self.headers.get_all("Host") != [host] or
                    self.headers.get_all("Origin", ["http://" + host]) != ["http://" + host]):
                return self.reject(403, "仅允许同源访问")
            if self.command == "GET" and self.path == "/health":
                return self.reply(200, {"ok": True})
            if snapshot is None:
                return self.reject(404, "界面关闭")
            if self.command == "GET":
                if self.path in ASSETS:
                    file, mime = ASSETS[self.path]
                    return self.reply(200, Path(__file__).with_name(file).read_bytes(), mime)
                if self.path == "/api/config":
                    return self.reply(200, dict(mode="viewer", database="default", engine="pavodb",
                                                dialect="pavodb", apiVersion=1,
                                                capabilities=["snapshot", "browse"]))
                return self.reply(404, {"error": "未知路径"})
            try:
                body = self.post_body()
                if body is None or self.headers.get_content_type() != "application/json":
                    raise ValueError
                payload = json.loads(body.decode())
                if self.path == "/api/connect_db" and payload == {}:
                    result = dict(read_only=True, auto_created=False)
                elif self.path == "/api/get_schema_stats" and payload in ({}, {"dbType": "pavodb"}):
                    result = snapshot.stats
                elif (self.path == "/api/execute_cypher" and isinstance(payload, dict)
                      and set(payload) == {"request"}):
                    result = snapshot.browse(payload["request"])
                else:
                    raise PermissionError
                # An endpoint with a large property can occur in every row.
                # Enforce the response budget before materializing those copies.
                data = bytearray()
                encoder = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))
                for chunk in encoder.iterencode(result):
                    part = chunk.encode()
                    if len(data) + len(part) > MAX_RESPONSE:
                        return self.reply(413, {"error": "结果过大，请缩小范围"})
                    data.extend(part)
                return self.reply(200, bytes(data))
            except PermissionError:
                return self.reply(403, {"error": "仅允许预设的只读模板"})
            except (ValueError, RecursionError):
                return self.reply(400, {"error": "参数无效"})

        do_GET = do_POST = dispatch

    return HTTPServer(("127.0.0.1", port), Handler)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--ui", choices=["off", "viewer"], default="off")
    cli.add_argument("--port", type=int, default=0)
    cli.add_argument("--runner")
    cli.add_argument("--database", type=Path)
    args = cli.parse_args()
    if args.ui == "viewer" and not (args.runner and args.database):
        cli.error("viewer 需要 --runner 和 --database")
    snapshot = Snapshot(args.runner, args.database) if args.ui == "viewer" else None
    with serve(snapshot, args.port) as server:
        print(f"{args.ui} http://127.0.0.1:{server.server_port}/", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
