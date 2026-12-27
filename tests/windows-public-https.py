"""Verify direct public HTTPS transport with two author-created silent assets.
These author-created originals are served by jsDelivr from the public repo.
GitHub raw returns generic octet-stream; the CDN supplies the actual MP4 MIME.
These are not Kinescope tests.
"""
import hashlib
import pathlib
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
BIN = pathlib.Path(sys.argv[1]).resolve()
assert hashlib.sha256(BIN.read_bytes()).hexdigest() == "c98e2255403ba6abc925ece606f0edc4a97c671728f5df72a9edcd07af7d8384"
BASE = "https://cdn.jsdelivr.net/gh/byteKayze/KADR@4b9f24f682f07a4e105335f9b0203ae0b55aea4f/fixtures/"
PINS = {
    "silent.mp4": "f11bd0cd5753844f98888f9044be6d34c46d608c6cf30ddc809c889c0acd4256",
    "silent-last.mp4": "17ffc9b8d20afa43950f12025d2c158395a4c88e38c229afb30bb38036a96be2",
}
for name, sha in PINS.items():
    expected = (ROOT / "fixtures" / name).read_bytes()
    assert hashlib.sha256(expected).hexdigest() == sha
    with tempfile.TemporaryDirectory() as tmp:
        result = subprocess.run(
            [str(BIN)],
            input=f"{BASE}{name}\ny\n\n{tmp}\nq\n",
            text=True, capture_output=True, timeout=60,
        )
        print(result.stdout)
        print(result.stderr, file=sys.stderr)
        assert result.returncode == 0
        assert "[OK] DOWNLOAD COMPLETE" in result.stdout, name
        outputs = list(pathlib.Path(tmp).iterdir())
        assert len(outputs) == 1, outputs
        assert outputs[0].read_bytes() == expected
        print(f"PASS: public HTTPS {name}, first user attempt, {len(expected)} bytes, SHA-256 {sha}")
print("2/2 public direct HTTPS originals passed on Windows. Not Kinescope.")
