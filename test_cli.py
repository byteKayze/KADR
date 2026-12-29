import hashlib, http.server, os, pathlib, signal, subprocess, sys, tempfile, threading, time, unittest, struct
BIN = pathlib.Path(sys.argv.pop(1)).absolute()
DOC_VIDEO=(pathlib.Path(__file__).parent/'fixtures'/'silent.mp4').read_bytes()
DOC_LAST=(pathlib.Path(__file__).parent/'fixtures'/'silent-last.mp4').read_bytes()
def free_box(payload_size):
    return struct.pack('>I4s',8+payload_size,b'free')+bytes(payload_size)
# Real author-created silent MP4; padding remains a valid top-level box.
SYN = DOC_VIDEO + free_box(256*1024)
SLOW = DOC_VIDEO + free_box(8*1024*1024)
class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self,*a): pass
    requests=[]
    doc_requests=[]
    if_range_requests=[]
    cut_done=False
    unsafe_cut_done=False
    weak_cut_done=False
    def do_HEAD(self):
        Handler.requests.append(('HEAD',self.path))
        if self.path.startswith('/doc/'): self.doc_response(True)
        else:
            self.send_response(405);self.send_header('Content-Length','0');self.end_headers()
    def doc_response(self,head):
        path=self.path.split('?')[0];data=DOC_VIDEO;typ='video/mp4'
        if path=='/doc/last.mp4':data=DOC_LAST
        if path=='/doc/no-etag-cut.mp4' and Handler.unsafe_cut_done:
            data=data[:-20]+bytes(b^0xff for b in data[-20:])
        if path=='/doc/weak-cut.mp4' and Handler.weak_cut_done:
            data=data[:-20]+bytes(b^0xff for b in data[-20:])
        if path=='/doc/encv.mp4':
            pos=data.index(b'avc1',data.index(b'stsd')+4);data=data[:pos]+b'encv'+data[pos+4:]
        if path=='/doc/pssh.mp4':data=data+struct.pack('>I4s',12,b'pssh')+bytes(4)
        if path=='/doc/broken.mp4':data=data[:-17]
        if path=='/doc/offset.mp4':
            pos=data.index(b'stco');data=data[:pos+12]+b'\xff\xff\xff\xff'+data[pos+16:]
        if path=='/doc/html.mp4':data=b'<html>not an official direct MP4</html>';typ='text/html'
        if path=='/doc/fake.mp4':data=b'\x00\x00\x00\x18ftypisom'+bytes(120)
        header=self.headers.get('Range')
        Handler.doc_requests.append((path,'HEAD' if head else 'GET',header))
        Handler.if_range_requests.append((path,'HEAD' if head else 'GET',self.headers.get('If-Range')))
        if path=='/doc/404.mp4' or (path=='/doc/403.mp4' and not head):
            self.send_response(404 if path=='/doc/404.mp4' else 403);self.send_header('Content-Length','0');self.end_headers();return
        if path=='/doc/429.mp4' and not head:
            self.send_response(429);self.send_header('Content-Length','0');self.end_headers();return
        if path=='/doc/redirect.mp4':
            self.send_response(302);self.send_header('Location','https://outside.example.com/file.mp4');self.send_header('Content-Length','0');self.end_headers();return
        total=len(data);start=0;end=total-1;code=200
        if not head and header and path!='/doc/ignored.mp4':
            start,end=map(int,header.removeprefix('bytes=').split('-'))
            assert 0<=start<=end<total
            code=206;data=data[start:end+1]
        self.send_response(code)
        if code==206:self.send_header('Content-Range',f'bytes {start+(path=="/doc/wrong-range.mp4")}-{end}/{total}')
        if path!='/doc/no-range.mp4':self.send_header('Accept-Ranges','bytes')
        if path=='/doc/etag.mp4':self.send_header('ETag','"before"' if head else '"changed"')
        elif path in ['/doc/weak-cut.mp4','/doc/weak-full.mp4']:self.send_header('ETag','W/"weak"')
        elif path=='/doc/malformed-etag.mp4':self.send_header('ETag','unquoted')
        elif path=='/doc/strong-disappears.mp4':
            if head:self.send_header('ETag','"fixture-representation-v1"')
        elif path not in ['/doc/no-etag-cut.mp4','/doc/no-etag-full.mp4','/doc/date-only.mp4']:
            self.send_header('ETag','"fixture-representation-v1"')
        if path=='/doc/date-only.mp4':self.send_header('Last-Modified','Fri, 25 Dec 2026 10:00:00 GMT')
        if path=='/doc/inline.mp4':self.send_header('Content-Disposition','inline; filename="safe.mp4"')
        self.send_header('Content-Type',typ);self.send_header('Content-Length',str(len(data)));self.end_headers()
        if head:return
        try:
            if path=='/doc/cut.mp4' and not Handler.cut_done:
                Handler.cut_done=True;self.wfile.write(data[:len(data)//2]);self.wfile.flush();self.close_connection=True
            elif path=='/doc/no-etag-cut.mp4' and not Handler.unsafe_cut_done:
                Handler.unsafe_cut_done=True;self.wfile.write(data[:len(data)//2]);self.wfile.flush();self.close_connection=True
            elif path=='/doc/weak-cut.mp4' and not Handler.weak_cut_done:
                Handler.weak_cut_done=True;self.wfile.write(data[:len(data)//2]);self.wfile.flush();self.close_connection=True
            else:self.wfile.write(data)
        except (BrokenPipeError,ConnectionResetError):pass
    def do_GET(self):
        Handler.requests.append(('GET',self.path))
        if self.path.startswith('/doc/'):return self.doc_response(False)
        path=self.path.split('?')[0]; probe=self.headers.get('Range')=='bytes=0-63'
        if path=='/redirect.mp4':
            self.send_response(302);self.send_header('Location','/fixture.mp4');self.send_header('Content-Length','0');self.end_headers();return
        if path=='/insecure.mp4':
            self.send_response(302);self.send_header('Location','http://example.invalid/x.mp4');self.send_header('Content-Length','0');self.end_headers();return
        if path=='/denied.mp4':
            self.send_response(403);self.send_header('Content-Length','0');self.end_headers();return
        data = SLOW if path=='/slow.mp4' else SYN
        typ='video/mp4'
        if path=='/html.mp4': data=b'<html>not a direct downloadable video</html>';typ='text/html'
        if path=='/fake.mp4': data=b'x'*4096
        if path=='/fake-ftyp.mp4':data=b'\x00\x00\x00\x18ftypisom'+bytes(120)
        if path=='/damaged-mp4.mp4':data=DOC_VIDEO[:-17]
        if path=='/clear-last.mp4':data=DOC_LAST
        if path=='/protected-marker.mp4':data=DOC_VIDEO+struct.pack('>I4s',12,b'pssh')+bytes(4)
        if path=='/wrong.webm': typ='video/webm'
        if path=='/bad-range.mp4' and probe:
            self.send_response(206);self.send_header('Content-Type','video/mp4');self.send_header('Content-Length','64')
            self.send_header('Content-Range','bytes 1-64/9999');self.end_headers();self.wfile.write(SYN[:64]);return
        if probe:
            chunk=data[:64];self.send_response(206);self.send_header('Content-Range',f'bytes 0-{len(chunk)-1}/{len(data)}');data=chunk
        else:self.send_response(200)
        self.send_header('Content-Type',typ)
        if path!='/no-attachment.mp4' and not (path=='/attachment-disappears.mp4' and not probe):
            self.send_header('Content-Disposition','attachment; filename="../../DONOTTRUST.mp4"')
        self.send_header('Content-Length',str(len(data)));self.end_headers()
        try:
            if path=='/truncated.mp4' and not probe:
                self.wfile.write(data[:200]);self.wfile.flush();self.close_connection=True
            elif path=='/slow.mp4' and not probe:
                for i in range(0,len(data),16384):
                    self.wfile.write(data[i:i+16384]);self.wfile.flush();time.sleep(.03)
            else:self.wfile.write(data)
        except (BrokenPipeError,ConnectionResetError):pass

class Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Handler)
        cls.thread=threading.Thread(target=cls.server.serve_forever,daemon=True);cls.thread.start()
        cls.base=f'http://127.0.0.1:{cls.server.server_address[1]}'
    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown();cls.server.server_close()
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory();self.out=pathlib.Path(self.temp.name)
    def tearDown(self): self.temp.cleanup()
    def cli(self,path,*args):
        return subprocess.run([str(BIN),'--local-test','--url',self.base+path,'--out',str(self.out),'--yes',*args],capture_output=True,text=True,encoding="utf-8",timeout=25)
    def failure(self,path,*args):
        r=self.cli(path,*args);self.assertEqual(r.returncode,1,(r.stdout,r.stderr));self.assertIn('ERROR:',r.stderr);self.assertEqual(list(self.out.iterdir()),[])
    def test_hash_and_progress(self):
        r=self.cli('/fixture.mp4','--require-attachment')
        self.assertEqual(r.returncode,0,r.stderr);self.assertEqual((self.out/'fixture.mp4').read_bytes(),SYN)
        self.assertIn('100.0%',r.stdout);self.assertEqual([p.name for p in self.out.iterdir()],['fixture.mp4'])
    def test_redirect(self):
        r=self.cli('/redirect.mp4','--require-attachment');self.assertEqual(r.returncode,0,r.stderr);self.assertTrue((self.out/'fixture.mp4').exists())
    def test_reject_insecure_redirect(self):self.failure('/insecure.mp4')
    def test_denial(self):self.failure('/denied.mp4')
    def test_html(self):self.failure('/html.mp4')
    def test_wrong_magic(self):self.failure('/fake.mp4')
    def test_generic_mp4_rejects_fake_ftyp(self):self.failure('/fake-ftyp.mp4')
    def test_generic_mp4_rejects_truncated_file_with_matching_http_length(self):self.failure('/damaged-mp4.mp4')
    def test_generic_mp4_rejects_protection_marker_even_with_attachment(self):
        self.failure('/protected-marker.mp4','--require-attachment')
    def test_generic_mp4_accepts_moov_last(self):
        r=self.cli('/clear-last.mp4')
        self.assertEqual(r.returncode,0,r.stderr)
        self.assertEqual((self.out/'clear-last.mp4').read_bytes(),DOC_LAST)
    def test_wrong_mime(self):self.failure('/wrong.webm')
    def test_bad_range(self):self.failure('/bad-range.mp4')
    def test_truncate(self):self.failure('/truncated.mp4')
    def test_require_attachment(self):self.failure('/no-attachment.mp4','--require-attachment')
    def test_recheck_attachment(self):self.failure('/attachment-disappears.mp4','--require-attachment')
    def test_existing(self):
        p=self.out/'fixture.mp4';p.write_bytes(b'keep me')
        r=self.cli('/fixture.mp4');self.assertEqual(r.returncode,1,r.stderr);self.assertEqual(p.read_bytes(),b'keep me');self.assertEqual(len(list(self.out.iterdir())),1)
    def test_interactive_decline(self):
        r=subprocess.run([str(BIN)],input='https://example.invalid/fixture.mp4\nn\n',capture_output=True,text=True,encoding="utf-8",timeout=20)
        self.assertEqual(r.returncode,0,r.stderr);self.assertIn('Отменено.',r.stdout);self.assertEqual(list(self.out.iterdir()),[])
    def test_interactive_permission_denial_makes_no_http_requests(self):
        for answer in ['n','нет','']:
            with self.subTest(answer=answer):
                before=len(Handler.requests)
                r=subprocess.run([str(BIN),'--local-test','--kinescope'],input=f'{self.base}/doc/good.mp4\n{answer}\nq\n',capture_output=True,text=True,encoding="utf-8",timeout=10)
                self.assertEqual(r.returncode,0,r.stderr)
                self.assertIn('Отменено.',r.stdout)
                self.assertNotIn('[OK] Готово',r.stdout)
                self.assertEqual(len(Handler.requests),before)
                self.assertEqual(list(self.out.iterdir()),[])
    def test_interactive_invalid_permission_does_not_authorize(self):
        before=len(Handler.requests)
        r=subprocess.run([str(BIN),'--local-test','--kinescope'],input=f'{self.base}/doc/good.mp4\nnot-a-yes\nno\nq\n',capture_output=True,text=True,encoding="utf-8",timeout=10)
        self.assertEqual(r.returncode,0,r.stderr)
        self.assertIn('Отменено.',r.stdout)
        self.assertEqual(r.stdout.count('Есть право на скачивание?'),2)
        self.assertEqual(len(Handler.requests),before)
        self.assertEqual(list(self.out.iterdir()),[])
    def test_interactive_quality_cancel_makes_no_http_requests(self):
        before=len(Handler.requests)
        r=subprocess.run([str(BIN),'--local-test','--kinescope'],input=f'{self.base}/doc/good.mp4\ny\nq\n',capture_output=True,text=True,encoding="utf-8",timeout=10)
        self.assertEqual(r.returncode,0,r.stderr)
        self.assertIn('Auto (сначала 720p)',r.stdout)
        self.assertNotIn('[OK] Готово',r.stdout)
        self.assertEqual(len(Handler.requests),before)
        self.assertEqual(list(self.out.iterdir()),[])
    def test_interactive_auto_is_default_and_russian_prompt_is_short(self):
        before=len(Handler.requests)
        r=subprocess.run([str(BIN),'--local-test','--kinescope'],input=f'{self.base}/doc/good.mp4\nда\n\n{self.out}\nq\n',capture_output=True,text=True,encoding="utf-8",timeout=10)
        self.assertEqual(r.returncode,0,(r.stdout,r.stderr))
        self.assertIn('Auto (сначала 720p)',r.stdout)
        self.assertIn('[OK] Готово',r.stdout)
        self.assertEqual(r.stdout.count('Есть право на скачивание?'),1)
        self.assertNotIn('Authorized downloads only',r.stdout)
        self.assertNotIn('Official public Kinescope MP4 route',r.stdout)
        self.assertEqual((self.out/'Kinescope-720p-fixture.mp4').read_bytes(),DOC_VIDEO)
        self.assertEqual(len([r for r in Handler.requests[before:] if r[0]=='HEAD']),1)
    def test_local_requires_switch(self):
        r=subprocess.run([str(BIN),'--url',self.base+'/fixture.mp4','--out',str(self.out),'--yes'],capture_output=True,text=True,encoding="utf-8",timeout=5)
        self.assertEqual(r.returncode,1);self.assertIn('--local-test',r.stderr);self.assertEqual(list(self.out.iterdir()),[])
    def test_interactive_success(self):
        r=subprocess.run([str(BIN),'--local-test'],input=self.base+'/fixture.mp4\ny\n\n'+str(self.out)+'\n',capture_output=True,text=True,encoding="utf-8",timeout=20)
        self.assertEqual(r.returncode,0,r.stderr);self.assertIn('[OK] Готово',r.stdout)
        self.assertEqual((self.out/'fixture.mp4').read_bytes(),SYN)
    def test_share_page_preflight(self):
        r=subprocess.run([str(BIN),'--url','https://kinescope.io/SyntheticTestCaseExample12345','--out',str(self.out),'--yes'],capture_output=True,text=True,encoding="utf-8",timeout=5)
        self.assertEqual(r.returncode,1,(r.stdout,r.stderr));self.assertIn('Official downloadable attachment is required',r.stderr);self.assertEqual(list(self.out.iterdir()),[])
    def test_manifest_preflight(self):
        r=subprocess.run([str(BIN),'--url','https://media.example.com/stream.m3u8','--out',str(self.out),'--yes'],capture_output=True,text=True,encoding="utf-8",timeout=5)
        self.assertEqual(r.returncode,1,(r.stdout,r.stderr));self.assertIn('Not a direct',r.stderr);self.assertEqual(list(self.out.iterdir()),[])
    def test_nonliteral_localhost_rejected(self):
        r=subprocess.run([str(BIN),'--local-test','--url','http://127.1:8000/fixture.mp4','--out',str(self.out),'--yes'],capture_output=True,text=True,encoding="utf-8",timeout=5)
        self.assertEqual(r.returncode,1,(r.stdout,r.stderr));self.assertIn('HTTPS required',r.stderr);self.assertEqual(list(self.out.iterdir()),[])
    def doc(self,path,*args):
        return subprocess.run([str(BIN),'--local-test','--kinescope-quality','720','--url',self.base+path,'--out',str(self.out),'--yes',*args],capture_output=True,text=True,encoding="utf-8",timeout=25)
    def doc_success(self,path,expected):
        r=self.doc(path);self.assertEqual(r.returncode,0,(r.stdout,r.stderr))
        self.assertEqual((self.out/'Kinescope-720p-fixture.mp4').read_bytes(),expected)
        self.assertEqual(len(list(self.out.iterdir())),1)
    def doc_failure(self,path,reason=None):
        r=self.doc(path);self.assertEqual(r.returncode,1,(r.stdout,r.stderr))
        if reason:self.assertIn(reason,r.stderr)
        self.assertEqual(list(self.out.iterdir()),[])
    def test_doc_real_mp4_faststart(self):self.doc_success('/doc/good.mp4',DOC_VIDEO)
    def test_doc_real_mp4_moov_last(self):self.doc_success('/doc/last.mp4',DOC_LAST)
    def test_doc_inline(self):self.doc_success('/doc/inline.mp4',DOC_VIDEO)
    def test_doc_no_range(self):self.doc_success('/doc/no-range.mp4',DOC_VIDEO)
    def test_doc_resume_cut(self):
        Handler.cut_done=False;self.doc_success('/doc/cut.mp4',DOC_VIDEO)
        ranges=[v for p,m,v in Handler.doc_requests if p=='/doc/cut.mp4' and m=='GET']
        self.assertGreaterEqual(len(ranges),2)
        self.assertEqual(ranges[-1],f'bytes={len(DOC_VIDEO)//2}-{len(DOC_VIDEO)-1}')
        tags=[v for p,m,v in Handler.if_range_requests if p=='/doc/cut.mp4' and m=='GET']
        self.assertEqual(tags,['"fixture-representation-v1"']*len(ranges))
    def test_doc_no_etag_cut_refuses_stitching(self):
        Handler.unsafe_cut_done=False
        self.doc_failure('/doc/no-etag-cut.mp4','no completed file saved')
        self.assertEqual([v for p,m,v in Handler.doc_requests if p=='/doc/no-etag-cut.mp4' and m=='GET'],[None])
    def test_doc_weak_etag_cut_refuses_stitching(self):
        Handler.weak_cut_done=False
        self.doc_failure('/doc/weak-cut.mp4','no completed file saved')
        self.assertEqual([v for p,m,v in Handler.doc_requests if p=='/doc/weak-cut.mp4' and m=='GET'],[None])
    def test_doc_no_etag_full_one_get(self):
        self.doc_success('/doc/no-etag-full.mp4',DOC_VIDEO)
        self.assertEqual([v for p,m,v in Handler.doc_requests if p=='/doc/no-etag-full.mp4' and m=='GET'],[None])
    def test_doc_weak_etag_full_one_get(self):
        self.doc_success('/doc/weak-full.mp4',DOC_VIDEO)
        self.assertEqual([v for p,m,v in Handler.doc_requests if p=='/doc/weak-full.mp4' and m=='GET'],[None])
    def test_doc_malformed_etag_full_one_get(self):
        self.doc_success('/doc/malformed-etag.mp4',DOC_VIDEO)
        self.assertEqual([v for p,m,v in Handler.doc_requests if p=='/doc/malformed-etag.mp4' and m=='GET'],[None])
    def test_doc_date_only_full_one_get(self):
        self.doc_success('/doc/date-only.mp4',DOC_VIDEO)
        self.assertEqual([v for p,m,v in Handler.doc_requests if p=='/doc/date-only.mp4' and m=='GET'],[None])
    def test_doc_strong_etag_disappears_fails(self):self.doc_failure('/doc/strong-disappears.mp4','Source changed')
    def test_doc_bad_range(self):self.doc_failure('/doc/wrong-range.mp4')
    def test_doc_server_ignored_range(self):self.doc_failure('/doc/ignored.mp4')
    def test_doc_changed_etag(self):self.doc_failure('/doc/etag.mp4')
    def test_doc_denial_no_retries(self):
        self.doc_failure('/doc/403.mp4','access denied')
        self.assertEqual(sum(p=='/doc/403.mp4' and m=='GET' for p,m,v in Handler.doc_requests),1)
    def test_doc_rate_limit_no_retries(self):
        self.doc_failure('/doc/429.mp4','rate limit')
        self.assertEqual(sum(p=='/doc/429.mp4' and m=='GET' for p,m,v in Handler.doc_requests),1)
    def test_doc_missing_quality(self):
        self.doc_failure('/doc/404.mp4','selected quality')
        self.assertFalse(any(p=='/doc/404.mp4' and m=='GET' for p,m,v in Handler.doc_requests))
    def test_doc_protected_sample(self):self.doc_failure('/doc/encv.mp4','protection/encryption')
    def test_doc_pssh(self):self.doc_failure('/doc/pssh.mp4','protection/encryption')
    def test_doc_truncated(self):self.doc_failure('/doc/broken.mp4')
    def test_doc_invalid_chunk_offset(self):self.doc_failure('/doc/offset.mp4')
    def test_doc_fake(self):self.doc_failure('/doc/fake.mp4')
    def test_doc_html(self):self.doc_failure('/doc/html.mp4')
    def test_doc_redirect_outside(self):self.doc_failure('/doc/redirect.mp4')
    def test_doc_interactive(self):
        r=subprocess.run([str(BIN),'--local-test','--kinescope'],input=self.base+'/doc/good.mp4\ny\n\n'+str(self.out)+'\nq\n',capture_output=True,text=True,encoding="utf-8",timeout=25)
        self.assertEqual(r.returncode,0,(r.stdout,r.stderr));self.assertIn('Auto (сначала 720p)',r.stdout);self.assertIn('[OK] Готово',r.stdout)
        self.assertEqual((self.out/'Kinescope-720p-fixture.mp4').read_bytes(),DOC_VIDEO)
    def test_own_share_quality_menu_cancel_no_request(self):
        r=subprocess.run([str(BIN)],input='https://kinescope.io/SyntheticTestCaseExample12345\ny\nq\n',capture_output=True,text=True,encoding="utf-8",timeout=5)
        self.assertEqual(r.returncode,0,(r.stdout,r.stderr))
        self.assertNotIn('Official public Kinescope MP4 route',r.stdout);self.assertIn('Auto (сначала 720p)',r.stdout)
        self.assertNotIn('Проверяем качество',r.stdout);self.assertNotIn('[OK]',r.stdout)
    def test_interactive_watch_page_retry(self):
        page='https://kinescope.io/opaque-watch-id'
        r=subprocess.run([str(BIN)],input=page+'\ny\nr\n'+page+'\ny\nq\n',capture_output=True,text=True,encoding="utf-8",timeout=10)
        self.assertEqual(r.returncode,0,(r.stdout,r.stderr))
        self.assertEqual(r.stdout.count('Откройте скачивание у владельца или вставьте официальную ссылку на файл.'),2)
        self.assertEqual(r.stdout.count('Enter/R - ещё | Q - выход:'),2)
        self.assertNotIn('KADR does not extract hidden playback streams.',r.stdout)
        self.assertNotIn('If Download is unavailable',r.stdout)
        self.assertNotIn('Authorized downloads only',r.stdout)
        self.assertEqual(list(self.out.iterdir()),[])
    def test_interactive_watch_page_waits(self):
        page='https://kinescope.io/opaque-watch-id'
        p=subprocess.Popen([str(BIN)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,encoding="utf-8",bufsize=1)
        output=[]
        t=threading.Thread(target=lambda: [output.append(c) for c in iter(lambda:p.stdout.read(1),'')],daemon=True);t.start()
        try:
            p.stdin.write(page+'\ny\n');p.stdin.flush()
            for _ in range(100):
                if 'Enter/R - ещё | Q - выход:' in ''.join(output):break
                if p.poll() is not None:break
                time.sleep(.025)
            self.assertIsNone(p.poll(),''.join(output))
            self.assertIn('Скачивание недоступно',''.join(output))
            self.assertIn('Enter/R - ещё | Q - выход:',''.join(output))
            p.stdin.write('q\n');p.stdin.flush();self.assertEqual(p.wait(timeout=5),0)
            t.join(timeout=2)
        finally:
            if p.poll() is None:p.kill();p.wait(timeout=5)
            p.stdin.close();p.stdout.close();p.stderr.close()
    def test_interactive_success_then_reject(self):
        r=subprocess.run([str(BIN),'--local-test'],input=self.base+'/fixture.mp4\ny\n\n'+str(self.out)+'\n\n'+self.base+'/denied.mp4\ny\nq\n',capture_output=True,text=True,encoding="utf-8",timeout=20)
        self.assertEqual(r.returncode,0,(r.stdout,r.stderr));self.assertIn('[OK] Готово',r.stdout)
        self.assertEqual(r.stdout.count('Enter/R - ещё | Q - выход:'),2)
        self.assertIn('Доступ закрыт',r.stdout);self.assertEqual((self.out/'fixture.mp4').read_bytes(),SYN)
    @unittest.skipIf(os.name=='nt','Windows CTRL_BREAK requires dedicated console fixture runner')
    def test_interactive_ctrlc_idle(self):
        p=subprocess.Popen([str(BIN)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,encoding="utf-8")
        try:
            time.sleep(.20);p.send_signal(signal.SIGINT);p.wait(timeout=6);o,e=p.communicate()
            self.assertEqual(p.returncode,130,(o,e))
        finally:
            if p.poll() is None:p.kill();p.wait(timeout=5)
    @unittest.skipIf(os.name=='nt','Windows CTRL_BREAK requires dedicated console fixture runner')
    def test_interactive_ctrlc_transfer(self):
        p=subprocess.Popen([str(BIN),'--local-test'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,encoding="utf-8")
        try:
            p.stdin.write(self.base+'/slow.mp4\ny\n\n'+str(self.out)+'\n');p.stdin.flush()
            for _ in range(120):
                if list(self.out.iterdir()):break
                time.sleep(.025)
            self.assertTrue(list(self.out.iterdir()),'never started writing')
            p.send_signal(signal.SIGINT);o,e=p.communicate(timeout=14)
            self.assertEqual(p.returncode,1,(o,e));self.assertIn('Cancelled',e);self.assertEqual(list(self.out.iterdir()),[])
            self.assertNotIn('Enter/R - ещё | Q - выход:',o)
        finally:
            if p.poll() is None:p.kill();p.wait(timeout=5)
    @unittest.skipIf(os.name=='nt','Windows CTRL_BREAK requires dedicated console fixture runner')
    def test_cancel(self):
        p=subprocess.Popen([str(BIN),'--local-test','--url',self.base+'/slow.mp4','--out',str(self.out),'--yes'],stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,encoding="utf-8")
        for _ in range(80):
            if list(self.out.iterdir()):break
            time.sleep(.025)
        self.assertTrue(list(self.out.iterdir()),'never started writing')
        p.send_signal(signal.SIGINT);o,e=p.communicate(timeout=14)
        self.assertEqual(p.returncode,1,(o,e));self.assertIn('Cancelled',e);self.assertEqual(list(self.out.iterdir()),[])
if __name__=='__main__':unittest.main(verbosity=2)
