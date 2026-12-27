"""RC5 unified dashboard on *native Windows ConPTY* (original silent loopback).

Windows only: python -m pip install --only-binary=:all: pywinpty
              python test_dashboard_conpty.py path/to/exact-KADR.exe

This launches the supplied exact EXE, sends real terminal input and compares
saved bytes to the checked-in silent MP4; it does not test public Kinescope.
"""
import hashlib
import http.server
import os
import pathlib
import queue
import re
import shutil
import sys
import tempfile
import threading
import time
import unittest
from contextlib import suppress

if os.name != 'nt':
    raise SystemExit('Native Windows ConPTY test requires Windows; not executed.')
# Force the real ConPTY backend in the parent and child. PyWinPTY's spawn can
# otherwise treat backend enum value 0 as falsy and choose its default.
os.environ['PYWINPTY_BACKEND'] = '0'
from winpty import Backend, PtyProcess

BIN = pathlib.Path(sys.argv.pop(1)).resolve(strict=True)
FIXTURE = (pathlib.Path(__file__).parent / 'fixtures' / 'silent.mp4').read_bytes()
EXE_HASH = hashlib.sha256(BIN.read_bytes()).hexdigest()
FIXTURE_HASH = hashlib.sha256(FIXTURE).hexdigest()
WIDTH, HEIGHT = 100, 28


class Handler(http.server.BaseHTTPRequestHandler):
    requests = []
    slow_started = threading.Event()

    def log_message(self, *_):
        pass

    def do_HEAD(self):
        self.send_fixture(False)

    def do_GET(self):
        self.send_fixture(True)

    def send_fixture(self, body):
        self.requests.append((self.command, self.path))
        if self.path not in ('/doc/quality.mp4', '/doc/slow.mp4'):
            self.send_response(404)
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        self.send_response(200)
        self.send_header('Content-Type', 'video/mp4')
        self.send_header('Content-Length', str(len(FIXTURE)))
        self.end_headers()
        if not body:
            return
        try:
            if self.path.endswith('/slow.mp4'):
                self.slow_started.set()
                for i in range(0, len(FIXTURE), 256):
                    self.wfile.write(FIXTURE[i:i+256])
                    self.wfile.flush()
                    time.sleep(.175)
            else:
                self.wfile.write(FIXTURE)
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass


class Screen:
    """Minimal VT cell model; unlike transcript substring checks, this handles
    ConPTY's incremental cursor-addressed redraw and avoids stale focus matches.
    Only ASCII/common Cyrillic cells are rendered by the dashboard.
    """
    def __init__(self):
        self.width, self.height = WIDTH, HEIGHT
        self.rows = [[' '] * self.width for _ in range(self.height)]
        self.x, self.y = 0, 0
        self.saved = (0, 0)
        self.primary = None
        self.state, self.sequence = 'normal', ''

    def clear(self):
        self.rows = [[' '] * self.width for _ in range(self.height)]

    def line(self, row):
        return ''.join(self.rows[row])

    def text(self):
        return '\n'.join(''.join(row) for row in self.rows)

    def newline(self):
        if self.y < self.height - 1:
            self.y += 1
        else:
            self.rows = self.rows[1:] + [[' '] * self.width]

    def csi(self, params, final):
        try:
            nums = [int(x) if x else 0 for x in params.lstrip('?<>!').split(';')]
        except ValueError:
            return
        n = nums[0] or 1
        m = (nums[1] or 1) if len(nums) > 1 else 1
        if final in 'Hf':
            self.y, self.x = n-1, m-1
        elif final == 'A': self.y -= n
        elif final == 'B': self.y += n
        elif final == 'C': self.x += n
        elif final == 'D': self.x -= n
        elif final == 'E': self.y += n; self.x = 0
        elif final == 'F': self.y -= n; self.x = 0
        elif final in 'G`': self.x = n-1
        elif final == 'd': self.y = n-1
        elif final == 's': self.saved = (self.x, self.y)
        elif final == 'u': self.x, self.y = self.saved
        elif final == 'J':
            if nums[0] in (2, 3): self.clear()
            elif nums[0] == 0:
                self.rows[self.y][self.x:] = [' '] * (self.width-self.x)
                for row in range(self.y+1, self.height): self.rows[row] = [' '] * self.width
            elif nums[0] == 1:
                self.rows[self.y][:self.x+1] = [' '] * (self.x+1)
                for row in range(self.y): self.rows[row] = [' '] * self.width
        elif final == 'K':
            if nums[0] == 0: self.rows[self.y][self.x:] = [' '] * (self.width-self.x)
            elif nums[0] == 1: self.rows[self.y][:self.x+1] = [' '] * (self.x+1)
            elif nums[0] == 2: self.rows[self.y] = [' '] * self.width
        elif final == 'X':
            end = min(self.width, self.x+n); self.rows[self.y][self.x:end] = [' '] * (end-self.x)
        elif final == 'P':
            n = min(n,self.width-self.x); line=self.rows[self.y]
            self.rows[self.y] = line[:self.x]+line[self.x+n:]+[' ']*n
        elif final == '@':
            n = min(n,self.width-self.x); line=self.rows[self.y]
            self.rows[self.y] = line[:self.x]+[' ']*n+line[self.x:self.width-n]
        elif final in 'LM':
            n=min(n,self.height-self.y); blanks=[[' ']*self.width for _ in range(n)]
            if final=='L': self.rows=self.rows[:self.y]+blanks+self.rows[self.y:self.height-n]
            else: self.rows=self.rows[:self.y]+self.rows[self.y+n:]+blanks
        elif final in 'ST':
            n=min(n,self.height); blanks=[[' ']*self.width for _ in range(n)]
            if final=='S': self.rows=self.rows[n:]+blanks
            else: self.rows=blanks+self.rows[:self.height-n]
        elif params.startswith('?') and final in 'hl' and any(v in (47, 1047, 1049) for v in nums):
            if final == 'h' and self.primary is None:
                self.primary = (self.rows, self.x, self.y)
                self.clear(); self.x = self.y = 0
            elif final == 'l' and self.primary is not None:
                self.rows,self.x,self.y = self.primary; self.primary = None
        self.x = min(self.width-1,max(0,self.x))
        self.y = min(self.height-1,max(0,self.y))

    def feed(self, chars):
        for c in chars:
            if self.state == 'csi':
                if '@' <= c <= '~':
                    self.csi(self.sequence,c); self.state = 'normal'; self.sequence = ''
                elif c == '\x1b': self.state = 'escape'; self.sequence = ''
                else: self.sequence += c
                continue
            if self.state in ('osc','string'):
                if c == '\x07': self.state='normal'
                elif c == '\x1b': self.state='string_escape'
                continue
            if self.state == 'string_escape':
                self.state = 'normal' if c == '\\' else 'string'
                continue
            if self.state == 'charset':
                self.state='normal'; continue
            if self.state == 'escape':
                self.state = 'normal'
                if c == '[': self.state='csi'; self.sequence=''
                elif c == ']': self.state='osc'
                elif c in 'P_^X': self.state='string'
                elif c in '()*+-./': self.state='charset'
                elif c == '7': self.saved=(self.x,self.y)
                elif c == '8': self.x,self.y=self.saved
                elif c == 'D': self.newline()
                elif c == 'E': self.x=0; self.newline()
                elif c == 'M': self.y=max(0,self.y-1)
                elif c == 'c': self.clear(); self.x=self.y=0
                continue
            if c=='\x1b': self.state='escape'
            elif c=='\r': self.x=0
            elif c=='\n': self.newline()
            elif c=='\b': self.x=max(0,self.x-1)
            elif c=='\t': self.x=min(self.width-1,(self.x//8+1)*8)
            elif ord(c)>=32 and ord(c)!=127:
                self.rows[self.y][self.x]=c
                # Dashboard intentionally leaves the far-right column blank.
                self.x=min(self.width-1,self.x+1)


class Terminal:
    def __init__(self, cwd):
        candidate = cwd / 'candidate.exe'
        shutil.copyfile(BIN, candidate)
        if hashlib.sha256(candidate.read_bytes()).hexdigest() != EXE_HASH:
            raise AssertionError('EXE copy does not match exact candidate')
        # Both snapshots query the *same* private ConPTY console in a short-lived
        # interpreter. No SetConsoleMode call is made by the test. The mode flags
        # are captured before printing; failure to query either handle is fatal.
        (cwd / 'console_modes.py').write_text(
            "import ctypes, sys\n"
            "from ctypes import wintypes\n"
            "k = ctypes.WinDLL('kernel32', use_last_error=True)\n"
            "k.GetStdHandle.argtypes = [wintypes.DWORD]\n"
            "k.GetStdHandle.restype = wintypes.HANDLE\n"
            "k.GetConsoleMode.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]\n"
            "k.GetConsoleMode.restype = wintypes.BOOL\n"
            "modes = []\n"
            "for kind in (-10, -11):\n"
            "    mode = wintypes.DWORD()\n"
            "    if not k.GetConsoleMode(k.GetStdHandle(kind & 0xFFFFFFFF), ctypes.byref(mode)):\n"
            "        raise ctypes.WinError(ctypes.get_last_error())\n"
            "    modes.append(mode.value)\n"
            "print('KADR_MODE_%s_%08X_%08X' % (sys.argv[1], *modes), flush=True)\n",
            encoding='ascii')
        wrapper = cwd / 'run.cmd'
        wrapper.write_bytes(b'@echo off\r\n'
                            b'"%KADR_TEST_PYTHON%" "%~dp0console_modes.py" BEFORE\r\n'
                            b'if errorlevel 1 exit /b 91\r\n'
                            b'candidate.exe --local-test --kinescope\r\n'
                            b'set "KADR_RC=%ERRORLEVEL%"\r\n'
                            b'echo KADR_RETURN_%KADR_RC%\r\n'
                            b'"%KADR_TEST_PYTHON%" "%~dp0console_modes.py" AFTER\r\n'
                            b'if errorlevel 1 exit /b 92\r\n'
                            b'set /p "KADR_INPUT=KADR_POST_CANCEL> "\r\n'
                            b'echo KADR_POST_%KADR_INPUT%\r\n'
                            b'exit /b %KADR_RC%\r\n')
        env = {**os.environ, 'PYWINPTY_BACKEND':'0', 'TERM':'xterm-256color',
               'NO_COLOR':'1', 'USERPROFILE':str(cwd), 'HOME':str(cwd),
               'KADR_TEST_PYTHON':sys.executable}
        cmd = os.environ.get('COMSPEC', r'C:\Windows\System32\cmd.exe')
        self.proc = PtyProcess.spawn([cmd,'/D','/Q','/C','run.cmd'], cwd=str(cwd),
                                     env=env, dimensions=(HEIGHT, WIDTH), backend=Backend.ConPTY)
        self.chunks, self.output, self.raw_cursor = queue.Queue(), '', 0
        self.screen = Screen()
        self.reader = threading.Thread(target=self.drain, daemon=True)
        self.reader.start()

    def drain(self):
        try:
            while True:
                chunk=self.proc.read(4096)
                if chunk: self.chunks.put(chunk)
        except EOFError:
            pass
        except Exception as exc:
            self.chunks.put(exc)
        finally:
            self.chunks.put(None)

    def pump(self, seconds):
        try: chunk=self.chunks.get(timeout=max(0,seconds))
        except queue.Empty: return False
        if isinstance(chunk,Exception): raise AssertionError(f'ConPTY read error: {chunk!r}')
        if chunk is None: return False
        self.output+=chunk
        self.screen.feed(chunk)
        return True

    def wait(self, predicate, description, timeout=15):
        deadline=time.monotonic()+timeout
        while time.monotonic()<deadline:
            if predicate(): return
            if not self.pump(min(.1,deadline-time.monotonic())) and not self.proc.isalive(): break
        if predicate(): return
        raise AssertionError(f'ConPTY did not show {description}; screen={self.screen.text()!r}; transcript={self.output[-8000:]!r}')

    def expect(self, marker, timeout=15):
        self.wait(lambda: marker in self.screen.text(),repr(marker),timeout)

    def expect_raw(self, marker, timeout=15):
        self.wait(lambda: self.output.find(marker,self.raw_cursor)>=0,repr(marker),timeout)
        self.raw_cursor=self.output.find(marker,self.raw_cursor)+len(marker)

    def focus(self, label):
        self.wait(lambda: any(line.lstrip().startswith('> ') and label in line for line in self.screen.text().splitlines()),f'focus {label!r}')

    def send(self,value): self.proc.write(value)

    def click_visible(self,row,marker):
        self.wait(lambda: marker in self.screen.line(row),f'{marker!r} in row {row+1}')
        start=self.screen.line(row).index(marker)
        # SGR coordinates are one-based; down and up must hit same visible cell.
        col=start+2; y=row+1
        self.send(f'\x1b[<0;{col};{y}M\x1b[<0;{col};{y}m')

    def click_exit(self):
        self.wait(lambda:'[ Выход ]' in self.screen.text(),'Exit button')
        row=next(i for i in range(HEIGHT) if '[ Выход ]' in self.screen.line(i))
        self.click_visible(row,'[ Выход ]')

    def quiet(self,seconds=.4):
        until=time.monotonic()+seconds
        while time.monotonic()<until: self.pump(min(.05,until-time.monotonic()))

    def finish(self):
        self.expect_raw('KADR_RETURN_0')
        self.expect_raw('KADR_POST_CANCEL> ')
        before=re.search(r'KADR_MODE_BEFORE_([0-9A-F]{8})_([0-9A-F]{8})',self.output)
        after=re.search(r'KADR_MODE_AFTER_([0-9A-F]{8})_([0-9A-F]{8})',self.output)
        if before is None or after is None:
            raise AssertionError(f'Native console mode snapshots missing: {self.output[-8000:]!r}')
        if before.groups()!=after.groups():
            raise AssertionError(f'Native console mode flags changed: {before.groups()} -> {after.groups()}')
        self.send('RESTORED\r')
        self.expect_raw('KADR_POST_RESTORED')
        deadline=time.monotonic()+10
        while self.proc.isalive() and time.monotonic()<deadline: time.sleep(.05)
        if self.proc.isalive(): raise AssertionError('ConPTY wrapper did not exit after ordinary restored line input')
        if self.proc.exitstatus!=0: raise AssertionError(f'ConPTY exit {self.proc.exitstatus}; transcript={self.output[-8000:]!r}')

    def close(self):
        with suppress(Exception): self.proc.close(force=True)


class Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Handler)
        cls.thread=threading.Thread(target=cls.server.serve_forever,daemon=True);cls.thread.start()
        cls.base=f'http://127.0.0.1:{cls.server.server_port}'

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown(); cls.server.server_close()

    def setUp(self):
        temp=tempfile.TemporaryDirectory();self.addCleanup(temp.cleanup)
        self.root=pathlib.Path(temp.name);self.out=self.root/'Downloads';self.out.mkdir()
        Handler.requests.clear();Handler.slow_started.clear()
        self.term=Terminal(self.root);self.addCleanup(self.term.close)

    def enter_url(self,path='/doc/quality.mp4'):
        t=self.term;t.expect('КАДР / Kinescope');t.focus('Ссылка')
        t.expect('[ ] Есть права на скачивание')
        # ASCII URL typed into the actual text editor, not redirected stdin.
        url=self.base+path;t.send(url);t.wait(lambda:url in t.screen.line(3),'complete typed loopback URL')

    def permission_focus(self):
        t=self.term
        for label in ('Качество','Папка','Есть права на скачивание'):
            t.send('\t');t.focus(label)

    def authorize_keyboard(self):
        t=self.term;self.permission_focus()
        # A real Ctrl+Y input (VT control byte), not a bare Space, y or Enter.
        t.send('\x19');t.expect('[x] Есть права на скачивание')
        t.send('\t');t.focus('[ Скачать ]')

    def assert_download(self,quality):
        t=self.term;t.expect('[OK] Готово',timeout=30)
        expected=self.out/f'Kinescope-{quality}p-fixture.mp4'
        self.assertEqual(list(self.out.iterdir()),[expected]);self.assertEqual(hashlib.sha256(expected.read_bytes()).hexdigest(),FIXTURE_HASH)
        self.assertEqual(Handler.requests,[('HEAD','/doc/quality.mp4'),('GET','/doc/quality.mp4')])
        t.click_exit();t.finish()

    def test_default_no_permission_zero_requests(self):
        self.enter_url(); t=self.term;self.permission_focus()
        # Ordinary text/Space/Enter may result from a malformed paste; they
        # must not check the permission box or trigger any request.
        t.send('y \r \r');t.quiet(.5)
        t.focus('Есть права на скачивание');t.expect('[ ] Есть права на скачивание')
        self.assertEqual(Handler.requests,[])
        t.send('\t');t.focus('[ Скачать ]');t.send('\r');t.quiet(.5)
        self.assertEqual(Handler.requests,[]);self.assertEqual(list(self.out.iterdir()),[])
        self.assertTrue(t.proc.isalive(),'unchecked permission must not exit or start work')
        t.expect('[ ] Есть права на скачивание');t.click_exit();t.finish()

    def test_keyboard_auto_real_download_and_hash(self):
        self.enter_url();self.authorize_keyboard();self.term.send('\r');self.assert_download(720)

    def test_mouse_explicit_quality_real_download_and_hash(self):
        self.enter_url();t=self.term;t.click_visible(4,'Качество')
        # Dropdown y5 Auto, y6 720p, y7 480p (zero-based).
        t.click_visible(7,'480p');t.wait(lambda:'480p' in t.screen.line(4),'selected 480p')
        t.click_visible(6,'[ ] Есть права на скачивание');t.expect('[x] Есть права на скачивание')
        t.click_visible(7,'[ Скачать ]');self.assert_download(480)

    def test_cancellation_cleans_partial_file_and_restores_terminal(self):
        self.enter_url('/doc/slow.mp4');self.authorize_keyboard();t=self.term;t.send('\r')
        t.expect('[ Отмена ]');self.assertTrue(Handler.slow_started.wait(10),'slow GET did not start')
        t.click_visible(7,'[ Отмена ]');t.wait(lambda:'отменено' in t.screen.text().lower(),'cancellation result',timeout=25)
        self.assertEqual(list(self.out.iterdir()),[],'cancelled transfer must remove .part and not save final file')
        self.assertEqual(Handler.requests,[('HEAD','/doc/slow.mp4'),('GET','/doc/slow.mp4')]);t.click_exit();t.finish()


if __name__=='__main__':
    print(f'Windows ConPTY exact EXE SHA256: {EXE_HASH}; silent fixture SHA256: {FIXTURE_HASH}',flush=True)
    unittest.main(verbosity=2)
