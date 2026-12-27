import os, pathlib, subprocess, sys, tempfile, threading, hashlib, json
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
BIN=pathlib.Path(sys.argv[1]).resolve()
FIXTURES=pathlib.Path(sys.argv[2]).resolve()
SRC=sorted(FIXTURES.glob('*.mp4'))
assert len(SRC)==10
Q=[360,480,720,1080,360,480,720,360,1440,2160]
ORDER=[720,480,360,1080,1440,2160]
paths={f'/f{i}/{q}p':p.read_bytes() for i,(p,q) in enumerate(zip(SRC,Q))}
requests=[]
class H(BaseHTTPRequestHandler):
 def log_message(self,*a):pass
 def do_HEAD(self):self.reply(False)
 def do_GET(self):self.reply(True)
 def reply(self,body):
  path=self.path
  requests.append((self.command,path,self.headers.get('Range')))
  if path.startswith('/fail-'):
   status={
    '/fail-401/720p':401,'/fail-403/720p':403,'/fail-429/720p':429,
    '/fail-sequence/720p':404,'/fail-sequence/480p':403,
    '/fail-500/720p':500,'/fail-405/720p':405,
   }.get(path,404)
   self.send_response(status);self.send_header('Content-Length','0');self.end_headers();return
  data=paths.get(path)
  if data is None:
   self.send_response(404);self.send_header('Content-Length','0');self.end_headers();return
  full=len(data); i=int(path.split('/')[1][1:]); rng=self.headers.get('Range')
  if body and i%2==0:
   assert rng, (path,rng)
   a,b=map(int,rng.removeprefix('bytes=').split('-'))
   assert 0<=a<=b<full
   data=data[a:b+1]
   self.send_response(206);self.send_header('Content-Range',f'bytes {a}-{b}/{full}')
  else:self.send_response(200)
  self.send_header('Content-Type','video/mp4')
  self.send_header('ETag',f'"fixture-{i}"')
  if i%2==0:self.send_header('Accept-Ranges','bytes')
  self.send_header('Content-Length',str(len(data)))
  self.end_headers()
  if body:self.wfile.write(data)
def run(url,out):
 return subprocess.run([str(BIN),'--local-test','--kinescope'],input=f'{url}\ny\n\n{out}\nq\n',text=True,capture_output=True,timeout=45)
server=ThreadingHTTPServer(('127.0.0.1',0),H)
threading.Thread(target=server.serve_forever,daemon=True).start()
base=f'http://127.0.0.1:{server.server_port}'
try:
 with tempfile.TemporaryDirectory() as d:
  d=pathlib.Path(d)
  for i,q in enumerate(Q):
   out=d/f'case-{i}';out.mkdir();requests.clear(); r=run(f'{base}/f{i}/',out)
   files=list(out.iterdir()); assert r.returncode==0 and '[OK] DOWNLOAD COMPLETE' in r.stdout,(i,r.stdout,r.stderr)
   assert len(files)==1 and files[0].name==f'Kinescope-{q}p-fixture.mp4',(i,files)
   data=files[0].read_bytes(); assert data==SRC[i].read_bytes()
   subprocess.run(['ffmpeg','-v','error','-xerror','-i',str(files[0]),'-f','null','-'],check=True)
   expected=[('HEAD',f'/f{i}/{x}p',None) for x in ORDER[:ORDER.index(q)+1]]
   assert requests[:-1]==expected,(i,requests,expected)
   assert requests[-1]==('GET',f'/f{i}/{q}p',f'bytes=0-{len(data)-1}' if i%2==0 else None)
   print(json.dumps({'id':i,'quality':q,'size':len(data),'sha256':hashlib.sha256(data).hexdigest(),'head_count':len(expected),'range':i%2==0,'decoded':True,'user_attempts':1}),flush=True)
  for name,expect in [('401',[720]),('403',[720]),('429',[720]),('500',[720]),('405',[720]),('sequence',[720,480]),('all',ORDER)]:
   out=d/f'fail-{name}';out.mkdir();requests.clear();r=run(f'{base}/fail-{name}/',out)
   assert '[OK]' not in r.stdout and not list(out.iterdir()) and r.stderr, (name,r.stdout,r.stderr)
   assert requests==[('HEAD',f'/fail-{name}/{q}p',None) for q in expect],(name,requests)
   print(f'PASS fail-{name} exactly {len(expect)} HEAD, no GET, no file',flush=True)
  print('PASS 10/10 independent full real generated MP4 fixtures + 7/7 negative request sequences; loopback QA, not real Kinescope or Windows',flush=True)
finally:server.shutdown();server.server_close()
