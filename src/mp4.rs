//! Fail-closed validation of classic, unencrypted, self-contained ISO BMFF.
//! We never decode samples, access keys or process DRM. Unknown fragmented or
//! unsupported track/codec structures are rejected instead of guessed.
use std::{io::{self,Read,Seek,SeekFrom},sync::atomic::{AtomicBool,Ordering}};
#[derive(Debug)]
pub enum Mp4Error { Invalid, Protected, Unsupported, Cancelled, Io(io::Error) }
impl From<io::Error> for Mp4Error{fn from(e:io::Error)->Self{Self::Io(e)}}
type Result<T>=std::result::Result<T,Mp4Error>;
const MAX_BOXES:usize=100_000;
const MAX_ENTRIES:u32=2_000_000;
#[derive(Clone,Copy,Debug)] struct B{kind:[u8;4],data:u64,end:u64}
impl B{fn bytes(self)->u64{self.end-self.data}}
struct Scan<'a,R>{r:&'a mut R,c:&'a AtomicBool,n:usize}
impl<'a,R:Read+Seek> Scan<'a,R>{
 fn cancel(&self)->Result<()>{if self.c.load(Ordering::Relaxed){Err(Mp4Error::Cancelled)}else{Ok(())}}
 fn read<const N:usize>(&mut self,pos:u64,end:u64)->Result<[u8;N]>{
  if pos.checked_add(N as u64).filter(|v|*v<=end).is_none(){return Err(Mp4Error::Invalid);}
  self.r.seek(SeekFrom::Start(pos))?;let mut b=[0;N];self.r.read_exact(&mut b).map_err(|e|if e.kind()==io::ErrorKind::UnexpectedEof{Mp4Error::Invalid}else{e.into()})?;Ok(b)
 }
 fn u32(&mut self,pos:u64,end:u64)->Result<u32>{Ok(u32::from_be_bytes(self.read(pos,end)?))}
 fn u64(&mut self,pos:u64,end:u64)->Result<u64>{Ok(u64::from_be_bytes(self.read(pos,end)?))}
 fn boxes(&mut self,mut pos:u64,end:u64)->Result<Vec<B>>{
  let mut out=Vec::new();
  while pos<end{
   self.cancel()?;self.n+=1;if self.n>MAX_BOXES{return Err(Mp4Error::Unsupported);}
   let h:[u8;8]=self.read(pos,end)?;
   let kind:[u8;4]=h[4..8].try_into().unwrap();
   let n=u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
   let (size,header)=match n{0=>(end-pos,8),1=>(self.u64(pos+8,end)?,16),_=>(n,8)};
   if size<header||size>end-pos{return Err(Mp4Error::Invalid);}
   if matches!(&kind,b"encv"|b"enca"|b"encs"|b"enct"|b"sinf"|b"schm"|b"schi"|b"tenc"|b"pssh"|b"senc"|b"saiz"|b"saio"|b"drms"|b"drmi"){return Err(Mp4Error::Protected);}
   if matches!(&kind,b"uuid"|b"moof"|b"traf"|b"mvex"|b"trex"|b"mfra"|b"sidx"){return Err(Mp4Error::Unsupported);}
   out.push(B{kind,data:pos+header,end:pos+size});pos+=size;
  }
  Ok(out)
 }
 fn full_count(&mut self,b:B)->Result<u32>{
  let h:[u8;8]=self.read(b.data,b.end)?;
  if h[..4]!=[0;4]{return Err(Mp4Error::Unsupported);}
  let n=u32::from_be_bytes(h[4..8].try_into().unwrap());
  if n==0||n>MAX_ENTRIES{return Err(Mp4Error::Unsupported);}
  Ok(n)
 }
 fn count_table(&mut self,b:B,width:u64)->Result<u32>{
  let n=self.full_count(b)?;if b.bytes()!=8+u64::from(n)*width{return Err(Mp4Error::Invalid);}Ok(n)
 }
 fn self_contained_refs(&mut self,b:B)->Result<()>{
  let children=self.boxes(b.data,b.end)?;let dref=one(&children,b"dref")?;
  allowed(&children,&[*b"dref",*b"free",*b"skip"])?;
  let n=self.full_count(dref)?;
  let refs=self.boxes(dref.data+8,dref.end)?;
  if refs.len()!=n as usize{return Err(Mp4Error::Invalid);}
  for v in refs{if &v.kind!=b"url "||v.bytes()!=4||self.u32(v.data,v.end)?!=1{return Err(Mp4Error::Unsupported);}}
  Ok(())
 }
 fn timescale(&mut self,b:B)->Result<()>{
   let version=self.read::<1>(b.data,b.end)?[0];
   let (offset,minlen)=match (&b.kind,version){
    (b"mvhd",0)=>(12,100),(b"mvhd",1)=>(20,112),
    (b"mdhd",0)=>(12,24),(b"mdhd",1)=>(20,36),
    _=>return Err(Mp4Error::Unsupported)
   };
   if b.bytes()<minlen||self.u32(b.data+offset,b.end)?==0{return Err(Mp4Error::Invalid);}Ok(())
 }
 fn codec_children(&mut self,entries:&[B],expected:[u8;4],depth:u8)->Result<bool>{
  if depth>2{return Err(Mp4Error::Unsupported);}
  let mut config=false;
  for b in entries{
   if b.kind==expected{if b.bytes()==0{return Err(Mp4Error::Invalid);}if &b.kind==b"avcC"&&(b.bytes()<7||self.read::<1>(b.data,b.end)?[0]!=1){return Err(Mp4Error::Invalid);}config=true;}
   if &b.kind==b"wave"{
    let nested=self.boxes(b.data,b.end)?;
    config|=self.codec_children(&nested,expected,depth+1)?;
   }else if ![*b"avcC",*b"hvcC",*b"av1C",*b"vpcC",*b"esds",*b"dOps",*b"dac3",*b"dec3",*b"alac",*b"btrt",*b"pasp",*b"clap",*b"colr",*b"fiel",*b"chan",*b"gama",*b"free",*b"skip",*b"frma"].contains(&b.kind){
    return Err(Mp4Error::Unsupported);
   }
   if &b.kind==b"frma"{return Err(Mp4Error::Protected);}
  }
  Ok(config)
 }
 fn stsd(&mut self,b:B,video:bool)->Result<u32>{
  let n=self.full_count(b)?;if n>64{return Err(Mp4Error::Unsupported);}
  let entries=self.boxes(b.data+8,b.end)?;
  if n as usize!=entries.len(){return Err(Mp4Error::Invalid);}
  for e in entries{
   let (header,expected)=if video{(78,match &e.kind{
     b"avc1"|b"avc3"=>*b"avcC",b"hvc1"|b"hev1"=>*b"hvcC",b"av01"=>*b"av1C",b"vp08"|b"vp09"=>*b"vpcC",b"mp4v"=>*b"esds",_=>return Err(Mp4Error::Unsupported)
    })}else{(28,match &e.kind{
     b"mp4a"=>*b"esds",b"Opus"=>*b"dOps",b"ac-3"=>*b"dac3",b"ec-3"=>*b"dec3",b"alac"=>*b"alac",_=>return Err(Mp4Error::Unsupported)
    })};
   if e.bytes()<header{return Err(Mp4Error::Invalid);}
   let reference:[u8;2]=self.read(e.data+6,e.end)?;
   if u16::from_be_bytes(reference)!=1{return Err(Mp4Error::Unsupported);}
   if !video && self.read::<2>(e.data+8,e.end)?!=[0,0]{return Err(Mp4Error::Unsupported);}
   let nested=self.boxes(e.data+header,e.end)?;
   if !self.codec_children(&nested,expected,0)?{return Err(Mp4Error::Unsupported);}
  }
  Ok(n)
 }
 fn stsz(&mut self,b:B)->Result<Vec<u32>>{
  let h:[u8;12]=self.read(b.data,b.end)?;
  if h[..4]!=[0;4]{return Err(Mp4Error::Unsupported);}
  let fixed=u32::from_be_bytes(h[4..8].try_into().unwrap());
  let n=u32::from_be_bytes(h[8..12].try_into().unwrap());
  if n==0||n>MAX_ENTRIES{return Err(Mp4Error::Unsupported);}
  let mut sizes=Vec::with_capacity(n as usize);
  if fixed!=0{if b.bytes()!=12{return Err(Mp4Error::Invalid);}sizes.resize(n as usize,fixed);}
  else{
   if b.bytes()!=12+u64::from(n)*4{return Err(Mp4Error::Invalid);}
   self.r.seek(SeekFrom::Start(b.data+12))?;
   for i in 0..n{if i%4096==0{self.cancel()?;}let mut x=[0;4];self.r.read_exact(&mut x)?;let v=u32::from_be_bytes(x);if v==0{return Err(Mp4Error::Invalid);}sizes.push(v);}
  }
  Ok(sizes)
 }
 fn times(&mut self,b:B)->Result<u64>{
  let n=self.count_table(b,8)?;let mut sum=0u64;self.r.seek(SeekFrom::Start(b.data+8))?;
  for i in 0..n{if i%4096==0{self.cancel()?;}let mut v=[0;8];self.r.read_exact(&mut v)?;let c=u32::from_be_bytes(v[..4].try_into().unwrap());let d=u32::from_be_bytes(v[4..].try_into().unwrap());
   if c==0||d==0{return Err(Mp4Error::Invalid);}sum=sum.checked_add(u64::from(c)).ok_or(Mp4Error::Invalid)?;}
  Ok(sum)
 }
 fn offsets(&mut self,b:B)->Result<Vec<u64>>{
  let width=if &b.kind==b"stco"{4}else{8};let n=self.count_table(b,width)?;
  let mut offsets=Vec::with_capacity(n as usize);self.r.seek(SeekFrom::Start(b.data+8))?;
  for i in 0..n{if i%4096==0{self.cancel()?;}let v=if width==4{let mut b=[0;4];self.r.read_exact(&mut b)?;u64::from(u32::from_be_bytes(b))}else{let mut b=[0;8];self.r.read_exact(&mut b)?;u64::from_be_bytes(b)};offsets.push(v);}
  Ok(offsets)
 }
 fn chunks(&mut self,b:B,desc:u32,offsets:&[u64],sizes:&[u32],media:&[(u64,u64)])->Result<()>{
  let n=self.count_table(b,12)?;if n as usize>offsets.len(){return Err(Mp4Error::Invalid);}
  let mut groups=Vec::with_capacity(n as usize);self.r.seek(SeekFrom::Start(b.data+8))?;
  for i in 0..n{
   if i%4096==0{self.cancel()?;}let mut v=[0;12];self.r.read_exact(&mut v)?;
   let a=u32::from_be_bytes(v[..4].try_into().unwrap());let c=u32::from_be_bytes(v[4..8].try_into().unwrap());let d=u32::from_be_bytes(v[8..].try_into().unwrap());
   if a==0||a as usize>offsets.len()||c==0||d==0||d>desc||groups.last().is_some_and(|(p,_)|a<=*p){return Err(Mp4Error::Invalid);}
   groups.push((a,c));
  }
  if groups.first().map(|g|g.0)!=Some(1){return Err(Mp4Error::Invalid);}
  let mut index=0usize;let mut group=0usize;let mut prior_end=0;
  for (i,&offset) in offsets.iter().enumerate(){
   if i%4096==0{self.cancel()?;}
   if group+1<groups.len()&&groups[group+1].0 as usize==i+1{group+=1;}
   let end_index=index.checked_add(groups[group].1 as usize).filter(|v|*v<=sizes.len()).ok_or(Mp4Error::Invalid)?;
   let len=sizes[index..end_index].iter().map(|&v|u64::from(v)).sum::<u64>();
   let end=offset.checked_add(len).ok_or(Mp4Error::Invalid)?;
   if offset<prior_end||!media.iter().any(|&(a,b)|offset>=a&&end<=b){return Err(Mp4Error::Invalid);}
   prior_end=end;index=end_index;
  }
  if index!=sizes.len(){return Err(Mp4Error::Invalid);}Ok(())
 }
 fn track(&mut self,t:B,media:&[(u64,u64)])->Result<bool>{
  let a=self.boxes(t.data,t.end)?;one(&a,b"tkhd")?;
  allowed(&a,&[*b"tkhd",*b"mdia",*b"edts",*b"udta",*b"meta",*b"free",*b"skip",*b"tref"])?;
  let mdia=one(&a,b"mdia")?;let a=self.boxes(mdia.data,mdia.end)?;
  self.timescale(one(&a,b"mdhd")?)?;let h=one(&a,b"hdlr")?;let handler=self.read::<4>(h.data+8,h.end)?;
  let video=match &handler{b"vide"=>true,b"soun"=>false,_=>return Err(Mp4Error::Unsupported)};
  allowed(&a,&[*b"mdhd",*b"hdlr",*b"minf",*b"elng",*b"free",*b"skip"])?;
  let minf=one(&a,b"minf")?;let a=self.boxes(minf.data,minf.end)?;
  allowed(&a,&[*b"vmhd",*b"smhd",*b"nmhd",*b"dinf",*b"stbl",*b"free",*b"skip"])?;
  self.self_contained_refs(one(&a,b"dinf")?)?;
  let stbl=one(&a,b"stbl")?;let a=self.boxes(stbl.data,stbl.end)?;
  allowed(&a,&[*b"stsd",*b"stts",*b"stsc",*b"stsz",*b"stco",*b"co64",*b"ctts",*b"stss",*b"sdtp",*b"sgpd",*b"sbgp",*b"subs",*b"stsh",*b"stdp",*b"padb",*b"free",*b"skip"])?;
  for b in &a{
   if matches!(&b.kind,b"sgpd"|b"sbgp"){
    let group=self.read::<4>(b.data+4,b.end)?;
    if &group==b"seig"{return Err(Mp4Error::Protected);}
    if !matches!(&group,b"roll"|b"prol"|b"rap "|b"sync"){return Err(Mp4Error::Unsupported);}
   }
  }
  let desc=self.stsd(one(&a,b"stsd")?,video)?;
  let sizes=self.stsz(one(&a,b"stsz")?)?;
  if self.times(one(&a,b"stts")?)?!=sizes.len() as u64{return Err(Mp4Error::Invalid);}
  let stco:Vec<_>=a.iter().filter(|v|matches!(&v.kind,b"stco"|b"co64")).collect();
  if stco.len()!=1{return Err(Mp4Error::Invalid);}
  let offsets=self.offsets(*stco[0])?;
  self.chunks(one(&a,b"stsc")?,desc,&offsets,&sizes,media)?;
  Ok(video)
 }
}
fn one(list:&[B],kind:&[u8;4])->Result<B>{
 let mut i=list.iter().filter(|b|&b.kind==kind);let b=*i.next().ok_or(Mp4Error::Invalid)?;if i.next().is_some(){return Err(Mp4Error::Invalid);}Ok(b)
}
fn allowed(list:&[B],kinds:&[[u8;4]])->Result<()>{
 if list.iter().any(|b|!kinds.contains(&b.kind)){return Err(Mp4Error::Unsupported);}Ok(())
}
pub fn validate_clear_mp4<R:Read+Seek>(r:&mut R,file_len:u64,cancel:&AtomicBool)->Result<()>{
 if file_len<32{return Err(Mp4Error::Invalid);}
 let actual=r.seek(SeekFrom::End(0))?;if actual!=file_len{return Err(Mp4Error::Invalid);}
 let mut s=Scan{r,c:cancel,n:0};
 let top=s.boxes(0,file_len)?;
 if top.first().map(|b|b.kind)!=Some(*b"ftyp"){return Err(Mp4Error::Invalid);}
 let ftyp=one(&top,b"ftyp")?;if ftyp.bytes()<8||ftyp.bytes()%4!=0{return Err(Mp4Error::Invalid);}
 allowed(&top,&[*b"ftyp",*b"moov",*b"mdat",*b"free",*b"skip",*b"wide",*b"pdin"])?;
 let media:Vec<_>=top.iter().filter(|b|&b.kind==b"mdat"&&b.bytes()>0).map(|b|(b.data,b.end)).collect();
 if media.is_empty(){return Err(Mp4Error::Invalid);}
 let m=one(&top,b"moov")?;let a=s.boxes(m.data,m.end)?;
 s.timescale(one(&a,b"mvhd")?)?;allowed(&a,&[*b"mvhd",*b"trak",*b"udta",*b"meta",*b"iods",*b"free",*b"skip"])?;
 let mut video=false;let mut tracks=0;
 for b in a.iter().filter(|b|&b.kind==b"trak"){tracks+=1;if tracks>64{return Err(Mp4Error::Unsupported);}video|=s.track(*b,&media)?;}
 if !video{return Err(Mp4Error::Invalid);}s.cancel()
}
#[cfg(test)]
mod tests{
 use super::*;use std::io::Cursor;
 fn bx(k:&[u8;4],d:&[u8])->Vec<u8>{let mut b=((8+d.len())as u32).to_be_bytes().to_vec();b.extend(k);b.extend(d);b}
 #[test]fn rejects_required_metadata(){
  let clear=include_bytes!("../fixtures/silent.mp4");let cancel=AtomicBool::new(false);
  assert!(validate_clear_mp4(&mut Cursor::new(clear),clear.len() as u64,&cancel).is_ok());
  for key in [b"mvhd",b"mdhd",b"avcC"]{
   let mut b=clear.to_vec();let pos=b.windows(4).position(|v|v==key).unwrap()+4;
   if key==b"avcC"{b[pos]=0;}else{let off=if b[pos]==0{12}else{20};b[pos+off..pos+off+4].fill(0);}
   assert!(matches!(validate_clear_mp4(&mut Cursor::new(&b),b.len() as u64,&cancel),Err(Mp4Error::Invalid)),"{:?}",key);
  }
 }
 #[test]fn rejects_encryption_and_fragments(){let cancel=AtomicBool::new(false);for k in [b"pssh",b"moof",b"uuid"]{
   let mut b=bx(b"ftyp",b"isom0000");b.extend(bx(k,b"12345678"));b.extend(bx(b"mdat",b"abcdefghijklmnop"));let n=b.len()as u64;
   assert!(validate_clear_mp4(&mut Cursor::new(b),n,&cancel).is_err());}}
 #[test]fn rejects_fake_and_truncated(){let cancel=AtomicBool::new(false);let mut b=bx(b"ftyp",b"isom0000");b.extend(bx(b"mdat",b"abcdefghijklmnop"));let n=b.len()as u64;assert!(validate_clear_mp4(&mut Cursor::new(&b),n,&cancel).is_err());assert!(validate_clear_mp4(&mut Cursor::new(b),n-1,&cancel).is_err());}
}
