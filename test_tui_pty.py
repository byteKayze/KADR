"""Linux PTY end-to-end testing of real key/mouse input to the KADR UI.
Uses only the project's original silent loopback fixture; no Kinescope access.
Usage: python3 test_tui_pty.py /absolute/path/to/directvideo
"""
import errno
import http.server
import os
import pathlib
import select
import signal
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest

if os.name == 'posix':
    import fcntl
    import pty
    import termios

BIN = pathlib.Path(sys.argv.pop(1)).absolute()
FIXTURE = (pathlib.Path(__file__).parent / 'fixtures' / 'silent.mp4').read_bytes()
ALT_ON = b'\x1b[?1049h'
ALT_OFF = b'\x1b[?1049l'
FOOTER = 'Выбрано:'.encode()
URL_PROMPT = 'Ссылка'.encode()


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
    def __init__(self, cwd, *args, width=100, height=24, home=None):
        self.master, self.slave = pty.openpty()
        self.output = bytearray()
        self.cursor = 0
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH', height, width, 0, 0))
        self.saved = termios.tcgetattr(self.slave)
        env={**os.environ, 'TERM': 'xterm-256color', 'NO_COLOR': '1'}
        if home is not None:
            env['HOME'] = str(home)
        self.proc = subprocess.Popen([str(BIN), "--legacy-ui", *args], stdin=self.slave, stdout=self.slave,
                                     stderr=self.slave, cwd=cwd,
                                     env=env,
                                     start_new_session=True)

    def read_more(self, deadline):
        wait = max(0, deadline - time.monotonic())
        if not select.select([self.master], [], [], wait)[0]:
            return False
        try:
            chunk = os.read(self.master, 65536)
        except OSError as exc:
            if exc.errno == errno.EIO:
                return False
            raise
        self.output.extend(chunk)
        return bool(chunk)

    def expect(self, marker, timeout=8):
        if isinstance(marker, str):
            marker = marker.encode()
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            found = self.output.find(marker, self.cursor)
            if found >= 0:
                self.cursor = found + len(marker)
                return
            if not self.read_more(deadline):
                break
        raise AssertionError(f'PTY did not show {marker!r}; returncode={self.proc.poll()}; transcript={bytes(self.output)!r}')

    def send(self, value):
        if isinstance(value, str):
            value = value.encode()
        os.write(self.master, value)

    def remain_in_menu(self, interval=.25):
        """Drain actual PTY events and reject premature screen exit."""
        start = self.cursor
        deadline = time.monotonic() + interval
        while time.monotonic() < deadline:
            if ALT_OFF in self.output[start:]:
                raise AssertionError(f'menu ended without explicit activation; transcript={bytes(self.output[start:])!r}')
            if not self.read_more(deadline):
                break
        if ALT_OFF in self.output[start:] or self.proc.poll() is not None:
            raise AssertionError(f'menu ended without explicit activation; transcript={bytes(self.output[start:])!r}')

    def resize(self, width, height):
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH', height, width, 0, 0))
        # The child has a separate session, so explicitly forward WINCH.
        self.proc.send_signal(signal.SIGWINCH)

    def mouse(self, column, row, phase='click'):
        event = lambda button, suffix: f'\x1b[<{button};{column};{row}{suffix}'.encode()
        if phase == 'down':
            self.send(event(0, 'M'))
        elif phase == 'up':
            self.send(event(0, 'm'))
        elif phase == 'drag':
            self.send(event(32, 'M'))
        elif phase == 'click':
            self.send(event(0, 'M') + event(0, 'm'))
        else:
            raise ValueError(phase)

    def click(self, column, row):
        self.mouse(column, row)
        self.expect(ALT_OFF)

    def menu(self, selected, total):
        self.expect(ALT_ON)
        self.expect(f'Выбрано: {selected} / {total}')

    def choose(self, value):
        self.send(value)
        self.expect(ALT_OFF)
        # A following menu can immediately re-enter raw mode; verify
        # restoration only when the process has finished, and via the
        # paired terminal control sequences for each intermediate menu.

    def finish(self, exit_codes=(0,), modes=True):
        code = self.proc.wait(timeout=8)
        while self.read_more(time.monotonic() + .05):
            pass
        if code not in exit_codes:
            raise AssertionError(f'PTY exit {code}; transcript={self.output!r}')
        if termios.tcgetattr(self.slave) != self.saved:
            raise AssertionError('terminal settings changed across process exit')
        # Cleanup must show cursor, disable SGR mouse mode, and leave the
        # alternate screen for every interactive menu opened.
        pairs = [(ALT_ON, ALT_OFF), (b'\x1b[?25l', b'\x1b[?25h')]
        pairs += [(f'\x1b[?{mode}h'.encode(), f'\x1b[?{mode}l'.encode()) for mode in (1000, 1002, 1003, 1004, 1006, 1015)]
        for on, off in pairs:
            if (modes and not self.output.count(on)) or self.output.count(on) != self.output.count(off) or (not modes and self.output.count(on)) :
                raise AssertionError(f'Unbalanced terminal mode {on!r}: {self.output!r}')

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait(timeout=5)
        # Never leave the host PTY in raw mode even if the child failed.
        termios.tcsetattr(self.slave, termios.TCSANOW, self.saved)
        os.close(self.master)
        os.close(self.slave)


@unittest.skipUnless(os.name == 'posix', 'Unix PTY unavailable on Windows; use native Windows console QA separately')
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
        self.temp = tempfile.TemporaryDirectory()
        self.out = pathlib.Path(self.temp.name)
        Handler.requests.clear()
        options = {}
        if self._testMethodName == 'test_narrow_terminal_fallback':
            options = {'width': 30, 'height': 6}
        if self._testMethodName == 'test_default_downloads_folder_with_enter':
            options = {'home': self.out}
            (self.out / 'Downloads').mkdir()
        self.term = Terminal(self.out, '--local-test', '--kinescope', **options)
        self.addCleanup(self.temp.cleanup)
        self.addCleanup(self.term.close)

    def quality_menu(self):
        t = self.term
        t.expect(URL_PROMPT)
        t.send(self.url + '\n')
        t.menu(2, 2)  # safe default: decline; permission requires deliberate Yes
        t.click(5, 4)  # click first option (explicit Yes)
        t.menu(1, 7)  # Auto + 6 quality options

    def complete_download(self, quality):
        t = self.term
        t.menu(1, 3)  # default folder / custom folder / cancel
        t.click(5, 5)  # choose custom folder
        t.expect('Путь или Enter:')
        t.send(str(self.out) + '\n')
        t.expect('[OK]')
        t.menu(1, 2)  # restart / exit
        t.click(5, 5)  # click Exit
        t.finish()
        expected = self.out / f'Kinescope-{quality}p-fixture.mp4'
        self.assertEqual(list(self.out.iterdir()), [expected])
        self.assertEqual(expected.read_bytes(), FIXTURE)
        self.assertEqual(Handler.requests, [('HEAD', '/doc/quality.mp4'), ('GET', '/doc/quality.mp4')])

    def permission_menu(self):
        t = self.term
        t.expect(URL_PROMPT)
        t.send(self.url + '\n')
        t.menu(2, 2)
        return t

    def decline_and_exit(self, t):
        t.choose(b'\r')  # No is the default and must remain harmless.
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_mouse_outside_drawn_button_cannot_authorize(self):
        t = self.permission_menu()
        t.mouse(95, 4)  # blank part of the Yes row, beyond its visible label.
        t.remain_in_menu()
        self.decline_and_exit(t)

    def test_mouse_down_does_not_activate_until_same_button_release(self):
        t = self.permission_menu()
        t.mouse(5, 4, 'down')
        t.remain_in_menu()
        t.mouse(5, 4, 'up')
        t.expect(ALT_OFF)
        t.menu(1, 7)
        t.choose(b'\x1b')
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        self.assertEqual(Handler.requests, [])

    def test_mouse_drag_off_button_cancels_activation(self):
        t = self.permission_menu()
        t.mouse(5, 4, 'down')
        # Drag horizontally out of the hitbox, then back. Even release
        # on the old button must not resurrect the cancelled mouse-down.
        t.mouse(95, 4, 'drag')
        t.mouse(5, 4, 'drag')
        t.mouse(5, 4, 'up')
        t.remain_in_menu()
        # Esc also declines regardless of hover or selection position.
        t.choose(b'\x1b')
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_resize_cancels_stale_mouse_down_and_release(self):
        t = self.permission_menu()
        t.mouse(5, 4, 'down')
        t.remain_in_menu()
        t.cursor = len(t.output)  # demand redraw after the resize itself.
        t.resize(90, 22)
        t.expect('Выбрано:')
        t.mouse(5, 4, 'up')  # same coordinate, but layout epoch changed.
        t.remain_in_menu()
        t.choose(b'\x1b')
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_focus_loss_cancels_stale_click(self):
        t = self.permission_menu()
        t.mouse(5, 4, 'down')
        t.remain_in_menu()
        t.send(b'\x1b[O\x1b[I')  # focus lost then gained, old press is stale.
        t.mouse(5, 4, 'up')
        t.remain_in_menu()
        t.choose(b'\x1b')
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_permission_hotkey_selects_but_does_not_authorize(self):
        t = self.permission_menu()
        t.send('y')
        t.expect('Выбрано: 1 / 2')
        t.remain_in_menu()
        t.choose(b'\x1b')
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_raw_ctrl_c_exits_130_and_restores_terminal(self):
        t = self.permission_menu()
        t.send(b'\x03')
        t.expect(ALT_OFF)
        t.finish(exit_codes=(130,))
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_enter_burst_cannot_activate_a_following_menu(self):
        t = self.permission_menu()
        t.send(b'\x1b[A')
        t.expect('Выбрано: 1 / 2')
        t.send(b'\r\r\r\r')  # queued repeats after intentional Yes.
        for _ in range(3):  # also simulate a held key repeating during transition
            time.sleep(.025)
            t.send(b'\r')
        t.expect(ALT_OFF)
        t.menu(1, 7)
        t.remain_in_menu()
        self.assertEqual(Handler.requests, [])
        t.choose(b'\x1b')
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_arrow_and_enter_select_explicit_quality(self):
        self.quality_menu()
        self.term.send(b'\x1b[B')
        self.term.expect('Выбрано: 2 / 7')
        self.term.send(b'\t')  # Tab duplicates Down navigation
        self.term.expect('Выбрано: 3 / 7')
        self.term.choose(b'\r')
        self.complete_download(480)

    def test_mouse_selects_explicit_quality_without_numeric_input(self):
        self.quality_menu()
        self.term.click(5, 7)  # Auto row 4, explicit 360p row 7
        self.complete_download(360)

    def test_escape_restores_terminal_without_network(self):
        self.quality_menu()
        self.term.choose(b'\x1b')
        self.term.menu(1, 2)
        self.term.click(5, 5)
        self.term.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_narrow_terminal_fallback(self):
        t = self.term
        t.expect(URL_PROMPT)
        t.send(self.url + '\n')
        t.expect('Есть право на скачивание?')
        t.send('y\n')
        t.expect('Auto (сначала 720p)')
        t.expect('Enter - Auto/первое')
        t.send('\n')
        t.expect('Путь или Enter:')
        t.send(str(self.out) + '\n')
        t.expect('[OK] Готово')
        t.expect('Enter/R - ещё | Q - выход:')
        t.send('q\n')
        t.finish(modes=False)
        expected = self.out / 'Kinescope-720p-fixture.mp4'
        self.assertEqual(list(self.out.iterdir()), [expected])
        self.assertEqual(expected.read_bytes(), FIXTURE)

    def test_default_downloads_folder_with_enter(self):
        t = self.term
        self.quality_menu()
        t.choose(b'\r')  # Auto
        t.menu(1, 3)
        t.choose(b'\r')  # Downloads default
        t.expect('[OK] Готово')
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        expected = self.out / 'Downloads' / 'Kinescope-720p-fixture.mp4'
        self.assertEqual(expected.read_bytes(), FIXTURE)
        self.assertEqual(list((self.out / 'Downloads').iterdir()), [expected])

    def test_external_interrupt_restores_raw_terminal(self):
        self.quality_menu()
        self.term.proc.send_signal(signal.SIGINT)
        self.term.expect(ALT_OFF)
        self.term.finish(exit_codes=(130,))
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])

    def test_permission_no_is_safe_default(self):
        t = self.term
        t.expect(URL_PROMPT)
        t.send(self.url + '\n')
        t.menu(2, 2)
        t.choose(b'\r')
        t.menu(1, 2)
        t.click(5, 5)
        t.finish()
        self.assertEqual(Handler.requests, [])
        self.assertEqual(list(self.out.iterdir()), [])


if __name__ == '__main__':
    unittest.main(verbosity=2)
