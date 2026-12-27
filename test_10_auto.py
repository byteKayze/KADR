"""10 original silent synthetic MP4s, full interactive end-to-end loopback QA.
Not a live Kinescope test. Generates a distinct authored file in each case.
"""
import pathlib, subprocess, sys, tempfile, threading, hashlib, json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
BIN=pathlib.Path(sys.argv[1]).resolve()
QUALS=[720,480,360,1080,1440,2160,480,720,360,1080]
CASES={}
LOG=[]
class Handler(BaseHTTPRequestHandler):
 def log_message(self,*a):pass
 def do_HEAD(self):self.respond(False)
 def do_GET(self):self.respond(True)
 def respond(self,body):
  LOG.append((self.command,self.path))
  if self.path.startswith('/denied/'):
   self.send_response(403);self.end_headers();return
  if self.path.startswith('/limited/'):
   self.send_response(429);self.end_headers();return
  data=CASES.get(self.path)
  if data is None:
   self.send_response(404);self.end_headers();return
  self.send_response(200);self.send_header('Content-Type','video/mp4');self.send_header('Content-Length',str(len(data)));self.end_headers()
  if body:self.wfile.write(data)
def run(url,out,bin=BIN):
 return subprocess.run([str(bin),'--local-test','--kinescope'],input=f'{url}\ny\n\n{out}\nq\n',text=True,encoding="utf-8",capture_output=True,timeout=40)
with tempfile.TemporaryDirectory() as d:
 d=pathlib.Path(d)
 for i,q in enumerate(QUALS):
  w,h=(q*16//9//2*2,q) if i%3==0 else ((q//2*2,q) if i%3==1 else (q,q*16//9//2*2))
  f=d/f'src-{i}.mp4'
  cmd=['ffmpeg','-hide_banner','-loglevel','error','-y','-f','lavfi','-i',f'color=c=0x{i+11:02x}{i*13+23:02x}{i*18+37:02x}:s={w}x{h}:r=10','-t','0.3','-c:v','libx264','-threads','2','-pix_fmt','yuv420p','-an']
  if i%2==0:cmd+=['-movflags','+faststart']
  subprocess.run(cmd+[str(f)],check=True)
  CASES[f'/case-{i}/{q}p']=f.read_bytes()
 server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
 threading.Thread(target=server.serve_forever,daemon=True).start()
 base=f'http://127.0.0.1:{server.server_port}'
 results=[]
 for i,q in enumerate(QUALS):
  out=d/f'out-{i}';out.mkdir();LOG.clear()
  r=run(f'{base}/case-{i}/',out)
  files=list(out.iterdir())
  assert r.returncode==0 and '[OK] Готово' in r.stdout,(i,r.stdout,r.stderr)
  assert len(files)==1 and files[0].name==f'Kinescope-{q}p-fixture.mp4',(i,files)
  assert files[0].read_bytes()==CASES[f'/case-{i}/{q}p']
  subprocess.run(['ffmpeg','-hide_banner','-loglevel','error','-i',str(files[0]),'-f','null','-'],check=True)
  assert [x for x in LOG if x[0]=='GET']==[('GET',f'/case-{i}/{q}p')],LOG
  row={'id':i,'quality':q,'bytes':files[0].stat().st_size,'sha256':hashlib.sha256(files[0].read_bytes()).hexdigest(),'head_count':sum(x[0]=='HEAD' for x in LOG),'get_count':1,'first_run':True}
  results.append(row);print(json.dumps(row),flush=True)
 for name,expected in [('denied','access denied'),('limited','rate limit')]:
  out=d/name;out.mkdir();LOG.clear();r=run(f'{base}/{name}/',out)
  assert expected in r.stderr and list(out.iterdir())==[] and LOG==[('HEAD',f'/{name}/720p')],(r.stdout,r.stderr,LOG)
 print('PASS 10/10 first-run full MP4 + 2/2 deny/rate-limit no alternate requests',flush=True)
 server.shutdown()
