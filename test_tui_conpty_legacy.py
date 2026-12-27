"""RC4 Windows ConPTY regression: real keyboard/mouse with silent loopback only.
Run on Windows: pip install --only-binary=:all: pywinpty
                python test_tui_conpty_rc4.py path/to/exact-KADR.exe
This file is intentionally not a Linux PTY test or a live Kinescope test.
"""
import hashlib
import http.server
import os
import pathlib
import queue
import shutil
import sys
import tempfile
import threading
import time
import unittest
from contextlib import suppress

if os.name != 'nt':
    raise SystemExit('Windows ConPTY smoke requires Windows; not executed.')
# PyWinPTY's spawn treats the integer 0 as falsy; force backend in
# the parent process as well as passing the child environment.
os.environ['PYWINPTY_BACKEND'] = '0'
from winpty import Backend, PtyProcess

BIN = pathlib.Path(sys.argv.pop(1)).resolve(strict=True)
FIXTURE = (pathlib.Path(__file__).parent / 'fixtures' / 'silent.mp4').read_bytes()
EXE_HASH = hashlib.sha256(BIN.read_bytes()).hexdigest()
FIXTURE_HASH = hashlib.sha256(FIXTURE).hexdigest()


class Handler(http.server.BaseHTTPRequestHandler):
    requests = []

    def log_message(self, *_):
        pass

    def do_HEAD(self):
        self.send_fixture(False)

    def do_GET(self):
        self.send_fixture(True)

    def send_fixture(self, body):
        self.requests.append((self.command, self.path))
        if self.path != '/doc/quality.mp4':
            self.send_response(404)
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        self.send_response(200)
        self.send_header('Content-Type', 'video/mp4')
        self.send_header('Content-Length', str(len(FIXTURE)))
        self.end_headers()
        if body:
            self.wfile.write(FIXTURE)


class Terminal:
    def __init__(self, cwd):
        # Avoid cmd.exe escaping/codepage issues with arbitrary original paths.
        # The copy is byte-for-byte identical to the supplied candidate binary.
        candidate = cwd / 'candidate.exe'
        shutil.copyfile(BIN, candidate)
        if hashlib.sha256(candidate.read_bytes()).hexdigest() != EXE_HASH:
            raise AssertionError('EXE copy does not match exact candidate')
        wrapper = cwd / 'run.cmd'
        wrapper.write_bytes(b'@echo off\r\n'
                            b'candidate.exe --legacy-ui --local-test --kinescope\r\n'
                            b'set "KADR_RC=%ERRORLEVEL%"\r\n'
                            b'echo KADR_RETURN_%KADR_RC%\r\n'
                            b'set /p "KADR_INPUT=KADR_POST_CANCEL> "\r\n'
                            b'echo KADR_POST_%KADR_INPUT%\r\n'
                            b'exit /b %KADR_RC%\r\n')
        env = {**os.environ, 'PYWINPTY_BACKEND': '0', 'TERM': 'xterm-256color',
               'NO_COLOR': '1', 'USERPROFILE': str(cwd), 'HOME': str(cwd)}
        cmd = os.environ.get('COMSPEC', r'C:\Windows\System32\cmd.exe')
        self.proc = PtyProcess.spawn([cmd, '/D', '/Q', '/C', 'run.cmd'],
                                     cwd=str(cwd), env=env, dimensions=(28, 100),
                                     backend=Backend.ConPTY)
        self.chunks = queue.Queue()
        self.output = ''
        self.cursor = 0
        self.reader = threading.Thread(target=self.drain, daemon=True)
        self.reader.start()

    def drain(self):
        try:
            while True:
                chunk = self.proc.read(4096)
                if chunk:
                    self.chunks.put(chunk)
        except EOFError:
            pass
        except Exception as exc:
            self.chunks.put(exc)
        finally:
            self.chunks.put(None)

    def expect(self, marker, timeout=15):
        deadline = time.monotonic() + timeout
        while True:
            index = self.output.find(marker, self.cursor)
            if index >= 0:
                self.cursor = index + len(marker)
                return
            left = deadline - time.monotonic()
            if left <= 0:
                break
            try:
                chunk = self.chunks.get(timeout=left)
            except queue.Empty:
                break
            if chunk is None:
                break
            if isinstance(chunk, Exception):
                raise AssertionError(f'ConPTY read error: {chunk!r}; transcript={self.output!r}')
            self.output += chunk
        raise AssertionError(f'ConPTY did not show {marker!r}; transcript={self.output!r}')

    def send(self, value):
        self.proc.write(value)

    def menu(self, selected, total):
        self.expect(f'Выбрано: {selected} / {total}')

    def mouse(self, row, column=5, phase='click'):
        # Real VT SGR coordinates (one-based); no numeric choice or mocked event.
        def sgr(code, suffix):
            return f'\x1b[<{code};{column};{row}{suffix}'
        if phase == 'down':
            self.send(sgr(0, 'M'))
        elif phase == 'up':
            self.send(sgr(0, 'm'))
        elif phase == 'drag':
            self.send(sgr(32, 'M'))
        elif phase == 'click':
            # RC4 activates only when Down and matching Up both hit the button.
            self.send(sgr(0, 'M') + sgr(0, 'm'))
        else:
            raise ValueError(phase)

    def click(self, row, column=5):
        self.mouse(row, column)

    def resize(self, width, height):
        # Native ConPTY window size change; crossterm must see a Resize event.
        self.proc.setwinsize(height, width)

    def remain_in_permission(self, interval=.5):
        """Drain the real pseudo-console and reject premature menu transitions.

        ConPTY can translate VT control sequences, so look for both explicit
        alternate-screen exit and the visible next-screen markers. This helper
        is valid only while testing the first (permissions) menu.
        """
        start = self.cursor
        deadline = time.monotonic() + interval
        forbidden = ('\x1b[?1049l', 'Выбрано: 1 / 7', 'Качество /',
                     'Что дальше?', 'Проверяем качество', 'KADR_RETURN_')
        while True:
            for token in forbidden:
                if token in self.output[start:]:
                    raise AssertionError(f'Premature menu transition: {token!r}; transcript={self.output[start:]!r}')
            left = deadline - time.monotonic()
            if left <= 0:
                break
            try:
                chunk = self.chunks.get(timeout=left)
            except queue.Empty:
                break
            if chunk is None or isinstance(chunk, Exception):
                raise AssertionError(f'ConPTY closed or failed in permissions menu: {chunk!r}; transcript={self.output!r}')
            self.output += chunk
        for token in forbidden:
            if token in self.output[start:]:
                raise AssertionError(f'Premature menu transition: {token!r}; transcript={self.output[start:]!r}')
        if not self.proc.isalive():
            raise AssertionError('Console exited while permission should remain unconfirmed')

    def finish(self):
        self.expect('KADR_RETURN_0')
        self.expect('KADR_POST_CANCEL> ')
        # Exercise ordinary line input in the same native console after KADR
        # returned. This verifies usable terminal restoration, not a Linux
        # termios equality test or a claim that every terminal is supported.
        self.send('RESTORED\r')
        self.expect('KADR_POST_RESTORED')
        deadline = time.monotonic() + 10
        while self.proc.isalive() and time.monotonic() < deadline:
            time.sleep(.05)
        if self.proc.isalive():
            raise AssertionError('Console wrapper did not exit after KADR completed')
        if self.proc.exitstatus != 0:
            raise AssertionError(f'ConPTY exit {self.proc.exitstatus}; transcript={self.output!r}')

    def close(self):
        with suppress(Exception):
            self.proc.close(force=True)


class Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        cls.url = f'http://127.0.0.1:{cls.server.server_port}/doc/quality.mp4'

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = pathlib.Path(temp.name)
        self.out = self.root / 'Downloads'
        self.out.mkdir()
        Handler.requests.clear()
        self.term = Terminal(self.root)
        self.addCleanup(self.term.close)

    def permission_menu(self):
        self.term.expect('Ссылка')
        self.term.send(self.url + '\r')
        self.term.menu(2, 2)  # No is the default, not Yes.

    def quality_menu(self):
        self.permission_menu()
        self.term.click(4)  # explicit Yes, first choice
        self.term.menu(1, 7)

    def complete_download(self, quality):
        t = self.term
        t.menu(1, 3)
        t.send('\r')  # default Downloads, under private temporary test root
        t.expect('[OK] Готово')
        t.menu(1, 2)
        t.click(5)  # explicit Exit via mouse
        t.finish()
        expected = self.out / f'Kinescope-{quality}p-fixture.mp4'
        self.assertEqual(list(self.out.iterdir()), [expected])
        self.assertEqual(hashlib.sha256(expected.read_bytes()).hexdigest(), FIXTURE_HASH)
        self.assertEqual(Handler.requests, [('HEAD', '/doc/quality.mp4'), ('GET', '/doc/quality.mp4')])

    def test_arrow_tab_enter_select_quality_and_hash(self):
        self.quality_menu()
        self.term.send('\x1b[B')
        self.term.menu(2, 7)
        self.term.send('\t')
        self.term.menu(3, 7)
        self.term.send('\r')
        self.complete_download(480)

    def test_real_mouse_selects_quality_and_hash(self):
        self.quality_menu()
        self.term.click(7)  # row 4 Auto; row 7 explicit 360p
        self.complete_download(360)

    def decline_and_exit(self, *, escape=False):
        t = self.term
        t.send('\x1b' if escape else '\r')
        t.menu(1, 2)
        t.click(5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def cancel_quality_and_exit(self):
        # RC4 ESC returns to restart/exit rather than closing the app.
        self.assertEqual(Handler.requests, [])
        t = self.term
        t.send('\x1b')
        t.menu(1, 2)
        t.click(5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_permission_no_default_cancels_without_request(self):
        self.permission_menu()
        self.decline_and_exit()

    def test_escape_from_quality_restores_terminal_without_request(self):
        self.quality_menu()
        self.cancel_quality_and_exit()

    def test_click_blank_part_of_yes_row_cannot_authorize(self):
        self.permission_menu()
        self.term.click(4, column=95)
        self.term.remain_in_permission()
        self.decline_and_exit()

    def test_matching_down_and_up_required_for_authorization(self):
        self.permission_menu()
        t = self.term
        t.mouse(4, phase='down')
        t.remain_in_permission()
        self.assertEqual(Handler.requests, [])
        t.mouse(4, phase='up')
        t.menu(1, 7)
        self.cancel_quality_and_exit()

    def test_drag_outside_and_back_cancels_activation(self):
        self.permission_menu()
        t = self.term
        t.mouse(4, phase='down')
        t.mouse(4, column=95, phase='drag')
        t.mouse(4, phase='drag')
        t.mouse(4, phase='up')
        t.remain_in_permission()
        self.decline_and_exit(escape=True)

    def test_resize_invalidates_stale_mouse_down(self):
        self.permission_menu()
        t = self.term
        t.mouse(4, phase='down')
        t.remain_in_permission()
        # Demand a new footer following genuine ConPTY resize, not old output.
        t.cursor = len(t.output)
        t.resize(90, 22)
        t.expect('Выбрано:')
        t.mouse(4, phase='up')
        t.remain_in_permission()
        self.decline_and_exit(escape=True)



if __name__ == '__main__':
    print(f'Exact EXE SHA256: {EXE_HASH}\nSilent fixture SHA256: {FIXTURE_HASH}', flush=True)
    unittest.main(verbosity=2)
