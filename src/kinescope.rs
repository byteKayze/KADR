//! Public direct-MP4 route documented by Kinescope (no page scrape or stream).
use crate::{checked_url,kinescope_host,resolver,Error,Result,is_local_fixture_url};
use url::Url;
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub struct Quality(u16);
pub const QUALITIES:[Quality;6]=[Quality(720),Quality(480),Quality(360),Quality(1080),Quality(1440),Quality(2160)];
impl Quality {
 pub fn parse(raw:&str)->Option<Self>{let n=raw.strip_suffix('p').unwrap_or(raw).parse::<u16>().ok()?;QUALITIES.iter().copied().find(|q|q.0==n)}
 pub fn pixels(self)->u16{self.0}
 pub fn label(self)->String{format!("{}p",self.0)}
}
#[derive(Clone)]
pub struct Share{id:String}
pub fn parse_share(raw:&str)->Option<Share>{
 let raw=raw.strip_prefix("https://kinescope.io/")?;
 // Only documented playback start time may be ignored; it does not restrict
 // which part of the asset the viewer can access. Never strip seek/duration,
 // auth parameters, fragments, mixed queries, embed paths or watermarks.
 let id=match raw.split_once('?'){
  None=>raw,
  Some((id,q))=>{
   let t=q.strip_prefix("t=")?;
   if t.is_empty() || t.len()>12 || !t.bytes().all(|b|b.is_ascii_digit()){return None;}
   id
  }
 };
 let id=id.strip_suffix('/').unwrap_or(id);
 let numeric=(1..=20).contains(&id.len())&&id.bytes().all(|b|b.is_ascii_digit());
 let opaque=(16..=64).contains(&id.len())&&id.bytes().all(|b|b.is_ascii_alphanumeric());
 let uuid=id.len()==36&&id.bytes().enumerate().all(|(i,b)|if matches!(i,8|13|18|23){b==b'-'}else{b.is_ascii_hexdigit()});
 if numeric||opaque||uuid{Some(Share{id:id.to_owned()})}else{None}
}
#[derive(Clone)]
pub(crate) struct Route{start:String,filename:String,fixture:bool}
impl Route{
 pub(crate) fn new(share:Share,quality:Quality)->Self{
  // Stable non-secret filename; do not print the source ID or redirect URL.
  let digest=share.id.bytes().fold(0xcbf29ce484222325u64,|h,b|(h^u64::from(b)).wrapping_mul(0x100000001b3));
  Self{start:format!("https://kinescope.io/{}/{}p",share.id,quality.0),filename:format!("Kinescope-{}p-{digest:016x}.mp4",quality.0),fixture:false}
 }
 pub(crate) fn fixture(raw:&str,quality:Quality)->Result<Self>{
  if !is_local_fixture_url(raw){return Err(Error::Input("Local test mode accepts literal loopback URLs only"));}
  checked_url(raw)?;
  Ok(Self{start:raw.into(),filename:format!("Kinescope-{}p-fixture.mp4",quality.0),fixture:true})
 }
 pub(crate) fn start(&self)->&str{&self.start}
 pub(crate) fn filename(&self)->&str{&self.filename}
 pub(crate) fn is_fixture(&self)->bool{self.fixture}
 pub(crate) fn validate(&self,next:&str,previous:&[String])->Result<Url>{
  if previous.len()>resolver::MAX_REDIRECTS||previous.iter().any(|u|u==next){return Err(Error::Input("Documented MP4 redirect loop or limit"));}
  let u=checked_url(next)?;
  if self.fixture{
   if !is_local_fixture_url(next)||u.origin()!=checked_url(&self.start)?.origin(){return Err(Error::Input("Local test redirect refused"));}
   return Ok(u);
  }
  if u.scheme()!="https"||!kinescope_host(&u){return Err(Error::Input("Documented MP4 redirect not on an official Kinescope domain"));}
  if previous.is_empty(){
   if next!=self.start{return Err(Error::Input("Invalid documented MP4 origin"));}
  }else{
   // Only the official CDN, not another watch page or even a different
   // Kinescope rendition. Reuse the strict general resolver URL grammar
   // (including manifest/segment, encoded-control and unsafe-port denial).
   let h=u.host_str().unwrap_or("");
   if !(h=="kinescopecdn.net"||h.ends_with(".kinescopecdn.net")){return Err(Error::Input("Documented MP4 redirect not on the official CDN"));}
   resolver::classify_official_link(next,true).map_err(crate::map_policy)?;
  }
  Ok(u)
 }
}
pub(crate) fn pick_quality<T>(mut probe:impl FnMut(Quality)->Result<T>)->Result<T>{
 for q in QUALITIES {
  match probe(q) {
   Ok(v)=>return Ok(v),
   Err(Error::DocumentedStatus(404))=>continue,
   Err(e)=>return Err(e),
  }
 }
 Err(Error::DocumentedStatus(404))
}
#[cfg(test)]mod tests{
 use super::*;
 #[test]fn auto_stops_at_first_available(){
  let mut seen=Vec::new();
  let selected=pick_quality(|q|{seen.push(q.pixels()); if q.pixels()==480{Ok(q.pixels())}else{Err(Error::DocumentedStatus(404))}}).unwrap();
  assert_eq!(selected,480);assert_eq!(seen,vec![720,480]);
 }
 #[test]fn auto_never_falls_back_on_denial_or_rate_limit(){
  for status in [401,403,429,500]{
   let mut seen=Vec::new();
   let result:Result<()> = pick_quality(|q|{seen.push(q.pixels());Err(Error::DocumentedStatus(status))});
   assert!(matches!(result,Err(Error::DocumentedStatus(v)) if v==status));assert_eq!(seen,vec![720]);
  }
 }
 #[test]fn auto_404_then_access_denied_stops(){
 let mut seen=Vec::new();let r:Result<()>=pick_quality(|q|{seen.push(q.pixels());Err(Error::DocumentedStatus(if q.pixels()==720{404}else{403}))});
 assert!(matches!(r,Err(Error::DocumentedStatus(403))));assert_eq!(seen,vec![720,480]);
 }
 #[test]fn auto_all_missing_bounded(){
 let mut n=0;let r:Result<()>=pick_quality(|_|{n+=1;Err(Error::DocumentedStatus(404))});assert!(matches!(r,Err(Error::DocumentedStatus(404))));assert_eq!(n,6);
 }
 #[test]fn auto_stops_on_malformed_or_protected_response(){
 for e in [Error::Unsupported,Error::InvalidMp4,Error::ProtectedMp4,Error::Changed,Error::DocumentedDns,Error::Cancelled] {
  let mut err=Some(e);let mut n=0;
  let r:Result<()>=pick_quality(|_|{n+=1;Err(err.take().unwrap())});assert!(r.is_err());assert_eq!(n,1);
 }
 }
 #[test]fn docs_quality_and_origin(){let s=parse_share("https://kinescope.io/SyntheticTestCaseExample12345").unwrap();let r=Route::new(s,QUALITIES[0]);assert_eq!(r.start(),"https://kinescope.io/SyntheticTestCaseExample12345/720p");assert!(!r.filename().contains("6pcAcd"));assert!(r.validate(r.start(),&[]).is_ok());assert!(Quality::parse("1440p").is_some());assert!(Quality::parse("999").is_none());}
 #[test]fn accepts_only_presentation_timestamp(){
 for u in ["https://kinescope.io/200744487?t=60","https://kinescope.io/200744487/","https://kinescope.io/200744487/?t=0"]{
  let share=parse_share(u).unwrap();
  assert_eq!(Route::new(share,QUALITIES[0]).start(),"https://kinescope.io/200744487/720p");
 }
 for u in ["https://kinescope.io/200744487?seek=60","https://kinescope.io/200744487?duration=30","https://kinescope.io/200744487?t=60&token=secret","https://kinescope.io/200744487?t=60&t=90","https://kinescope.io/embed/200744487","https://kinescope.io/200744487?t=60#x","https://kinescope.io/200744487?t=%36%30"]{assert!(parse_share(u).is_none(),"{u}");}
 }
 #[test]fn rejects_ambiguous_share(){for s in ["https://kinescope.io/embed","https://kinescope.io/abc?token=x","https://kinescope.io/123/720p","https://kinescope.io:443/123","http://kinescope.io/123","https://kinescope.io.evil.com/123","https://kinescope.io/123#x","https://kinescope.io/%31%32","https://x@kinescope.io/123"]{assert!(parse_share(s).is_none(),"{s}");}}
 #[test]fn redirect_gate(){let r=Route::new(parse_share("https://kinescope.io/200744487").unwrap(),QUALITIES[0]);let p=[r.start().into()];assert!(r.validate("https://edge-ams-1.kinescopecdn.net/a/opaque.mp4?token=synthetic",&p).is_ok());for s in ["https://kinescope.io/200744487/360p","https://evil-kinescopecdn.net/a.mp4","https://edge.kinescopecdn.net.evil.com/a.mp4","https://edge.kinescopecdn.net/a.m3u8","http://edge.kinescopecdn.net/a.mp4","https://edge.kinescopecdn.net:9000/a.mp4","https://edge.kinescopecdn.net/%2e%2e/a.mp4"]{assert!(r.validate(s,&p).is_err(),"{s}");}}
}
