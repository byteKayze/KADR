#!/usr/bin/env python3
"""Independent RC6 native Windows/ConPTY dashboard acceptance gate.

Stdlib + Win32 only. All transfers use the hash-pinned original silent MP4
over a literal loopback URL. No external video fetching. This file must
run on real Windows, never mark an unsupported/emulated run as passing.
"""
import argparse
import codecs
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import time

from conpty import ConPTY, probe
from kadr_winqa import Fixture, Failure, expect, private_modes, check_files
from screen import Screen

EXE_SHA = "1aa09e480f4ee3122912156e83e316d1a41d38df0a09aae5a303ccce483c9750"
FIXTURE_SHA = "f11bd0cd5753844f98888f9044be6d34c46d608c6cf30ddc809c889c0acd4256"
MOVIE = "/doc/quality.mp4"
SLOW = "/doc/slow.mp4"
RIGHTS = "Есть права на скачивание"
TAB=b"\t"; ENTER=b"\r"; ESC=b"\x1b"; CTLC=b"\x03"; CTLY=b"\x19"

class Dashboard:
    def __init__(self,binary,cwd,fixture,unusual=False,size=(100,28),legacy=False):
        self.cwd,self.fixture,self.unusual=cwd,fixture,unusual
        self.dimensions=list(size);self.initial_dimensions=list(size)
        self.legacy=legacy
        self.post_expected=not unusual or unusual=="vt_off"
        self.state_path=cwd/"console-state.json"
        self.screen=Screen(*size)
        self.raw=b""
        self.decoder=codecs.getincrementaldecoder("utf-8")("strict")
        self.mouse_used=False
        self.deadline=time.monotonic()+70
        self.out=cwd/"Downloads";self.out.mkdir()
        env={"TERM":"xterm-256color","NO_COLOR":"1","USERPROFILE":str(cwd),
             "HOME":str(cwd),"KADR_QA_UNUSUAL":("vt_off" if unusual=="vt_off" else "both") if unusual else "0"}
        original={key:os.environ.get(key) for key in env}
        try:
            os.environ.update(env)
            self.pty=ConPTY([sys.executable,"-X","utf8",Path(__file__).resolve(),
                "--probe",self.state_path,binary,"--local-test","--kinescope",*(["--legacy-ui"] if legacy else [])],cwd,size)
        finally:
            for key,val in original.items():
                if val is None: os.environ.pop(key,None)
                else: os.environ[key]=val

    def update(self):
        newest=self.pty.snapshot()
        self.screen.feed(self.decoder.decode(newest[len(self.raw):],final=False))
        self.raw=newest

    def until(self,predicate,label,timeout=12):
        end=min(self.deadline,time.monotonic()+timeout)
        while True:
            self.update()
            if predicate(): return
            if time.monotonic()>=end or self.pty.poll() is not None:
                raise Failure(f"{label} not observed; current viewport:\n{self.screen.text()}")
            time.sleep(.025)

    def has(self,s):
        return s in self.screen.text()

    def wait_text(self,s,timeout=12):
        self.until(lambda:self.has(s),repr(s),timeout)

    def send(self,b):
        self.pty.send(b.encode("utf-8") if isinstance(b,str) else b)

    def settle(self,seconds=.22):
        if time.monotonic()+seconds>self.deadline: raise TimeoutError("dashboard budget expired")
        end=time.monotonic()+seconds
        while time.monotonic()<end:
            self.update();time.sleep(.025)

    def checked(self):
        row=self.screen.line(6)
        expect(RIGHTS in row,f"permission control not visible: {row!r}")
        expect("[x]" in row or "[ ]" in row,f"permission checkbox missing: {row!r}")
        return "[x]" in row

    def assert_no_authorization(self):
        self.settle(.25)
        expect(not self.checked(),"gesture or ordinary clipboard-like keys authorized the URL")
        expect(not self.fixture.snapshot(),"network request without explicit permission")

    def focused(self,label):
        for row in self.screen.rows:
            line="".join(row)
            i=line.find(label)
            if i<0: continue
            prefix=line[:i]
            if prefix.endswith("> "): return True
            if label==RIGHTS and re.search(r"> \[[x ]\] $",prefix):return True
        return False

    def focus(self,label):
        for _ in range(9):
            self.settle(.08)
            if self.focused(label):return
            self.send(TAB)
        raise Failure(f"keyboard focus never reached {label}: {self.screen.text()}")

    def input_url(self):
        self.wait_text("КАДР / Kinescope")
        self.wait_text("[ Скачать ]")
        self.until(lambda:self.focused("Ссылка:"),"initial URL focus")
        self.assert_no_authorization()
        self.send(self.fixture.url)
        # One complete line is visible before deliberate activation.
        self.until(lambda:self.fixture.url in self.screen.line(3),"loopback URL in text editor")
        self.assert_no_authorization()

    def coords(self,label,row=None):
        def positions():
            indices=[row] if row is not None else range(self.screen.height)
            return [(self.screen.line(y).index(label)+2,y+1)
                    for y in indices if label in self.screen.line(y)]
        self.until(lambda:len(positions())==1,f"unique visible hit {label!r}")
        return positions()[0]

    def mouse(self,x,y,phase="click",modifier=0):
        self.update()
        modes=private_modes(self.raw)
        expect(modes & {1000,1002,1003} and 1006 in modes,
               "BLOCKED: native ConPTY did not advertise end-to-end SGR mouse reporting; "
               "do not infer physical mouse support from unconditional injected bytes")
        expect(1<=x<=self.dimensions[0] and 1<=y<=self.dimensions[1],"mouse outside viewport")
        self.mouse_used=True
        def seq(code,term):return f"\x1b[<{code+modifier};{x};{y}{term}"
        if phase=="click":self.send(seq(0,"M")+seq(0,"m"))
        elif phase=="down":self.send(seq(0,"M"))
        elif phase=="up":self.send(seq(0,"m"))
        elif phase=="drag":self.send(seq(32,"M"))
        else:raise ValueError(phase)

    def click(self,label,row=None):
        self.mouse(*self.coords(label,row))

    def resize(self,width,height):
        self.update()
        self.pty.resize(width,height)
        self.screen.resize(width,height)
        self.dimensions=[width,height]
        # At a new width, freshly rendered input field ends in a closing
        # bracket; projecting the prior 100-column row would be truncated.
        self.until(lambda:self.screen.line(3).rstrip().endswith("]"),"fresh resized dashboard field")
        self.settle(.15)

    def authorize_keyboard(self):
        self.focus(RIGHTS); self.send(CTLY)
        self.until(self.checked,"explicit Ctrl+Y permission")
        expect(not self.fixture.snapshot(),"permission alone started a request")

    def submit_keyboard(self):
        self.focus("[ Скачать ]");self.send(ENTER)

    def exit_keyboard(self):
        self.settle(.20);self.focus("[ Выход ]");self.send(ENTER)

    def finish(self,codes=(0,)):
        # Probe writes captured state BEFORE its cooked line test. This allows
        # exact native mode/cursor/code-page verification even if transcript
        # is redrawn or no console marker happens to survive ConPTY.
        self.until(self.state_path.exists,"same-console state report",timeout=30)
        initial=json.loads(self.state_path.read_text(encoding="utf-8"))
        if self.post_expected:
            self.until(lambda:self.has("KADR_QA_POST>"),"post-candidate ordinary line input prompt")
            self.send("RESTORED\r")
        rc=self.pty.wait(10)
        state=json.loads(self.state_path.read_text(encoding="utf-8"))
        expect(rc in codes and rc==state["exit"],f"unexpected candidate exit {rc}, state={state}")
        before,after=state["before"],state["after"]
        fields=("input_mode","output_mode","cursor_visible","cursor_size","input_cp","output_cp")
        changed={k:(before[k],after[k]) for k in fields if before[k]!=after[k]}
        expect(not changed,f"native console state failed to restore: {changed}")
        expect([before["width"],before["height"]]==self.initial_dimensions,"initial viewport did not match requested ConPTY dimensions")
        expect([after["width"],after["height"]]==self.dimensions,"native viewport did not match resize")
        if self.post_expected:expect(state.get("line_received") is True,"post-candidate cooked input failed")
        self.pty.close()
        self.update()
        modes=private_modes(self.raw)
        expect(not (modes & {1049,1000,1002,1003,1004,1006,1015,2004}),"terminal host left alternate/mouse/paste/focus modes active")
        alt=[]
        for params,toggle in re.findall(rb"\x1b\[\?([0-9;]+)([hl])",self.raw):
            if b"1049" not in params.split(b";"):continue
            if not alt or alt[-1]!=toggle:alt.append(toggle)
        if self.legacy:
            expect(alt==[b"h",b"l"]*4,f"four independent native menus did not restore/re-enter VT: {alt}")
        else:
            expect(alt==[b"h",b"l"],f"persistent native host alternate-screen mode not observed across app lifecycle: {alt}")
        print(json.dumps({"console_state":state,"mouse_reporting_observed":self.mouse_used},ensure_ascii=False),flush=True)

    def native_key(self,payload):
        request=self.cwd/"console-command.json"
        staged=request.with_suffix(".tmp")
        staged.write_text(json.dumps(payload),encoding="utf-8")
        staged.replace(request)
        result=self.cwd/"console-command-result.json"
        self.until(result.exists,"resident native WriteConsoleInputW injection")
        expect(json.loads(result.read_text(encoding="utf-8"))["written"]==2,
               "native DOWN/UP input record injection incomplete")

    def repeat_enter_native(self,count=8):
        self.native_key({"repeat_enter":count})

    def validate_success(self,quality):
        self.wait_text("[OK] Готово",timeout=30)
        files=check_files(self.out,self.fixture.data,1)
        expect(files[0]["name"]==f"Kinescope-{quality}p-fixture.mp4",
               f"wrong chosen quality: {files}")
        expect(self.fixture.snapshot()==[["HEAD",self.fixture.fixture_path],["GET",self.fixture.fixture_path]],
               f"unexpected network sequence {self.fixture.snapshot()}")
        return files

    def validate_empty(self,requests):
        expect(self.fixture.snapshot()==requests,f"unexpected network sequence {self.fixture.snapshot()}")
        check_files(self.out,self.fixture.data,0)

    def close(self):
        self.pty.close()

def keyboard_480(d):
    d.input_url();d.focus("Качество:");d.send(b" ")
    d.wait_text("480p");d.send(b"\x1b[B");d.settle(.08);d.send(b"\x1b[B");d.settle(.08);d.send(ENTER)
    d.until(lambda:"480p" in d.screen.line(4),"arrow-selected explicit 480p")
    d.authorize_keyboard();d.focus("[ Скачать ]")
    # Queued repeat cannot cancel, repeat transfer, new-video, or open folder.
    d.send(b"\r\r\r")
    files=d.validate_success(480)
    d.exit_keyboard();d.finish()
    return files

def resize_mouse_security(d):
    d.input_url()
    x,y=d.coords(RIGHTS,6)
    d.mouse(95,y,"down");d.assert_no_authorization();d.mouse(95,y,"up");d.assert_no_authorization()
    # Modified click must not grant rights, even on a real visible cell.
    for modifier in (4,8,16):
        d.mouse(x,y,modifier=modifier);d.assert_no_authorization()
    # Drag out and back cancels the gesture, not a second click.
    d.mouse(x,y,"down");d.assert_no_authorization()
    d.mouse(95,y,"drag");d.mouse(x,y,"drag");d.mouse(x,y,"up");d.assert_no_authorization()
    # Real live 100 -> 40 columns; stale release on same coordinate is denied.
    d.mouse(x,y,"down");d.assert_no_authorization();d.resize(40,20)
    d.mouse(x,y,"up");d.assert_no_authorization()
    # Positive proof mouse isn't simply disabled: choose nondefault 360p
    # and authorize and submit by actual clicks after the resize.
    d.click("Качество:",4);d.wait_text("360p");d.click("360p",8)
    d.until(lambda:"360p" in d.screen.line(4),"mouse-selected 360p")
    d.click(RIGHTS,6);d.until(d.checked,"explicit matching down/up permission")
    expect(not d.fixture.snapshot(),"permission alone contacted server")
    d.click("[ Скачать ]",7);files=d.validate_success(360)
    d.exit_keyboard();d.finish()
    return files

def clipboard_denied(d):
    d.input_url();d.focus(RIGHTS)
    d.send(b"y Y \r \r\t\r")
    d.assert_no_authorization()
    d.focus("[ Скачать ]");d.send(ENTER);d.assert_no_authorization()
    d.exit_keyboard();d.finish();d.validate_empty([])
    return []

def esc_cancel(d):
    d.input_url();d.authorize_keyboard();d.submit_keyboard()
    d.wait_text("[ Отмена ]")
    expect(d.fixture.sent_partial.wait(5),"slow loopback GET never started")
    d.settle(.22);d.send(ESC)
    d.until(lambda:"отменено" in d.screen.text().lower(),"Escape cancellation result",timeout=20)
    d.validate_empty([["HEAD",SLOW],["GET",SLOW]])
    d.exit_keyboard();d.finish()
    return []

def ctrl_c_cancel(d):
    d.input_url();d.authorize_keyboard();d.submit_keyboard()
    d.wait_text("[ Отмена ]")
    expect(d.fixture.sent_partial.wait(5),"slow loopback GET never started")
    d.settle(.22);d.send(CTLC)
    d.finish((130,))
    d.validate_empty([["HEAD",SLOW],["GET",SLOW]])
    return []

def native_repeat_auto(d):
    d.input_url();d.authorize_keyboard();d.focus("[ Скачать ]")
    # Win32 KEY_EVENT_RECORD with wRepeatCount, not independent
    # keystrokes or a text paste; one down and one up.
    d.repeat_enter_native(8)
    files=d.validate_success(720)
    d.exit_keyboard();d.finish()
    return files

def edit_revokes_permission(d):
    d.input_url();d.authorize_keyboard();d.focus("Ссылка:")
    d.send(b"\x01");d.send(d.fixture.url+"?t=1")
    d.until(lambda:"?t=1" in d.screen.line(3),"edited exact URL rendered")
    d.assert_no_authorization()
    d.focus("[ Скачать ]");d.send(ENTER);d.assert_no_authorization()
    d.exit_keyboard();d.finish();d.validate_empty([])
    return []

def russian_permission_downloads(d):
    d.input_url();d.focus("Папка:")
    d.until(lambda:"Downloads|" in d.screen.line(5),"default USERPROFILE Downloads path with caret")
    d.focus(RIGHTS)
    # Bare Russian glyphs alone remain non-consent. Then submit explicit
    # native Win32 control-key record with Unicode Cyrillic 'н'/VK_Y.
    d.send("нН");d.assert_no_authorization()
    d.native_key({"russian_ctrl":"permission"})
    d.until(d.checked,"native Russian Ctrl+Н alias grants permission")
    expect(not d.fixture.snapshot(),"permission alone started a request")
    d.submit_keyboard()
    files=d.validate_success(720)
    d.exit_keyboard();d.finish()
    return files

def russian_cancel(d):
    d.input_url();d.authorize_keyboard();d.submit_keyboard()
    d.wait_text("[ Отмена ]")
    expect(d.fixture.sent_partial.wait(5),"slow loopback GET never started")
    d.settle(.22)
    d.native_key({"russian_ctrl":"cancel"})
    d.finish((130,))
    d.validate_empty([["HEAD",SLOW],["GET",SLOW]])
    return []

def legacy_vt_cycle(d):
    # Starting Win32 VTP disabled, four sequential legacy menus must each
    # enable it while visible and restore original flags on return.
    d.wait_text("Ссылка")
    d.send(d.fixture.url+"\r")
    d.until(lambda:re.search(r"Выбрано:\s*2\s*/\s*2",d.screen.text()),"legacy permission default No")
    expect(not d.fixture.snapshot(),"legacy contacted network before authorization")
    d.send(b"\x1b[A")
    d.until(lambda:re.search(r"Выбрано:\s*1\s*/\s*2",d.screen.text()),"legacy permission explicit Yes")
    d.send(ENTER)
    d.until(lambda:re.search(r"Выбрано:\s*1\s*/\s*7",d.screen.text()),"legacy quality menu after prior native restoration")
    d.send(ENTER)
    d.until(lambda:re.search(r"Выбрано:\s*1\s*/\s*3",d.screen.text()),"legacy folder menu after prior native restoration")
    d.send(ENTER)
    d.until(lambda:re.search(r"Выбрано:\s*1\s*/\s*2",d.screen.text()),"legacy restart menu after prior native restoration")
    files=check_files(d.out,d.fixture.data,1)
    expect(files[0]["name"]=="Kinescope-720p-fixture.mp4","legacy default Downloads wrong")
    expect(d.fixture.snapshot()==[["HEAD",MOVIE],["GET",MOVIE]],"legacy HTTP sequence mismatch")
    d.send(b"\x1b[B")
    d.until(lambda:re.search(r"Выбрано:\s*2\s*/\s*2",d.screen.text()),"legacy exit after four menus")
    d.send(ENTER)
    d.finish()
    return files

def unusual_console(d):
    d.input_url();d.assert_no_authorization()
    d.exit_keyboard();d.finish();d.validate_empty([])
    return []

CASES={
    "keyboard_480":(keyboard_480,False,False,(100,28)),
    "resize_mouse_security":(resize_mouse_security,False,False,(100,28)),
    "clipboard_denied":(clipboard_denied,False,False,(100,28)),
    "esc_cancel":(esc_cancel,True,False,(100,28)),
    "ctrl_c_cancel":(ctrl_c_cancel,True,False,(100,28)),
    "native_repeat_auto":(native_repeat_auto,False,False,(100,28)),
    "edit_revokes_permission":(edit_revokes_permission,False,False,(100,28)),
    "unusual_console":(unusual_console,False,True,(100,28)),
    "russian_permission_downloads":(russian_permission_downloads,False,False,(100,28)),
    "russian_cancel":(russian_cancel,True,False,(100,28)),
    "legacy_vt_cycle":(legacy_vt_cycle,False,"vt_off",(100,28)),
}

def main():
    if len(sys.argv)>1 and sys.argv[1]=="--probe":
        return probe(sys.argv[2],sys.argv[3:])
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,required=True)
    p.add_argument("--fixture",type=Path,required=True)
    p.add_argument("--sha256",default=EXE_SHA)
    p.add_argument("--only",action="append",choices=CASES,default=[])
    p.add_argument("--artifacts",type=Path,required=True)
    args=p.parse_args()
    expect(os.name=="nt","not a native Windows host; ConPTY gate not executed")
    binary=args.binary.resolve(strict=True)
    expect(hashlib.sha256(binary.read_bytes()).hexdigest()==args.sha256.lower(),
           "EXE differs from exact independently pinned candidate")
    body=args.fixture.read_bytes()
    expect(hashlib.sha256(body).hexdigest()==FIXTURE_SHA,"silent fixture mismatch")
    args.artifacts.mkdir(parents=True,exist_ok=False)
    failures=0
    chosen=args.only or list(CASES)
    for name in chosen:
        fn,slow,unusual,dim=CASES[name]
        path=SLOW if slow else MOVIE
        fixture=Fixture(body,{},SLOW if slow else None,path)
        cwd=args.artifacts.resolve()/name
        cwd.mkdir()
        d=None;outcome=None;fail=None
        try:
            d=Dashboard(binary,cwd,fixture,unusual,dim,legacy=(name=="legacy_vt_cycle"))
            outcome=fn(d)
        except Exception as e:
            fail=f"{type(e).__name__}: {e}"
        finally:
            if d is not None:
                try:d.close()
                except Exception as e:fail=f"{fail or ''}; cleanup: {e}"
                try:(cwd/"transcript.bin").write_bytes(d.pty.snapshot())
                except Exception as e:fail=f"{fail or ''}; transcript: {e}"
            fixture.close()
        requests=fixture.snapshot()
        if fail is None:
            print(json.dumps({"result":"PASS","case":name,"requests":requests,"files":outcome},ensure_ascii=False),flush=True)
        else:
            failures+=1
            print(json.dumps({"result":"FAIL","case":name,"requests":requests,"error":fail},ensure_ascii=False),flush=True)
    print(f"{len(chosen)-failures}/{len(chosen)} native Windows ConPTY cases passed, exact {args.sha256}")
    return 1 if failures else 0

if __name__=="__main__":
    if hasattr(sys.stdout,"reconfigure"):sys.stdout.reconfigure(encoding="utf-8")
    raise SystemExit(main())
