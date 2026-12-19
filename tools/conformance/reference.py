"""Run one pinned native reference engine, isolated from the candidate process."""
import argparse
from decimal import Decimal
import importlib
import importlib.metadata
import json
import sys

VERSIONS = {"kuzu": "0.11.1", "ladybug": "0.21.2"}


def native_integer(value):
    """The native bindings expose INT128 sums as scale-zero Decimal."""
    if (isinstance(value, Decimal) and value.is_finite()
            and value.as_tuple().exponent == 0 and -(1 << 127) <= value < (1 << 127)):
        return int(value)
    raise TypeError("unsupported native result type or decimal scale")


def classify(op, exc):
    """Map known engine diagnostics only. Unknown failures stay execution errors."""
    if isinstance(exc, (KeyError, ValueError, TypeError)):
        return "protocol"
    if op == "open":
        return "storage"
    text = str(exc).lower()
    if "duplicate" in text or "primary key" in text or "connected edges" in text:
        return "constraint"
    if "parser exception" in text:
        return "parse"
    if "binder exception" in text or "parameter" in text:
        return "bind"
    return "execute"


class Driver:
    def __init__(self, name):
        self.name = name
        self.package = importlib.metadata.version(name)
        if self.package != VERSIONS[name]:
            raise ImportError(f"require {name}=={VERSIONS[name]}, found {self.package}")
        self.api = importlib.import_module(name)
        self.version = str(self.api.Database.get_version())
        if self.version.lstrip("v") != self.package:
            raise ImportError(f"native engine mismatch: {self.version}")
        self.db = self.conn = self.cursor = None
        self.page_size = None

    def discard(self):
        if self.cursor is not None:
            self.cursor.close()
            self.cursor = None

    def close(self):
        self.discard()
        if self.conn is not None:
            self.conn.close()
            self.conn = None
        if self.db is not None:
            self.db.close()
            self.db = None

    def page(self):
        result = self.cursor
        if result is None:
            raise ValueError("no pending result")
        columns = result.get_column_names()
        rows = []
        while (not self.page_size or len(rows) < self.page_size) and result.has_next():
            rows.append(result.get_next())
        more = result.has_next()
        if not more:
            self.discard()
        return dict(columns=columns, rows=rows, more=more)

    def request(self, msg):
        op = msg["op"]
        if op == "open":
            self.close()
            self.db = self.api.Database(msg["path"], read_only=msg.get("readOnly", False),
                                        buffer_pool_size=128 << 20, max_num_threads=2)
            self.conn = self.api.Connection(self.db)
            return dict(engine=self.name, version=self.version, packageVersion=self.package)
        if op == "close":
            self.close()
            return {}
        if self.conn is None:
            raise ValueError("no open database")
        if op == "fetch":
            return self.page()
        if op == "cancel" and self.cursor is not None:
            self.discard()
            return {}
        self.discard()
        if op == "execute":
            query = msg["query"]
        else:
            query = {
                "begin": "BEGIN TRANSACTION" + (" READ ONLY" if msg.get("readOnly") else ""),
                "commit": "COMMIT", "rollback": "ROLLBACK", "cancel": "ROLLBACK",
            }[op]
        self.page_size = msg.get("pageSize")
        if self.page_size is not None and (type(self.page_size) is not int or self.page_size < 1):
            raise ValueError("invalid pageSize")
        params = msg.get("params")
        result = self.conn.execute(query, params) if params else self.conn.execute(query)
        if isinstance(result, list):
            for item in result:
                item.close()
            raise ValueError("use single statements")
        self.cursor = result
        return self.page()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("engine", choices=VERSIONS)
    args = parser.parse_args()
    try:
        driver = Driver(args.engine)
    except (ImportError, OSError, AttributeError) as exc:
        print(f"reference unavailable: {exc}", file=sys.stderr)
        return 77
    try:
        for line in sys.stdin:
            req = {}
            try:
                data = json.loads(line)
                if not isinstance(data, dict):
                    raise ValueError("expected request object")
                req = data
                result = dict(id=req["id"], ok=True, columns=[], rows=[], more=False)
                result.update(driver.request(req))
                output = json.dumps(result, allow_nan=False, default=native_integer)
            except Exception as exc:
                output = json.dumps(dict(id=req.get("id"), ok=False,
                                         stage=classify(req.get("op"), exc), error=str(exc)))
            print(output, flush=True)
    finally:
        driver.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
