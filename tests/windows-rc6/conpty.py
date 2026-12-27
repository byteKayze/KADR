"""Small Windows ConPTY driver using synchronous Win32 pipes.

Based on the documented Windows Console pseudoconsole lifecycle. This file
does not emulate the terminal screen or make claims about a GUI host.
"""
import ctypes as C
from ctypes import wintypes as W
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import threading
import time

V = C.c_void_p
SZ = C.c_size_t
H = W.HANDLE
D = W.DWORD
LPD = C.POINTER(D)
BOOL = W.BOOL
class Coord(C.Structure):
    _fields_ = [("X", C.c_short), ("Y", C.c_short)]

class Rect(C.Structure):
    _fields_ = [(k, C.c_short) for k in ("Left", "Top", "Right", "Bottom")]

class ConsoleInfo(C.Structure):
    _fields_ = [("size", Coord), ("position", Coord), ("attributes", W.WORD),
                ("window", Rect), ("maximum", Coord)]

class CursorInfo(C.Structure):
    _fields_ = [("size", D), ("visible", BOOL)]

class KeyRecord(C.Structure):
    _fields_ = [("down", BOOL), ("repeat", W.WORD), ("vk", W.WORD),
                ("scan", W.WORD), ("char", W.WCHAR), ("control", D)]

class RecordEvent(C.Union):
    _fields_ = [("key", KeyRecord)]

class InputRecord(C.Structure):
    _fields_ = [("kind", W.WORD), ("event", RecordEvent)]

class StartupInfo(C.Structure):
    _fields_ = [
        ("cb", D), ("reserved", W.LPWSTR), ("desktop", W.LPWSTR), ("title", W.LPWSTR),
        *((k, D) for k in ["x", "y", "x_size", "y_size", "x_cells", "y_cells", "fill", "flags"]),
        ("show_window", W.WORD), ("reserved_size", W.WORD), ("reserved_2", V),
        ("stdin", H), ("stdout", H), ("stderr", H),
    ]

class StartupInfoEx(C.Structure):
    _fields_ = [("si", StartupInfo), ("attributes", V)]

class ProcessInfo(C.Structure):
    _fields_ = [("process", H), ("thread", H), ("process_id", D), ("thread_id", D)]

class Win:
    def __init__(self):
        if os.name != "nt":
            raise RuntimeError("native ConPTY requires Windows")
        k = C.WinDLL("kernel32", use_last_error=True)
        for name, result, args in (
            ("CreatePipe", BOOL, [C.POINTER(H), C.POINTER(H), V, D]),
            ("CreatePseudoConsole", C.c_long, [Coord, H, H, D, C.POINTER(H)]),
            ("ResizePseudoConsole", C.c_long, [H, Coord]),
            ("ClosePseudoConsole", None, [H]),
            ("InitializeProcThreadAttributeList", BOOL, [V, D, D, C.POINTER(SZ)]),
            ("UpdateProcThreadAttribute", BOOL, [V, D, SZ, V, SZ, V, V]),
            ("DeleteProcThreadAttributeList", None, [V]),
            ("CreateProcessW", BOOL, [W.LPCWSTR, W.LPWSTR, V, V, BOOL, D, V, W.LPCWSTR, V, C.POINTER(ProcessInfo)]),
            ("ReadFile", BOOL, [H, V, D, LPD, V]),
            ("WriteFile", BOOL, [H, V, D, LPD, V]),
            ("WaitForSingleObject", D, [H, D]),
            ("GetExitCodeProcess", BOOL, [H, LPD]),
            ("TerminateProcess", BOOL, [H, C.c_uint]),
            ("CloseHandle", BOOL, [H]),
            ("GetStdHandle", H, [D]),
            ("SetStdHandle", BOOL, [D, H]),
            ("GetConsoleMode", BOOL, [H, LPD]),
            ("SetConsoleMode", BOOL, [H, D]),
            ("WriteConsoleInputW", BOOL, [H, C.POINTER(InputRecord), D, LPD]),
            ("GetConsoleScreenBufferInfo", BOOL, [H, C.POINTER(ConsoleInfo)]),
            ("GetConsoleCursorInfo", BOOL, [H, C.POINTER(CursorInfo)]),
            ("GetConsoleCP", C.c_uint, []),
            ("GetConsoleOutputCP", C.c_uint, []),
        ):
            f = getattr(k, name)
            f.restype, f.argtypes = result, args
            setattr(self, name, f)

    @staticmethod
    def check(value):
        if not value:
            raise C.WinError(C.get_last_error())

    @staticmethod
    def checked_hr(code, name):
        if code != 0:
            raise OSError(f"{name} HRESULT=0x{code & 0xFFFFFFFF:08X}")

    def _native_key(self,vk,scan,char,mods,count):
        rec = (InputRecord * 2)()
        for i, pressed in enumerate((True, False)):
            rec[i].kind=0x0001
            r=rec[i].event.key
            r.down,r.repeat,r.vk,r.scan,r.char,r.control=pressed,count if pressed else 1,vk,scan,char,mods
        written=D()
        self.check(self.WriteConsoleInputW(self.GetStdHandle(-10),rec,2,C.byref(written)))
        if written.value!=2:
            raise OSError("incomplete console input record injection")
    def repeat_enter(self,count):
        if not (type(count) is int and 2 <= count <= 16):
            raise ValueError("invalid Enter repeat count")
        self._native_key(0x0D,0x1C,"\r",0,count)
    def russian_ctrl(self,key):
        # VK/scan code for the physical Y/C key paired with the explicit
        # Russian Unicode glyph and LEFT_CTRL_PRESSED in native Win32 record.
        # This verifies the actual native event pipeline; it is not a
        # physical keyboard-layout switching measurement.
        vk,scan,char={"permission":(0x59,0x15,"н"),"cancel":(0x43,0x2E,"с")}[key]
        self._native_key(vk,scan,char,0x0008,1)

    def state(self):
        inp = self.GetStdHandle(-10)
        out = self.GetStdHandle(-11)
        mi, mo, ci, info = D(), D(), CursorInfo(), ConsoleInfo()
        self.check(self.GetConsoleMode(inp, C.byref(mi)))
        self.check(self.GetConsoleMode(out, C.byref(mo)))
        self.check(self.GetConsoleCursorInfo(out, C.byref(ci)))
        self.check(self.GetConsoleScreenBufferInfo(out, C.byref(info)))
        return {
            "input_mode": mi.value, "output_mode": mo.value,
            "cursor_visible": bool(ci.visible), "cursor_size": ci.size,
            "input_cp": self.GetConsoleCP(), "output_cp": self.GetConsoleOutputCP(),
            "width": info.window.Right - info.window.Left + 1,
            "height": info.window.Bottom - info.window.Top + 1,
        }

class ConPTY:
    def __init__(self, argv, cwd, size):
        self.api = api = Win()
        self.input, self.output, self.hpc, self.process = H(), H(), H(), H()
        self.reader = None
        self.transcript = bytearray()
        self.lock = threading.Lock()
        self.read_error = None
        conn_in, conn_out = H(), H()
        try:
            api.check(api.CreatePipe(C.byref(conn_in), C.byref(self.input), None, 0))
            api.check(api.CreatePipe(C.byref(self.output), C.byref(conn_out), None, 0))
            api.checked_hr(api.CreatePseudoConsole(Coord(*size), conn_in, conn_out, 0, C.byref(self.hpc)), "CreatePseudoConsole")
            self.reader = threading.Thread(target=self._read, daemon=True)
            self.reader.start()
            n = SZ()
            api.InitializeProcThreadAttributeList(None, 1, 0, C.byref(n))
            if not n.value:
                raise C.WinError(C.get_last_error())
            attrs = C.create_string_buffer(n.value)
            api.check(api.InitializeProcThreadAttributeList(attrs, 1, 0, C.byref(n)))
            try:
                # The attribute value is the HPCON itself, not &HPCON.
                api.check(api.UpdateProcThreadAttribute(attrs, 0, 0x00020016, self.hpc, C.sizeof(H), None, None))
                si = StartupInfoEx()
                si.si.cb = C.sizeof(si)
                si.attributes = C.addressof(attrs)
                pi = ProcessInfo()
                cli = C.create_unicode_buffer(subprocess.list2cmdline([str(x) for x in argv]))
                api.check(api.CreateProcessW(str(argv[0]), cli, None, None, False, 0x00080000, None, str(cwd), C.byref(si), C.byref(pi)))
                self.process = pi.process
                api.CloseHandle(pi.thread)
            finally:
                api.DeleteProcThreadAttributeList(attrs)
        except BaseException:
            for h in (conn_in, conn_out):
                if h:
                    api.CloseHandle(h)
            self.close()
            raise
        for h in (conn_in, conn_out):
            api.CloseHandle(h)

    def _read(self):
        buf = C.create_string_buffer(8192)
        n = D()
        while True:
            if not self.api.ReadFile(self.output, buf, len(buf), C.byref(n), None):
                error = C.get_last_error()
                if error not in (6, 109, 232, 233, 995):
                    self.read_error = C.WinError(error)
                break
            if not n.value:
                break
            with self.lock:
                # Bound transcript memory while continuing to drain.
                if len(self.transcript) + n.value <= 4 * 1024 * 1024:
                    self.transcript.extend(buf.raw[:n.value])
                else:
                    self.read_error = RuntimeError("ConPTY output exceeds 4 MiB")

    def snapshot(self):
        if self.read_error:
            raise self.read_error
        with self.lock:
            return bytes(self.transcript)

    def send(self, data, timeout=2):
        if len(data) > 4096:
            raise ValueError("fixture input step exceeds 4096 bytes")
        fail = []
        def write():
            try:
                n = D()
                buf = C.create_string_buffer(data)
                self.api.check(self.api.WriteFile(self.input, buf, len(data), C.byref(n), None))
                if n.value != len(data):
                    raise OSError(f"partial ConPTY input: {n.value}/{len(data)}")
            except Exception as e:
                fail.append(e)
        writer = threading.Thread(target=write, daemon=True)
        writer.start()
        writer.join(timeout)
        if writer.is_alive():
            raise TimeoutError("ConPTY input pipe stalled")
        if fail:
            raise fail[0]

    def resize(self, cols, rows):
        result = []
        def resize():
            try:
                self.api.checked_hr(self.api.ResizePseudoConsole(self.hpc, Coord(cols, rows)), "ResizePseudoConsole")
            except Exception as e:
                result.append(e)
        worker = threading.Thread(target=resize, daemon=True)
        worker.start()
        worker.join(3)
        if worker.is_alive():
            raise TimeoutError("ResizePseudoConsole stalled")
        if result:
            raise result[0]

    def poll(self):
        wait = self.api.WaitForSingleObject(self.process, 0)
        if wait == 258:
            return None
        if wait != 0:
            raise C.WinError(C.get_last_error())
        code = D()
        self.api.check(self.api.GetExitCodeProcess(self.process, C.byref(code)))
        return code.value

    def wait(self, timeout):
        until = time.monotonic() + timeout
        while True:
            code = self.poll()
            if code is not None:
                return code
            if time.monotonic() >= until:
                raise TimeoutError("ConPTY child did not exit")
            time.sleep(.025)

    def close(self):
        api = self.api
        if self.process:
            if self.poll() is None:
                api.TerminateProcess(self.process, 124)
                api.WaitForSingleObject(self.process, 1000)
            api.CloseHandle(self.process)
            self.process = H()
        if self.input:
            api.CloseHandle(self.input)
            self.input = H()
        stalled = False
        if self.hpc:
            # Close can block on old Windows if no other thread drains the pipe.
            closer = threading.Thread(target=api.ClosePseudoConsole, args=(self.hpc,), daemon=True)
            closer.start()
            closer.join(4)
            stalled = closer.is_alive()
            self.hpc = H()
        if self.reader:
            self.reader.join(1)
            stalled = stalled or self.reader.is_alive()
        if self.output:
            api.CloseHandle(self.output)
            self.output = H()
        if stalled:
            raise TimeoutError("ConPTY teardown did not fully drain output")

def probe(path, argv):
    """Run candidate in the same console and inspect modes before/after."""
    signal.signal(signal.SIGINT, lambda *_: None)
    api = Win()
    folder = Path(path).parent
    # CI parents can provide redirected or invalid standard handles even
    # when this child is attached to a pseudoconsole. Open the console
    # device explicitly and bind both the Win32 and Python streams.
    import msvcrt
    console_in = open("CONIN$", "r", encoding="utf-8")
    console_out = open("CONOUT$", "w", encoding="utf-8", buffering=1)
    inp = msvcrt.get_osfhandle(console_in.fileno())
    out = msvcrt.get_osfhandle(console_out.fileno())
    for slot, handle in ((-10, inp), (-11, out), (-12, out)):
        api.check(api.SetStdHandle(slot, handle))
    sys.stdin, sys.stdout, sys.stderr = console_in, console_out, console_out
    original = api.state()
    seed = os.environ.get("KADR_QA_UNUSUAL","0")
    unusual=seed in ("both","vt_off","1")
    if unusual:
        # Valid input mode with cooked LINE/ECHO cleared, QuickEdit disabled
        # and EXTENDED_FLAGS explicit; output disables wrap-at-end.
        # This is isolated to the test's private pseudoconsole only.
        new_in=(original["input_mode"] | 0x0080) & ~(0x0002|0x0004|0x0040) if seed!="vt_off" else original["input_mode"]
        # RC6 must explicitly enable VT for the private session and restore
        # this exact initially-disabled mode afterwards.
        new_out=original["output_mode"] & ~(0x0002|0x0004)
    try:
        if unusual:
            if (new_in,new_out)==(original["input_mode"],original["output_mode"]):
                raise OSError("test host already had requested unusual flags, no state change seeded")
            api.check(api.SetConsoleMode(api.GetStdHandle(-10),new_in))
            api.check(api.SetConsoleMode(api.GetStdHandle(-11),new_out))
        before = api.state()
        if unusual and (before["input_mode"] != new_in or before["output_mode"] != new_out):
            raise OSError("test host did not accept unusual mode flags")
        child = subprocess.Popen(argv, stdin=console_in, stdout=console_out, stderr=console_out)
        request = folder / "console-command.json"
        result = folder / "console-command-result.json"
        while child.poll() is None:
            if request.is_file() and not result.exists():
                command = json.loads(request.read_text(encoding="utf-8"))
                if set(command) == {"repeat_enter"}:
                    api.repeat_enter(command["repeat_enter"])
                elif set(command) == {"russian_ctrl"} and command["russian_ctrl"] in ("permission", "cancel"):
                    api.russian_ctrl(command["russian_ctrl"])
                else:
                    raise ValueError("unsupported bounded native key request")
                result.write_text(json.dumps({"written":2}),encoding="utf-8")
            time.sleep(.025)
        rc = child.returncode
        after = api.state()
        report={"before":before, "after":after, "exit":rc, "unusual_seed":unusual}
        # Test ordinary line input after restoring a normal cooked console.
        # Don't require a cooked line if the deliberately non-cooked baseline
        # was captured instead.
        def save():
            staged=Path(path).with_suffix(".tmp")
            staged.write_text(json.dumps(report),encoding="utf-8")
            staged.replace(path)
        if not unusual or seed=="vt_off":
            save()
            print("KADR_QA_POST> ",end="",flush=True)
            got=sys.stdin.readline().rstrip("\r\n")
            report["line_received"]=got=="RESTORED"
        save()
        return rc
    finally:
        if unusual:
            api.check(api.SetConsoleMode(api.GetStdHandle(-11),original["output_mode"]))
            api.check(api.SetConsoleMode(api.GetStdHandle(-10),original["input_mode"]))
