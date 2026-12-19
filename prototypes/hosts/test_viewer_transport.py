"""Check HTTP framing without depending on when a client receives a TCP reset."""
import io
import unittest

from viewer import serve


class Stream:
    def __init__(self, request):
        self.input = io.BytesIO(request)
        self.output = bytearray()

    def settimeout(self, seconds):
        pass

    def makefile(self, *args):
        return self.input

    def sendall(self, data):
        self.output.extend(data)


class ViewerPost(unittest.TestCase):
    def request(self, status, body, *, snapshot=None, headers="", framing=None, consumed=None):
        with serve(snapshot) as server:
            if framing is None:
                framing = f"Content-Length: {len(body)}\r\n"
            head = (f"POST /api/execute_cypher HTTP/1.1\r\nHost: 127.0.0.1:{server.server_port}\r\n"
                    f"Content-Type: application/json\r\n{headers}{framing}\r\n").encode()
            stream = Stream(head + body)
            handler = server.RequestHandlerClass

            class Observe(handler):
                def finish(self):
                    stream.consumed = self.rfile.tell() - len(head)
                    super().finish()

            Observe(stream, ("127.0.0.1", 0), server)
            self.assertEqual(stream.output.split(b" ", 2)[1], str(status).encode())
            self.assertEqual(stream.consumed, len(body) if consumed is None else consumed)

    def test_off_and_forbidden_drain_framed_bytes_without_decoding(self):
        for body in (b'{"request":{"template":"stats"}}', b"\xff" * 8192):
            self.request(404, body)
            self.request(403, body, snapshot=object(), headers="Origin: https://example.org\r\n")
        self.request(404, b"{}extra", framing="Content-Length: 2\r\n", consumed=2)

    def test_unbounded_or_ambiguous_input_is_never_drained(self):
        for framing in ("", "Content-Length: 8193\r\n", "Content-Length: -2\r\n",
                        "Content-Length: 2\r\nContent-Length: 3\r\n",
                        "Content-Length: 2\r\nTransfer-Encoding: chunked\r\n"):
            with self.subTest(framing=framing):
                self.request(404, b"{}", framing=framing, consumed=0)
                self.request(400, b"{}", snapshot=object(), framing=framing, consumed=0)

    def test_truncated_json_is_not_executed(self):
        self.request(400, b"{}", snapshot=object(), framing="Content-Length: 3\r\n")


if __name__ == "__main__":
    unittest.main()
