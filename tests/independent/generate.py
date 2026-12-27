"""Create ten original silent test clips locally; requires FFmpeg with libx264."""
import argparse, pathlib, subprocess
CASES = [
    ('01-360-landscape-tail',640,360,1,False,False),
    ('02-480-landscape-faststart',854,480,1,True,True),
    ('03-720-landscape-tail',1280,720,1,True,False),
    ('04-1080-landscape-faststart',1920,1080,1,True,True),
    ('05-portrait-360',360,640,1,False,True),
    ('06-square-480',480,480,2,True,False),
    ('07-tall-720',720,1280,1,True,True),
    ('08-tiny-160x90',160,90,2,False,False),
    ('09-1440-landscape',2560,1440,1,False,True),
    ('10-2160-landscape',3840,2160,1,False,False),
]
def main():
    p=argparse.ArgumentParser()
    p.add_argument('output',type=pathlib.Path)
    out=p.parse_args().output
    out.mkdir(parents=True,exist_ok=True)
    for name,w,h,duration,audio,faststart in CASES:
        args=['ffmpeg','-v','error','-n','-f','lavfi','-i',f'testsrc2=size={w}x{h}:rate=12']
        if audio: args += ['-f','lavfi','-i','anullsrc=r=48000:cl=mono']
        args += ['-t',str(duration),'-c:v','libx264','-preset','ultrafast','-pix_fmt','yuv420p','-threads','2']
        if audio: args += ['-c:a','aac','-b:a','64k']
        else: args += ['-an']
        if faststart: args += ['-movflags','+faststart']
        args += [str(out/f'{name}.mp4')]
        subprocess.run(args,check=True)
if __name__=='__main__':main()
