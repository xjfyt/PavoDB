"""Independent regression for early HTTP replies. Use only a local test binary."""
from http.client import HTTPConnection
import json
from pathlib import Path
import secrets
import sys
import tempfile
import time

from smoke import listening


def check_split_rejection(addr):
    # A normal client can send the request body in a later TCP segment. The
    # early response must survive this last write even if no more HTTP work
    # can be accepted on this connection.
    for delay in (0, 0.001, 0.003, 0.01):
        conn = HTTPConnection(*addr, timeout=5)
        try:
            conn.putrequest("POST", "/v1/query")
            conn.putheader("Origin", "https://example.org")
            conn.putheader("Content-Length", "2")
            conn.endheaders()
            time.sleep(delay)
            conn.send(b"{}")
            response = conn.getresponse()
            assert response.status == 403
            assert json.loads(response.read())["stage"] == "forbidden"
        finally:
            conn.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        read, write = root / "read", root / "write"
        for token in (read, write):
            token.write_text(secrets.token_hex(32))
        with listening([str(Path(sys.argv[1]).resolve()), "--database", root / "graph.pavo",
                        "--create", "--listen", "127.0.0.1:0", "--read-token-file", read,
                        "--write-token-file", write]) as addr:
            for _ in range(10):
                check_split_rejection(addr)
