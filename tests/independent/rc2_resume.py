"""Independent RC2 regression against original silent test MP4; no external network."""
import pathlib, subprocess, sys, tempfile, threading, hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
BIN=pathlib.Path(sys.argv[1]).resolve()
source=pathlib.Path(sys.argv[2]).read_bytes()
# Same-length changed representation. This is never allowed to be appended.
changed=bytearray(source); changed[len(source)*3//4]^=0x40; changed=bytes(changed)
n=len(source)
cases=[('absent',None,None,False),('weak','W/"a"',None,False),
       ('date-only',None,'Mon, 21 Dec 2026 00:00:00 GMT',False),
       ('malformed','abc',None,False),('strong-change','"a"',None,True),
       ('strong-good','"a"',None,True)]
for name,etag,date,isrange in cases:
 log=[]
 class H(BaseHTTPRequestHandler):
  def log_message(self,*a):pass
  def common(self,status,length,tag=etag):
   self.send_response(status); self.send_header('Content-Type','video/mp4')
   self.send_header('Content-Length',str(length)); self.send_header('Accept-Ranges','bytes')
   if tag is not None:self.send_header('ETag',tag)
   if date:self.send_header('Last-Modified',date)
  def do_HEAD(self):
   self.common(200,n);self.end_headers()
  def do_GET(self):
   rng=self.headers.get('Range'); ir=self.headers.get('If-Range');log.append((rng,ir))
   if rng:
    a,b=map(int,rng.removeprefix('bytes=').split('-'))
    tag='"b"' if name=='strong-change' and len(log)>1 else etag
    self.common(206,b-a+1,tag);self.send_header('Content-Range',f'bytes {a}-{b}/{n}');self.end_headers()
   else:
    a,b=0,n-1;self.common(200,n);self.end_headers()
   if len(log)==1:
    self.wfile.write(source[a:n//2]);self.wfile.flush();self.close_connection=True
   else:
    data=source if name=='strong-good' else changed
    try:self.wfile.write(data[a:b+1])
    except (BrokenPipeError,ConnectionResetError):pass
 server=ThreadingHTTPServer(('127.0.0.1',0),H);threading.Thread(target=server.serve_forever,daemon=True).start()
 try:
  with tempfile.TemporaryDirectory() as d:
   r=subprocess.run([str(BIN),'--local-test','--kinescope','--url',f'http://127.0.0.1:{server.server_port}/original.mp4','--out',d,'--yes'],capture_output=True,text=True,timeout=45)
   outputs=list(pathlib.Path(d).iterdir())
   if not isrange:
    assert log==[(None,None)],(name,log)
    assert r.returncode!=0 and not outputs,(name,r.returncode,outputs)
   elif name=='strong-change':
    assert len(log)==2 and log[0][1]==log[1][1]=='"a"',(name,log)
    assert r.returncode!=0 and not outputs,(name,r.returncode,outputs)
   else:
    assert len(log)==2 and log[0][1]==log[1][1]=='"a"',(name,log)
    assert r.returncode==0 and len(outputs)==1 and outputs[0].read_bytes()==source,(name,r.returncode,outputs)
    subprocess.run(['ffmpeg','-v','error','-xerror','-i',str(outputs[0]),'-f','null','-'],check=True)
   print(name,'PASS',log,'exit',r.returncode,'final files',len(outputs),flush=True)
 finally:server.shutdown();server.server_close()
print('PASS 6/6 independent source generation controls (loopback only)')
