"""Verify the exact published Windows candidate against an original local MP4."""
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import pathlib
import subprocess
import sys
import tempfile
import threading

ROOT = pathlib.Path(__file__).resolve().parents[1]
BIN = pathlib.Path(sys.argv[1]).resolve()
EXPECTED = "c98e2255403ba6abc925ece606f0edc4a97c671728f5df72a9edcd07af7d8384"
assert hashlib.sha256(BIN.read_bytes()).hexdigest() == EXPECTED, "EXE mismatch"
source = (ROOT / "fixtures" / "silent.mp4").read_bytes()
requests = []

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_HEAD(self):
        requests.append(("HEAD", self.path))
        self.answer(False)
    def do_GET(self):
        requests.append(("GET", self.path))
        self.answer(True)
    def answer(self, body):
        assert self.path == "/asset/720p"
        assert not self.headers.get("Range")
        self.send_response(200)
        self.send_header("Content-Type", "video/mp4")
        self.send_header("Content-Length", str(len(source)))
        self.end_headers()
        if body:
            self.wfile.write(source)

server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
try:
    with tempfile.TemporaryDirectory() as tmp:
        result = subprocess.run(
            [str(BIN), "--local-test", "--kinescope"],
            input=f"http://127.0.0.1:{server.server_port}/asset/\ny\n\n{tmp}\nq\n",
            text=True, capture_output=True, timeout=45,
        )
        print(result.stdout)
        print(result.stderr, file=sys.stderr)
        assert result.returncode == 0
        assert "[OK] DOWNLOAD COMPLETE" in result.stdout
        assert requests == [("HEAD", "/asset/720p"), ("GET", "/asset/720p")], requests
        outputs = list(pathlib.Path(tmp).iterdir())
        assert len(outputs) == 1
        assert outputs[0].read_bytes() == source
        print("PASS: exact RC2 EXE, first user attempt, full local MP4, exact bytes and SHA-256")
        print("MP4 SHA-256:", hashlib.sha256(source).hexdigest())
        print("Scope: Windows hosted runner, loopback only; not a live Kinescope test.")
finally:
    server.shutdown()
    server.server_close()
