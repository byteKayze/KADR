#!/usr/bin/env python3
"""Independent KADR console gate; no external media and no packages."""
import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time

from conpty import ConPTY, probe

class Failure(AssertionError):
    pass

KEYS = {
    "up": b"\x1b[A", "down": b"\x1b[B", "right": b"\x1b[C", "left": b"\x1b[D",
    "app_up": b"\x1bOA", "app_down": b"\x1bOB", "tab": b"\t", "shift_tab": b"\x1b[Z",
    "enter": b"\r", "esc": b"\x1b", "ctrl_c": b"\x03", "backspace": b"\x7f",
}
VT = re.compile(rb"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|.)")
MODE = re.compile(rb"\x1b\[\?([0-9;]+)([hl])")
MOUSE_MODES = {1000, 1002, 1003}

def private_modes(stream):
    active = set()
    for params, toggle in MODE.findall(stream):
        modes = {int(p) for p in params.split(b";") if p}
        if toggle == b"h":
            active.update(modes)
        else:
            active.difference_update(modes)
    return active

def mouse_packet(x, y, kind="click"):
    if not (isinstance(x, int) and isinstance(y, int) and 1 <= x <= 400 and 1 <= y <= 240):
        raise ValueError("click uses bounded one-based screen coordinates (x,y)")
    if kind == "click":
        return f"\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m".encode("ascii")
    code = {"mouse_down":(0,"M"),"mouse_up":(0,"m"),"mouse_move":(32,"M")}[kind]
    return f"\x1b[<{code[0]};{x};{y}{code[1]}".encode("ascii")

def expect(condition, message):
    if not condition:
        raise Failure(message)

def check_files(dest, body, count):
    exits = sorted(dest.rglob("*"))
    expect(len(exits) == count, f"expected {count} saved file(s), found {len(exits)}: {[p.name for p in exits]}")
    for path in exits:
        expect(not path.is_symlink() and path.is_file() and path.suffix.lower() == ".mp4",
               f"unexpected file or lingering partial: {path.name}")
        expect(path.read_bytes() == body, f"download bytes differ: {path.name}")
    return [{"name": p.name, "bytes": len(body), "sha256": hashlib.sha256(body).hexdigest()} for p in exits]

def size(value):
    if not (isinstance(value,list) and len(value)==2 and all(type(x) is int for x in value)
            and 1 <= value[0] <= 400 and 1 <= value[1] <= 240):
        raise Failure("terminal dimensions must be [1..400,1..240]")
    return value

def clean(raw, errors="strict"):
    # Transcript, not an emulator: cursor-addressing can split visual labels.
    return VT.sub(b"", raw).decode("utf-8", errors=errors)

class Fixture:
    def __init__(self, data, statuses, stall, fixture_path=None):
        self.data, self.statuses, self.stall, self.fixture_path = data, statuses, stall, fixture_path
        self.requests = []
        self.lock = threading.Lock()
        self.sent_partial = threading.Event()
        self.unblock = threading.Event()
        fixture = self
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                pass
            def do_HEAD(self):
                self.answer(False)
            def do_GET(self):
                self.answer(True)
            def answer(self, body):
                with fixture.lock:
                    fixture.requests.append([self.command, self.path] +
                                            ([self.headers["Range"]] if self.headers.get("Range") else []))
                status = fixture.statuses.get(self.path, 200 if self.path == fixture.fixture_path or re.fullmatch(r"/asset/(?:360|480|720|1080|1440|2160)p",self.path) else 404)
                self.send_response(status)
                data = fixture.data if status == 200 else b""
                if data:
                    self.send_header("Content-Type","video/mp4")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                if body and data:
                    try:
                        if self.path == fixture.stall:
                            self.wfile.write(data[:1024])
                            self.wfile.flush()
                            fixture.sent_partial.set()
                            fixture.unblock.wait(15)
                            return
                        self.wfile.write(data)
                    except (BrokenPipeError, ConnectionResetError):
                        pass
        self.server = ThreadingHTTPServer(("127.0.0.1",0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever,args=(.05,),daemon=True)
        self.thread.start()

    @property
    def url(self):
        return f"http://127.0.0.1:{self.server.server_port}" + (self.fixture_path or "/asset/")

    def snapshot(self):
        with self.lock:
            return self.requests[:]

    def close(self):
        self.unblock.set()
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(1)

def execute_tty(argv, case, cwd, fixture, expand, logs):
    expect(os.name == "nt", "ConPTY cases require actual Windows; no emulated pass")
    probe_result = cwd / "console-state.json"
    initial = dimensions = size(case.get("size", [80,25]))
    script = Path(__file__).resolve()
    old_term, old_color = os.environ.get("TERM"), os.environ.get("NO_COLOR")
    try:
        # Keep the actual TTY path on a CI host that happens to inherit TERM=dumb.
        os.environ["TERM"], os.environ["NO_COLOR"] = "xterm-256color", "1"
        pty = ConPTY([sys.executable, "-X", "utf8", script, "--probe", probe_result, *argv], cwd, initial)
    finally:
        for key, val in (("TERM",old_term),("NO_COLOR",old_color)):
            if val is None: os.environ.pop(key,None)
            else: os.environ[key]=val
    start = time.monotonic()
    limit = min(90, max(1, int(case.get("timeout",45))))
    def time_left():
        remaining = limit - (time.monotonic() - start)
        if remaining <= 0:
            raise TimeoutError("case wall-clock budget expired")
        return remaining
    raw = b""
    mark = 0
    saw_mouse = False
    mouse_hit = False
    try:
        for step in case.get("steps",[]):
            time_left()
            if "expect" in step:
                pattern = re.compile(expand(step["expect"]))
                until = time.monotonic() + min(time_left(), float(step.get("timeout", 7)))
                while True:
                    raw = pty.snapshot()
                    found = pattern.search(clean(raw[mark:], "replace"))
                    if found:
                        break
                    if pty.poll() is not None or time.monotonic() >= until:
                        raise Failure(f"missing fresh console marker {pattern.pattern!r}")
                    time.sleep(.025)
            elif "before_download" in step:
                expect(not fixture.snapshot(), "fixture contacted before confirmation")
            elif "wait_partial" in step:
                expect(fixture.sent_partial.wait(min(time_left(), float(step["wait_partial"]))),
                       "no partial transfer observed before cancellation")
            elif "send" in step:
                send = expand(step["send"]).encode("utf-8")
                mark = len(pty.snapshot())
                pty.send(send)
            elif "key" in step:
                mark = len(pty.snapshot())
                pty.send(KEYS[step["key"]])
            elif "resize" in step:
                dimensions = size(step["resize"])
                mark = len(pty.snapshot())
                pty.resize(*dimensions)
            elif "quiet_no_requests" in step:
                until=time.monotonic()+min(time_left(),float(step["quiet_no_requests"]))
                while time.monotonic()<until:
                    expect(not fixture.snapshot(),"unexpected network request before explicit acceptance")
                    time.sleep(.025)
            elif "win_repeat_enter" in step:
                n=step["win_repeat_enter"]
                command=cwd/"console-command.json"
                temp=cwd/"console-command-staged.json"
                temp.write_text(json.dumps({"repeat_enter":n}),encoding="utf-8")
                mark=len(pty.snapshot())
                temp.replace(command)
                until=time.monotonic()+min(time_left(),3)
                while not (cwd/"console-command-result.json").exists():
                    if time.monotonic()>=until: raise Failure("native keyboard record injection not acknowledged")
                    time.sleep(.025)
                expect(json.loads((cwd/"console-command-result.json").read_text())["written"]==2,
                       "native repeat input record injection failed")
            elif any(kind in step for kind in ("click","mouse_down","mouse_up","mouse_move")):
                kind=next(kind for kind in ("click","mouse_down","mouse_up","mouse_move") if kind in step)
                x,y = step[kind]
                raw = pty.snapshot()
                active = private_modes(raw)
                expect(active & MOUSE_MODES and 1006 in active,
                       "mouse reporting not opted in end-to-end (1000/1002/1003 + 1006); "
                       "run this case with the supported terminal host, do not mark click pass")
                expect(x <= dimensions[0] and y <= dimensions[1], "click is outside resized viewport")
                saw_mouse = True
                mark = len(raw)
                pty.send(mouse_packet(x,y,kind))
                mouse_hit = True
            elif "mark" in step:
                mark = len(pty.snapshot())
            else:
                raise Failure(f"unrecognized step keys: {list(step)}")
        rc = pty.wait(min(time_left(), int(case.get("exit_wait",10))))
    finally:
        try:
            pty.close()
        finally:
            raw = pty.snapshot()
            if logs:
                (cwd / "console.bin").write_bytes(raw)
    expect(probe_result.exists(), "resident console probe did not complete (including cleanup check)")
    sat = json.loads(probe_result.read_text(encoding="utf-8"))
    before, after = sat["before"], sat["after"]
    fields = ("input_mode","output_mode","cursor_visible","cursor_size","input_cp","output_cp")
    diff = {k:[before[k],after[k]] for k in fields if before[k]!=after[k]}
    expect(not diff, f"resident console state not restored: {diff}")
    expect([before["width"],before["height"]] == initial, "initial native ConPTY viewport did not match profile")
    expect([after["width"],after["height"]] == dimensions, "native ConPTY viewport did not resize correctly")
    expect(sat["exit"] == rc, "candidate and wrapper exit-code mismatch")
    if mouse_hit:
        expect(not (private_modes(raw) & (MOUSE_MODES | {1006})), "terminal host mouse mode remained active on exit")
    if case.get("verify_alt_screen"):
        expect(1049 not in private_modes(raw), "terminal host alternate screen remained active on exit")
    return rc, clean(raw), {"console":sat,"mouse_reporting_observed":saw_mouse,
                            "mouse_input_injected":mouse_hit,"host":"native Windows ConPTY"}

def run_case(binary, body, case, cwd, logs=False):
    mode = case["mode"]
    expect(mode in ("pipe", "conpty"), "mode must be pipe or conpty")
    expect("requests" in case and "files" in case, "request and file evidence is mandatory")
    if case.get("require_click"):
        expect(mode == "conpty" and any("click" in s for s in case.get("steps", [])),
               "mouse acceptance requires a genuine ConPTY click step")
        expect(case["requests"], "click must produce a specific independently checked result")
    dest = cwd / "Загрузки КАДР"
    dest.mkdir()
    fixture = Fixture(body,case.get("http_status",{}),case.get("stall"),case.get("fixture_path"))
    start = time.monotonic()
    def expand(s):
        return s.replace("{url}",fixture.url).replace("{dest}",str(dest))
    argv = [str(binary), *[expand(s) for s in case.get("args",[])]]
    try:
        if mode == "conpty":
            rc, view, details = execute_tty(argv, case, cwd, fixture, expand, logs)
        else:
            result = subprocess.run(argv, cwd=cwd,
                input=expand(case.get("stdin","")).encode("utf-8"), capture_output=True,
                timeout=min(90,max(1,int(case.get("timeout",20)))),
                env={**os.environ,"NO_COLOR":"1","TERM":"dumb","PYTHONUTF8":"1"})
            raw = result.stdout + b"\n" + result.stderr
            if logs:
                (cwd/"redirected.bin").write_bytes(raw)
            expect(b"\x1b" not in raw, "redirected output leaked escape sequences")
            rc, view, details = result.returncode, raw.decode("utf-8"), {"host":"redirected stdio"}
        expect(rc in case.get("exit",[0]), f"unexpected candidate exit {rc}; output={view[-300:]!r}")
        for pattern in case.get("expect",[]):
            expect(re.search(expand(pattern),view), f"missing output evidence {pattern!r}")
        for pattern in case.get("absent",[]):
            expect(not re.search(expand(pattern),view), f"unexpected output {pattern!r}")
        expected = case["requests"]
        actual = fixture.snapshot()
        expect(actual == expected, f"network mismatch: expected {expected!r}, got {actual!r}")
        got = check_files(dest,body,case["files"])
        if "file_names" in case:
            expect([v["name"] for v in got] == case["file_names"],
                   f"wrong chosen quality filename(s): {[v['name'] for v in got]}")
        return {"case":case["name"],"mode":mode,"exit":rc,"requests":actual,"files":got,
                "seconds":round(time.monotonic()-start,3), **details}
    finally:
        fixture.close()

def main():
    if len(sys.argv)>1 and sys.argv[1]=="--probe":
        return probe(sys.argv[2],sys.argv[3:])
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,required=True)
    p.add_argument("--sha256",required=True)
    p.add_argument("--fixture",type=Path,required=True)
    p.add_argument("--fixture-sha256",default="f11bd0cd5753844f98888f9044be6d34c46d608c6cf30ddc809c889c0acd4256")
    p.add_argument("--profile",type=Path,required=True)
    p.add_argument("--only",action="append",default=[])
    p.add_argument("--artifacts",type=Path)
    a=p.parse_args()
    binary=a.binary.resolve(strict=True)
    with binary.open("rb") as file:
        binary_sha=hashlib.file_digest(file,"sha256").hexdigest()
    expect(binary_sha==a.sha256.lower(), "candidate binary SHA-256 mismatch before execution")
    if hasattr(sys.stdout,"reconfigure"):
        # In a redirected GitHub Actions console legacy Windows code pages
        # can otherwise fail when reporting the Russian fixture output path.
        sys.stdout.reconfigure(encoding="utf-8")
    body=a.fixture.read_bytes()
    expect(hashlib.sha256(body).hexdigest()==a.fixture_sha256.lower(), "silent fixture SHA-256 mismatch")
    cases=json.loads(a.profile.read_text(encoding="utf-8"))["cases"]
    if a.only:
        cases=[c for c in cases if c["name"] in a.only]
        expect({c["name"] for c in cases}==set(a.only),"unknown --only case name")
    expect(cases,"empty test set")
    reports=[]
    failures=0
    for i,case in enumerate(cases,1):
        try:
            if a.artifacts:
                cwd=(a.artifacts/str(i)).resolve()
                cwd.mkdir(parents=True,exist_ok=False)
                report=run_case(binary,body,case,cwd,True)
            else:
                with tempfile.TemporaryDirectory(prefix="kadr-winqa-") as directory:
                    report=run_case(binary,body,case,Path(directory))
            print(json.dumps({"result":"PASS",**report},ensure_ascii=False),flush=True)
            reports.append(report)
        except (Failure,OSError,TimeoutError,UnicodeError,KeyError,ValueError,RuntimeError) as e:
            failures+=1
            print(json.dumps({"result":"FAIL","case":case["name"],"error":str(e)},ensure_ascii=False),flush=True)
    print(f"{len(reports)}/{len(cases)} cases passed. Binary SHA-256: {a.sha256}")
    return 1 if failures else 0

if __name__=="__main__":
    try:
        raise SystemExit(main())
    except Failure as e:
        print(f"FAIL: {e}",file=sys.stderr)
        raise SystemExit(1)
