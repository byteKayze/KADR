"""Real Linux PTY tests for KADR's persistent dashboard (RC5+).

Usage: python3 test_dashboard_pty.py /absolute/path/to/directvideo
Only the project's original silent loopback fixture is used; not a live
Kinescope test. Inputs are actual raw terminal escape/key/mouse bytes.
"""
import hashlib
import http.server
import os
import pathlib
import re
import struct
import subprocess
import tempfile
import threading
import time
import unicodedata
import unittest
# Reuse the proven Linux PTY transport, not its legacy-menu tests. Import
# consumes the binary argument once, so unittest sees only its own arguments.
import test_tui_pty as legacy

FIXTURE = legacy.FIXTURE
# A valid top-level free MP4 atom provides enough bytes to cancel mid-transfer
# without modifying encoded audio/video or needing any external media.
PADDING = 2 * 1024 * 1024
SLOW_FIXTURE = FIXTURE + struct.pack('>I4s', PADDING + 8, b'free') + bytes(PADDING)
URL_LABEL = 'Ссылка:'
QUALITY_LABEL = 'Качество:'
FOLDER_LABEL = 'Папка:'
RIGHTS_LABEL = 'Есть права'
DOWNLOAD_LABEL = '[ Скачать ]'
EXIT_LABEL = '[ Выход ]'
CANCEL_LABEL = '[ Отмена ]'
DONE_LABEL = 'Готово'


class Handler(http.server.BaseHTTPRequestHandler):
    requests = []
    def log_message(self, *_): pass
    def do_HEAD(self): self.respond(False)
    def do_GET(self): self.respond(True)
    def respond(self, body):
        path = self.path.split('?', 1)[0]
        self.requests.append((self.command, path))
        data = {'/doc/quality.mp4': FIXTURE, '/doc/slow.mp4': SLOW_FIXTURE}.get(path)
        if data is None:
            self.send_response(404)
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        self.send_response(200)
        self.send_header('Content-Type', 'video/mp4')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        if body:
            try:
                for i in range(0, len(data), 16384):
                    self.wfile.write(data[i:i+16384])
                    self.wfile.flush()
                    if path == '/doc/slow.mp4': time.sleep(.025)
            except (BrokenPipeError, ConnectionResetError): pass


# Small viewport decoder for the renderer's real ANSI cursor/erase output.
# Retains rows across partial redraws, avoiding stale substring matches from
# earlier states; does not instrument the application's internal state.
CSI = re.compile(r'\x1b\[([0-?]*)([ -/]*)([@-~])')

def display_screen(raw, columns=100, rows=30):
    # Use a generously sized backing screen because earlier frames may have
    # had larger dimensions than the latest terminal resize.
    width, height = max(200, columns), max(100, rows)
    screen = [[' '] * width for _ in range(height)]
    y = x = 0
    data = raw.decode('utf-8', 'replace')
    pos = 0
    while pos < len(data):
        ch = data[pos]
        if ch == '\x1b':
            match = CSI.match(data, pos)
            if match:
                args, _, op = match.groups(); pos = match.end()
                if args.startswith('?'):
                    continue
                vals = [int(a) if a.isdigit() else 0 for a in args.split(';')]
                n = vals[0] or 1
                if op in ('H', 'f'):
                    y = n - 1; x = (vals[1] if len(vals) > 1 and vals[1] else 1) - 1
                elif op == 'A': y = max(0, y-n)
                elif op == 'B': y = min(height-1, y+n)
                elif op == 'C': x = min(width-1, x+n)
                elif op == 'D': x = max(0, x-n)
                elif op == 'G': x = n-1
                elif op == 'd': y = n-1
                elif op == 'J' and vals[0] in (2,3):
                    screen = [[' '] * width for _ in range(height)]
                elif op == 'K' and 0 <= y < height:
                    if vals[0] in (0,2): screen[y][max(0,x if not vals[0] else 0):] = [' '] * (width-max(0,x if not vals[0] else 0))
                    elif vals[0] == 1: screen[y][:x+1] = [' '] * (x+1)
                continue
            # Ignore a lone/partial ESC without rendering it as text.
            pos += 1; continue
        pos += 1
        if ch == '\r': x = 0; continue
        if ch == '\n': y = min(y+1,height-1); continue
        if ch == '\b': x = max(0,x-1); continue
        if ord(ch) < 32 or ord(ch) == 127: continue
        if unicodedata.combining(ch): continue
        cell_width = 2 if unicodedata.east_asian_width(ch) in ('W','F') else 1
        if 0 <= y < height and 0 <= x < width:
            screen[y][x] = ch
            if cell_width == 2 and x+1 < width: screen[y][x+1] = ' '
        x += cell_width
    return [''.join(row[:columns]).rstrip() for row in screen[:rows]]


class Dashboard(legacy.Terminal):
    def __init__(self, cwd, width=100, height=30):
        self.width, self.height = width, height
        # Legacy Terminal's constructor intentionally adds --legacy-ui in
        # RC5; use the same PTY mechanics without that switch.
        self.master,self.slave=legacy.pty.openpty()
        self.output=bytearray();self.cursor=0
        legacy.fcntl.ioctl(self.slave,legacy.termios.TIOCSWINSZ,struct.pack('HHHH',height,width,0,0))
        self.saved=legacy.termios.tcgetattr(self.slave)
        env={**os.environ,'TERM':'xterm-256color','NO_COLOR':'1','HOME':str(cwd)}
        self.proc=subprocess.Popen([str(legacy.BIN),'--local-test','--kinescope'],stdin=self.slave,stdout=self.slave,stderr=self.slave,cwd=cwd,env=env,start_new_session=True)

    def screen(self): return display_screen(bytes(self.output), self.width, self.height)
    def text(self): return '\n'.join(self.screen())
    def settle(self, seconds=.15):
        deadline=time.monotonic()+seconds
        while time.monotonic()<deadline:
            if not self.read_more(deadline): break

    def wait_screen(self, predicate, description, timeout=8):
        deadline=time.monotonic()+timeout
        while True:
            if predicate(self.screen()): return
            if time.monotonic()>=deadline or self.proc.poll() is not None: break
            self.read_more(min(deadline,time.monotonic()+.1))
        raise AssertionError(f'No dashboard state: {description}; rc={self.proc.poll()}; screen:\n{self.text()}\nraw tail={bytes(self.output[-1200:])!r}')

    def wait_text(self, text, timeout=8):
        self.wait_screen(lambda lines: any(text in line for line in lines), text, timeout)

    def coordinates(self,label):
        choices=[(line.index(label)+1,y+1) for y,line in enumerate(self.screen()) if label in line]
        if len(choices)!=1:
            raise AssertionError(f'Expected unique rendered target {label!r}, got {choices}:\n{self.text()}')
        return choices[0]

    def click_button(self,label,phase='click'):
        x,y=self.coordinates(label)
        # Any point in the drawn button is valid, including the opening bracket.
        self.mouse(x+1,y,phase)
        return x+1,y

    def focused(self,label):
        for row in self.screen():
            if label not in row: continue
            prefix=row[:row.index(label)]
            # Buttons can share a row. Check the focus marker adjacent to the
            # actual target, not simply the first character of that row.
            if prefix.endswith('> '): return True
            if label==RIGHTS_LABEL and re.search(r'> \[[xX ]\] $',prefix): return True
        return False

    def focus(self,label,attempts=8):
        for _ in range(attempts):
            self.settle(.06)
            if self.focused(label): return
            self.send(b'\t')
        self.settle(.1)
        if not self.focused(label): raise AssertionError(f'No keyboard focus on {label}:\n{self.text()}')

    def paste(self,value): self.send(b'\x1b[200~'+value.encode('utf-8')+b'\x1b[201~')

    def permission_checked(self):
        rows=[line for line in self.screen() if RIGHTS_LABEL in line]
        if len(rows)!=1: raise AssertionError(f'No permission field:\n{self.text()}')
        if '[x]' in rows[0] or '[X]' in rows[0]: return True
        if '[ ]' in rows[0]: return False
        raise AssertionError(f'Unrecognized permission checkbox: {rows[0]!r}')

    def resize(self,width,height):
        self.width,self.height=width,height
        super().resize(width,height)

    def finish_dashboard(self, exit_codes=(0,)):
        code=self.proc.wait(timeout=10)
        while self.read_more(time.monotonic()+.05): pass
        if code not in exit_codes: raise AssertionError(f'Dashboard exit {code}; screen:\n{self.text()}')
        if legacy.termios.tcgetattr(self.slave)!=self.saved: raise AssertionError('raw mode was not restored')
        # Real cursor visibility can change within one persistent form. Check
        # final states instead of demanding a fixed number of hide/show codes.
        pairs=[(legacy.ALT_ON,legacy.ALT_OFF),(b'\x1b[?25l',b'\x1b[?25h')]
        pairs += [(f'\x1b[?{mode}h'.encode(),f'\x1b[?{mode}l'.encode()) for mode in (1000,1002,1003,1004,1006,1015,2004)]
        for on,off in pairs:
            if on in self.output and self.output.rfind(off)<self.output.rfind(on):
                raise AssertionError(f'Terminal mode left active: {on!r}')
        for on in (legacy.ALT_ON,b'\x1b[?1006h',b'\x1b[?2004h'):
            if on not in self.output: raise AssertionError(f'Dashboard never enabled required terminal mode: {on!r}')
        if self.output.count(legacy.ALT_ON)!=1 or self.output.count(legacy.ALT_OFF)!=1:
            raise AssertionError('Dashboard did not stay in one persistent screen')


@unittest.skipUnless(os.name=='posix','Unix PTY unavailable on Windows; use ConPTY QA separately')
class Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Handler)
        cls.thread=threading.Thread(target=cls.server.serve_forever,daemon=True);cls.thread.start()
        cls.base=f'http://127.0.0.1:{cls.server.server_port}'
    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown();cls.server.server_close()
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory();self.out=pathlib.Path(self.temp.name)
        (self.out/'Downloads').mkdir()
        Handler.requests.clear()
        width,height=(32,17) if self._testMethodName=='test_narrow_dashboard_keyboard_download' else (100,30)
        self.t=Dashboard(self.out,width,height)
        self.addCleanup(self.temp.cleanup);self.addCleanup(self.t.close)
        self.t.expect(legacy.ALT_ON)
        self.t.wait_text(DOWNLOAD_LABEL)
        self.assertTrue(self.t.focused(URL_LABEL),self.t.text())
        self.assertFalse(self.t.permission_checked())
        self.assertEqual(Handler.requests,[])
    def fill_url(self,path='/doc/quality.mp4'):
        self.t.paste(self.base+path)
        self.t.settle(.12)
        self.assertIn(path,self.t.text())
        self.assertFalse(self.t.permission_checked())
        self.assertEqual(Handler.requests,[])
    def assert_file(self,q=720,data=FIXTURE):
        path=self.out/'Downloads'/f'Kinescope-{q}p-fixture.mp4'
        self.assertEqual(list((self.out/'Downloads').iterdir()),[path])
        actual=path.read_bytes()
        self.assertEqual(actual,data)
        self.assertEqual(hashlib.sha256(actual).digest(),hashlib.sha256(data).digest())
        self.assertEqual(Handler.requests,[('HEAD','/doc/quality.mp4'),('GET','/doc/quality.mp4')])
    def exit_mouse(self):
        # Runtime deliberately quarantines stale input for 120 ms after a
        # worker phase change. Wait for a deliberate new click, not a queued
        # click on an obsolete screen.
        self.t.settle(.18)
        self.t.click_button(EXIT_LABEL);self.t.finish_dashboard()
    def exit_keyboard(self):
        self.t.focus(EXIT_LABEL);self.t.send(b'\r');self.t.finish_dashboard()
    def select_permission_mouse(self):
        self.t.click_button(RIGHTS_LABEL)
        self.t.settle()
        self.assertTrue(self.t.permission_checked(),self.t.text())
        self.assertEqual(Handler.requests,[])
    def select_permission_keyboard(self):
        self.t.focus(RIGHTS_LABEL)
        self.assertIn('Ctrl+Y',self.t.text(),self.t.text())
        self.t.send(b'\x19');self.t.settle()  # Ctrl+Y, not ordinary pasted Space/Y/Enter
        self.assertTrue(self.t.permission_checked(),self.t.text())
        self.assertEqual(Handler.requests,[])
    def start_keyboard(self):
        self.t.focus(DOWNLOAD_LABEL);self.t.send(b'\r')
    def test_mouse_dashboard_requires_permission_before_any_http(self):
        self.fill_url()
        self.t.click_button(DOWNLOAD_LABEL);self.t.settle()
        self.assertFalse(self.t.permission_checked())
        self.assertEqual(Handler.requests,[])
        self.select_permission_mouse()
        self.t.click_button(DOWNLOAD_LABEL)
        self.t.wait_text(DONE_LABEL);self.assert_file()
        self.exit_mouse()
    def test_keyboard_tab_arrow_quality_and_enter_download(self):
        self.fill_url()
        self.t.focus(QUALITY_LABEL);self.t.send(b' ')
        self.t.wait_text('480p')
        self.t.send(b'\x1b[B');self.t.settle(.06)
        self.t.send(b'\x1b[B');self.t.settle(.06)
        self.t.send(b'\r');self.t.settle(.1)
        self.assertTrue(any(QUALITY_LABEL in row and '480p' in row for row in self.t.screen()),self.t.text())
        self.select_permission_keyboard()
        self.t.focus(DOWNLOAD_LABEL);self.t.send(b'\r\r\r')  # queued repeats must not immediately Cancel/New/OpenFolder.
        self.t.wait_text(DONE_LABEL);self.assert_file(480)
        self.exit_keyboard()
    def test_narrow_dashboard_keyboard_download(self):
        self.fill_url()
        self.select_permission_keyboard();self.start_keyboard()
        self.t.wait_text(DONE_LABEL);self.assert_file()
        self.exit_keyboard()
    def test_blank_click_resize_and_edit_do_not_authorize(self):
        self.fill_url()
        t=self.t
        x,y=t.coordinates(RIGHTS_LABEL)
        t.mouse(t.width-5,y);t.settle();self.assertFalse(t.permission_checked())
        x,y=t.click_button(RIGHTS_LABEL,'down');t.settle();self.assertFalse(t.permission_checked())
        t.resize(92,26);t.settle(.25);t.mouse(x,y,'up');t.settle();self.assertFalse(t.permission_checked())
        self.select_permission_mouse()
        # URL editing always revokes the previous explicit assertion of rights.
        t.focus(URL_LABEL);t.send(b'\x01');t.paste(self.base+'/doc/quality.mp4?t=1');t.settle()
        self.assertFalse(t.permission_checked());self.assertEqual(Handler.requests,[])
        t.click_button(DOWNLOAD_LABEL);t.settle();self.assertEqual(Handler.requests,[])
        self.exit_mouse()
        self.assertEqual(list((self.out/'Downloads').iterdir()),[])
    def test_enter_burst_cannot_authorize_or_submit(self):
        self.fill_url()
        self.t.send(b'\r\r\r\r');self.t.settle(.3)
        # Enter moves/opens/closes controls but must never assert permission.
        self.assertEqual(Handler.requests,[])
        if RIGHTS_LABEL not in self.t.text():
            self.t.send(b'\x1b');self.t.settle()  # close open quality dropdown
        self.t.focus(RIGHTS_LABEL);self.t.send(b'\r\r\r');self.t.settle()
        self.assertFalse(self.t.permission_checked());self.assertEqual(Handler.requests,[])
        self.exit_keyboard()
        self.assertEqual(list((self.out/'Downloads').iterdir()),[])
    def test_unbracketed_clipboard_like_input_cannot_authorize(self):
        self.fill_url()
        self.t.focus(RIGHTS_LABEL)
        # An old/native terminal can expose clipboard content as ordinary
        # Tab, Space and Enter keystrokes instead of a bracketed Paste event.
        # This used to toggle the checkbox with Space and submit with Enter.
        self.t.send(b' yY \r\t\r');self.t.settle(.35)
        self.assertEqual(Handler.requests,[])
        self.assertFalse(self.t.permission_checked())
        self.assertEqual(list((self.out/'Downloads').iterdir()),[])
        self.exit_keyboard()

    def test_progress_cancel_cleans_incomplete_file(self):
        self.fill_url('/doc/slow.mp4');self.select_permission_mouse();self.t.click_button(DOWNLOAD_LABEL)
        self.t.wait_text(CANCEL_LABEL)
        self.t.wait_screen(lambda lines: any(re.search(r'[1-9]\d*(?:[.,]\d+)?\s*%',row) for row in lines), 'nonzero transfer progress', timeout=8)
        self.assertIn(('GET','/doc/slow.mp4'),Handler.requests)
        self.assertTrue(list((self.out/'Downloads').iterdir()),'expected in-progress temporary file')
        self.t.click_button(CANCEL_LABEL)
        self.t.wait_screen(lambda lines: any('отменено' in row.lower() for row in lines),'cancelled download')
        self.assertEqual(list((self.out/'Downloads').iterdir()),[])
        self.exit_mouse()
        self.assertEqual(list((self.out/'Downloads').iterdir()),[])

if __name__=='__main__': unittest.main(verbosity=2)
