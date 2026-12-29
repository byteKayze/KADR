//! Direct authorized-file transport. No HTML, HLS or DRM extraction.
use std::{
    fmt, fs, io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::Duration,
};
use url::Url;
use std::net::{IpAddr,SocketAddr,ToSocketAddrs};
pub mod resolver;
pub mod kinescope;
pub mod mp4;

#[derive(Clone)]
pub struct Variant { pub label: String, pub url: String, pub mime: String, pub bytes: Option<u64>, pub filename: String, pub require_attachment: bool, pub official_download: bool, documented: Option<DocState> }
impl fmt::Debug for Variant{
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.debug_struct("Variant").field("url",&"<redacted>").field("filename",&self.filename).field("mime",&self.mime).field("bytes",&self.bytes).finish()}
}
#[derive(Clone, Debug)]
pub struct Resolved { pub title: String, pub variants: Vec<Variant> }
#[derive(Clone, Copy, Debug)]
pub struct Progress { pub downloaded: u64, pub total: Option<u64> }
#[derive(Debug)]
pub struct Downloaded { pub path: PathBuf, pub bytes: u64 }
#[derive(Debug)]
pub enum Error { Input(&'static str), Network, Status(u16), DocumentedStatus(u16), DocumentedNetwork, DocumentedDns, ProtectedMp4, InvalidMp4, Unsupported, Cancelled, Changed, Exists, Io(io::Error) }
impl fmt::Display for Error {
    fn fmt(&self, f:&mut fmt::Formatter<'_>)->fmt::Result { match self {
        Self::Input(msg)=>write!(f,"{msg}"),
        Self::Network=>write!(f,"Network/TLS request failed (no credentials were sent)"),
        Self::Status(code)=>write!(f,"HTTP {code}: source did not authorize or provide a complete file"),
        Self::DocumentedStatus(code)=>write!(f,"Kinescope MP4 HTTP {code}: {}",match code{401|403=>"access denied; no bypass attempted",404=>"selected quality not available or file not public",429=>"server rate limit; stop and try later",_=>"documented direct MP4 unavailable"}),
        Self::DocumentedNetwork=>write!(f,"Official MP4 request timed out or failed (TLS/connection); no completed file saved"),
        Self::DocumentedDns=>write!(f,"Official MP4 DNS lookup failed or returned an address outside the permitted network policy; no completed file saved"),
        Self::ProtectedMp4=>write!(f,"MP4 contains protection/encryption signaling; no file saved and no bypass attempted"),
        Self::InvalidMp4=>write!(f,"MP4 is malformed, incomplete, fragmented or has unsupported container/track structure; no file saved"),
        Self::Unsupported=>write!(f,"Not a direct MP4, MOV, WebM, MKV or AVI file; use an official download link"),
        Self::Cancelled=>write!(f,"Cancelled; no completed file saved"),
        Self::Changed=>write!(f,"Source changed or provided inconsistent length"),
        Self::Exists=>write!(f,"Output already exists; choose a different folder (never overwritten)"),
        Self::Io(e)=>write!(f,"File/transfer I/O: {e}"),
    }}
}
impl std::error::Error for Error {}
impl From<io::Error> for Error { fn from(e:io::Error)->Self { Self::Io(e) } }
pub type Result<T> = std::result::Result<T,Error>;
#[derive(Clone)]
struct DocState {route:kinescope::Route, final_path:String, ranges:bool, validators:Validators}
#[derive(Clone)]
struct Validators{etag:Option<String>,modified:Option<String>}
impl Validators{
 fn read(r:&ureq::Response)->Result<Self>{Ok(Self{etag:validated_header(r,"ETag")?,modified:validated_header(r,"Last-Modified")?})}
 fn accept(&mut self,other:Self)->Result<()>{
    fn merge(old:&mut Option<String>,new:Option<String>)->Result<()>{
        if old.as_ref().is_some_and(|s|Some(s)!=new.as_ref()){return Err(Error::Changed);}
        if old.is_none(){*old=new;} Ok(())
    }
    merge(&mut self.etag,other.etag)?;merge(&mut self.modified,other.modified)
 }
 // Only a syntactically valid strong ETag proves representation identity for
 // range reassembly. Weak tags and date-only validators are never sufficient.
 fn if_range(&self)->Option<&str>{
    self.etag.as_deref().filter(|s|{
        let b=s.as_bytes();
        b.len()>=2 && b[0]==b'"' && b[b.len()-1]==b'"' &&
        b[1..b.len()-1].iter().all(|c|*c==0x21 || (0x23..=0x7e).contains(c))
    })
 }
}
#[derive(Clone,Copy)] struct RangeSpec{start:u64,end:u64,total:u64}
impl RangeSpec { fn len(self)->u64{self.end-self.start+1} fn header(self)->String{format!("bytes={}-{}",self.start,self.end)}
 fn content_range(self)->String{format!("bytes {}-{}/{}",self.start,self.end,self.total)} }
pub struct Loader { agent: ureq::Agent, documented_agent: ureq::Agent, local_test: bool }
impl Loader {
    pub fn new()->Result<Self>{Self::build(false)}
    pub fn local_test()->Result<Self>{Self::build(true)}
    fn build(local_test:bool)->Result<Self> {
        let tls=native_tls::TlsConnector::new().map_err(|_|Error::Network)?;
        let tls=Arc::new(tls);
        let make_agent=|documented:bool|ureq::AgentBuilder::new().tls_connector(tls.clone()).redirects(0)
            .try_proxy_from_env(false).resolver(move |netloc:&str| resolve_dns(netloc,local_test,documented))
            .timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(10))
            .timeout_write(Duration::from_secs(10)).user_agent("DirectVideo/0.1").build();
        let agent=make_agent(false);let documented_agent=make_agent(true);
        Ok(Self{agent,documented_agent,local_test})
    }
    fn request(&self, raw:&str, probe:bool, official:bool, require_attachment:bool, cancel:&AtomicBool)->Result<(ureq::Response,Url,bool)> {
        let mut current=checked_url(raw)?;
        let fixture=is_local_fixture_url(raw);
        if fixture!=self.local_test {return Err(Error::Input(if self.local_test{"Local test mode accepts literal loopback URLs only"}else{"Local fixtures require the explicit --local-test switch"}));}
        let initial_origin=current.origin();
        let candidate=if fixture{None}else{Some(policy_candidate(raw,official)?)};
        let mut current_text=raw.to_owned();
        let mut previous:Vec<String>=Vec::new();
        let mut attachment=require_attachment||official||kinescope_host(&current);
        for _ in 0..=resolver::MAX_REDIRECTS {
            check_cancel(cancel)?;
            let mut req=self.agent.get(&current_text).set("Accept-Encoding","identity");
            // Production policy accepts complete 200 responses only. Probe still
            // reads only the first 12 bytes, dropping the body. Range is fixture-only.
            if fixture&&probe { req=req.set("Range","bytes=0-63"); }
            let response=match req.call() {
                Ok(r)=>r,
                Err(ureq::Error::Status(_,r))=>r,
                Err(_)=>return Err(if cancel.load(Ordering::Relaxed){Error::Cancelled}else{Error::Network}),
            };
            let code=response.status();
            if matches!(code,301|302|303|307|308) {
                let location=single_header(&response,"Location")?.ok_or(Error::Status(code))?;
                let next_text=absolute_redirect(&current,location)?;
                let next=checked_url(&next_text)?;
                previous.push(current_text);
                if let Some(ref c)=candidate{
                    let prior:Vec<_>=previous.iter().map(String::as_str).collect();
                    resolver::validate_redirect(c,&prior,&next_text).map_err(map_policy)?;
                }else if !is_local_fixture_url(&next_text)||next.origin()!=initial_origin{
                    return Err(Error::Input("Local test redirect refused"));
                }
                if previous.len()>resolver::MAX_REDIRECTS{return Err(Error::Input("Too many redirects"));}
                attachment|=kinescope_host(&next);
                current=next;
                current_text=next_text;
                continue;
            }
            if code!=200 && !(fixture&&probe&&code==206){return Err(Error::Status(code));}
            let mime=single_header(&response,"Content-Type")?.ok_or(Error::Unsupported)?;
            let disp=single_header(&response,"Content-Disposition")?;
            let len=response_length(&response)?;
            if len.is_some_and(|n|n>resolver::MAX_VIDEO_BYTES){return Err(Error::Input("Video exceeds 8 GiB size limit"));}
            if let Some(ref c)=candidate{
                let prior:Vec<_>=previous.iter().map(String::as_str).collect();
                resolver::validate_response(c,&prior,&current_text,mime,disp,code,len).map_err(map_policy)?;
                // Preserve origin's attachment requirement across changed redirects.
            }
            if attachment&&!strict_attachment(disp){return Err(Error::Input("Official downloadable attachment is required"));}
            return Ok((response,current,attachment));
        }
        Err(Error::Input("Too many redirects"))
    }
    // Separate documented route: only exact owned/authorized share IDs + an
    // official quality; never alter the generic Kinescope attachment policy.
    fn request_documented(&self, route:&kinescope::Route, head:bool, range:Option<RangeSpec>, if_range:Option<&str>, cancel:&AtomicBool)->Result<(ureq::Response,String)>{
        if self.local_test!=route.is_fixture(){return Err(Error::Input("Documented route and fixture mode mismatch"));}
        let mut current_text=route.start().to_owned();
        let mut previous:Vec<String>=Vec::new();
        for _ in 0..=resolver::MAX_REDIRECTS{
            check_cancel(cancel)?;
            let current=route.validate(&current_text,&previous)?;
            let mut req=self.documented_agent.request(if head{"HEAD"}else{"GET"},&current_text).set("Accept-Encoding","identity");
            if let Some(q)=range{req=req.set("Range",&q.header());if let Some(v)=if_range{req=req.set("If-Range",v);}}
            let r=match req.call(){Ok(r)=>r,Err(ureq::Error::Status(_,r))=>r,Err(ureq::Error::Transport(t))=>return Err(if cancel.load(Ordering::Relaxed){Error::Cancelled}else if t.kind()==ureq::ErrorKind::Dns{Error::DocumentedDns}else{Error::DocumentedNetwork})};
            let code=r.status();
            if matches!(code,301|302|303|307|308){
                let location=single_header(&r,"Location")?.ok_or(Error::DocumentedStatus(code))?;
                let next=absolute_redirect(&current,location)?;
                previous.push(current_text);
                route.validate(&next,&previous)?; // before contacting the target
                current_text=next;continue;
            }
            let expected_status=if range.is_some(){206}else{200};
            if code!=expected_status{if range.is_some()&&code==200{return Err(Error::Input("Server ignored exact Range; no data appended"));}return Err(Error::DocumentedStatus(code));}
            let mime=single_header(&r,"Content-Type")?.ok_or(Error::Unsupported)?;
            if !mime.trim().eq_ignore_ascii_case("video/mp4"){return Err(Error::Unsupported);}
            let cr=single_header(&r,"Content-Range")?;
            if let Some(q)=range {if cr!=Some(q.content_range().as_str()){return Err(Error::Changed);}}
            else if cr.is_some(){return Err(Error::Changed);}
            if single_header(&r,"Content-Encoding")?.is_some_and(|s|!s.trim().eq_ignore_ascii_case("identity")){return Err(Error::Unsupported);}
            let disp=single_header(&r,"Content-Disposition")?;
            if !documented_disposition(disp){return Err(Error::Unsupported);}
            let len=response_length(&r)?;
            if let Some(q)=range{if len!=Some(q.len()){return Err(Error::Changed);}}
            if len==Some(0){return Err(Error::InvalidMp4);}
            if len.is_some_and(|n|n>resolver::MAX_VIDEO_BYTES){return Err(Error::Input("Video exceeds 8 GiB size limit"));}
            return Ok((r,current.path().to_owned()));
        }
        Err(Error::Input("Documented MP4 redirect limit"))
    }
    pub fn resolve_kinescope_mp4(&self, share_or_fixture:&str, quality:kinescope::Quality, authorized:bool, cancel:&AtomicBool)->Result<Resolved>{
        if !authorized{return Err(Error::Input("Confirm ownership or permission to download this video"));}
        let route=if self.local_test{kinescope::Route::fixture(share_or_fixture,quality)?}
            else{kinescope::Route::new(kinescope::parse_share(share_or_fixture).ok_or(Error::Input("Enter an exact public Kinescope share URL (only optional playback t=seconds is supported)"))?,quality)};
        let (response,final_path)=self.request_documented(&route,true,None,None,cancel)?;
        let bytes=response_length(&response)?;
        let validators=Validators::read(&response)?;
        let ranges=bytes.is_some()&&single_header(&response,"Accept-Ranges")?.is_some_and(|s|s.trim().eq_ignore_ascii_case("bytes"))
            && validators.if_range().is_some();
        let name=route.filename().to_owned();
        Ok(Resolved{title:name.clone(),variants:vec![Variant{label:format!("{} - official MP4",quality.label()),url:route.start().into(),mime:"video/mp4".into(),bytes,filename:name,require_attachment:false,official_download:false,documented:Some(DocState{route,final_path,ranges,validators})}]})
    }
    pub fn resolve_kinescope_auto(&self, share_or_fixture:&str, authorized:bool, cancel:&AtomicBool)->Result<Resolved>{
        if self.local_test {
            // With explicit fixture mode, a trailing slash represents a
            // controlled fixture basename, allowing full quality fallback QA.
            if share_or_fixture.ends_with('/') && is_local_fixture_url(share_or_fixture) {
                return kinescope::pick_quality(|q| self.resolve_kinescope_mp4(&format!("{share_or_fixture}{}",q.label()),q,authorized,cancel));
            }
            return self.resolve_kinescope_mp4(share_or_fixture,kinescope::QUALITIES[0],authorized,cancel);
        }
        kinescope::pick_quality(|q| self.resolve_kinescope_mp4(share_or_fixture,q,authorized,cancel))
    }
    pub fn resolve(&self, raw:&str, cancel:&AtomicBool)->Result<Resolved>{
        self.resolve_with_policy(raw,false,cancel)
    }
    pub fn resolve_with_policy(&self, raw:&str, require_attachment:bool, cancel:&AtomicBool)->Result<Resolved>{
        let (r,final_url,attachment)=self.request(raw,true,require_attachment,require_attachment,cancel)?;
        let status=r.status();
        let ct=content_type(&r);
        let size=if status==206 {
            range_total(r.header("Content-Range").ok_or(Error::Changed)?)?
        }else{ response_length(&r)? };
        if size.is_some_and(|n|n>resolver::MAX_VIDEO_BYTES){return Err(Error::Input("Video exceeds 8 GiB size limit"));}
        let mut reader=r.into_reader();
        let mut head=[0u8;12];
        reader.read_exact(&mut head).map_err(|e|if cancel.load(Ordering::Relaxed){Error::Cancelled}else if e.kind()==io::ErrorKind::UnexpectedEof{Error::Unsupported}else{Error::Network})?;
        check_cancel(cancel)?;
        let (mime,ext)=classify(&head,&ct,&final_url)?;
        let name=filename(&final_url,ext);
        Ok(Resolved{title:name.clone(),variants:vec![Variant{label:"Authorized original".into(),url:raw.into(),mime:mime.into(),bytes:size,filename:name,require_attachment:attachment,official_download:require_attachment,documented:None}]})
    }
    fn download_documented(&self,variant:&Variant,doc:&DocState,dest:&Path,cancel:&AtomicBool,mut progress:impl FnMut(Progress))->Result<Downloaded>{
        if variant.filename!=doc.route.filename(){return Err(Error::Changed);}
        let target=dest.join(doc.route.filename());
        if fs::symlink_metadata(&target).is_ok(){return Err(Error::Exists);}
        check_cancel(cancel)?;
        let mut temp=tempfile::Builder::new().prefix(".directvideo-").suffix(".part").tempfile_in(dest)?;
        let mut done=0u64;let mut total=variant.bytes;let mut validators=doc.validators.clone();
        let mut buf=vec![0u8;256*1024];let mut signature=Vec::with_capacity(12);
        const CHUNK:u64=64*1024*1024;
        let mut retries=0u32;let mut consecutive=0u32;
        progress(Progress{downloaded:0,total});
        loop{
            check_cancel(cancel)?;
            if let Some(t)=total{if done==t{break;}if done>t{return Err(Error::Changed);}}
            let range=if doc.ranges{let t=total.ok_or(Error::Changed)?;Some(RangeSpec{start:done,end:((done/CHUNK+1)*CHUNK).min(t)-1,total:t})}else{None};
            if range.is_some()&&validators.if_range().is_none(){return Err(Error::Changed);}
            let request=self.request_documented(&doc.route,false,range,if range.is_some(){validators.if_range()}else{None},cancel);
            let (response,path)=match request{
                Ok(v)=>v,
                Err(e) if range.is_some()&&matches!(e,Error::DocumentedNetwork|Error::DocumentedStatus(500|502|503|504))&&retries<12&&consecutive<3=>{retries+=1;consecutive+=1;continue;}
                Err(e)=>return Err(e),
            };
            if path!=doc.final_path{return Err(Error::Changed);}
            validators.accept(Validators::read(&response)?)?;
            let len=response_length(&response)?;
            if range.is_none(){
                if let(Some(a),Some(b))=(total,len){if a!=b{return Err(Error::Changed);}}
                if total.is_none(){total=len;}
            }
            let expected=range.map(|q|q.end+1).or(total);
            let mut reader=response.into_reader();
            let mut disconnected=false;
            loop{
                check_cancel(cancel)?;
                let n=match reader.read(&mut buf){
                    Ok(n)=>n,
                    Err(e) if e.kind()==io::ErrorKind::Interrupted=>{check_cancel(cancel)?;continue;}
                    Err(_)=>{check_cancel(cancel)?;disconnected=true;break;}
                };
                if n==0{break;}
                let new=done.checked_add(n as u64).ok_or(Error::Changed)?;
                if new>resolver::MAX_VIDEO_BYTES||expected.is_some_and(|t|new>t){return Err(Error::Changed);}
                if signature.len()<12{
                    let need=(12-signature.len()).min(n);signature.extend_from_slice(&buf[..need]);
                    if signature.len()==12&&&signature[4..8]!=b"ftyp"{return Err(Error::InvalidMp4);}
                }
                check_cancel(cancel)?;temp.write_all(&buf[..n])?;done=new;progress(Progress{downloaded:done,total});
            }
            if expected.is_some_and(|t|done<t)||disconnected&&expected.is_none(){
                if range.is_some()&&retries<12&&consecutive<3{retries+=1;consecutive+=1;continue;}
                return Err(Error::DocumentedNetwork);
            }
            if disconnected&&range.is_none(){return Err(Error::DocumentedNetwork);}
            if range.is_none(){break;}
            consecutive=0;
        }
        if signature.len()!=12||!total.is_none_or(|t|t==done){return Err(Error::InvalidMp4);}
        check_cancel(cancel)?;
        validate_mp4(temp.as_file_mut(),done,cancel)?;
        temp.as_file().sync_all()?;check_cancel(cancel)?;
        temp.persist_noclobber(&target).map_err(|e|if e.error.kind()==io::ErrorKind::AlreadyExists{Error::Exists}else{Error::Io(e.error)})?;
        Ok(Downloaded{path:target,bytes:done})
    }
    pub fn download(&self, variant:&Variant, dest:&Path, cancel:&AtomicBool, mut progress:impl FnMut(Progress))->Result<Downloaded>{
        if !dest.is_dir(){return Err(Error::Input("Output folder must exist"));}
        if let Some(doc)=&variant.documented{return self.download_documented(variant,doc,dest,cancel,progress);}
        let (r,final_url,_)=self.request(&variant.url,false,variant.official_download,variant.require_attachment,cancel)?;
        let ct=content_type(&r);
        let total=response_length(&r)?;
        if let (Some(a),Some(b))=(variant.bytes,total) {if a!=b{return Err(Error::Changed);}}
        if r.header("Content-Range").is_some(){return Err(Error::Changed);}
        let mut reader=r.into_reader();
        let mut head=[0u8;12];
        reader.read_exact(&mut head).map_err(|e|if cancel.load(Ordering::Relaxed){Error::Cancelled}else if e.kind()==io::ErrorKind::UnexpectedEof{Error::Unsupported}else{Error::Io(e)})?;
        let (mime,ext)=classify(&head,&ct,&final_url)?;
        if mime!=variant.mime{return Err(Error::Changed);}
        // Never allow a server-supplied filename or path to control output location.
        let name=filename(&final_url,ext);
        if name!=variant.filename{return Err(Error::Changed);}
        let target=dest.join(name);
        if fs::symlink_metadata(&target).is_ok(){return Err(Error::Exists);}
        check_cancel(cancel)?;
        let mut temp=tempfile::Builder::new().prefix(".directvideo-").suffix(".part").tempfile_in(dest)?;
        progress(Progress{downloaded:0,total});
        check_cancel(cancel)?;
        temp.write_all(&head)?;
        let mut done=12_u64;
        progress(Progress{downloaded:done,total});
        let mut buf=vec![0u8;256*1024];
        loop {
            check_cancel(cancel)?;
            let n=match reader.read(&mut buf) {
                Ok(n)=>n,
                Err(e) if e.kind()==io::ErrorKind::Interrupted => { check_cancel(cancel)?; continue; },
                Err(_)=>return Err(if cancel.load(Ordering::Relaxed){Error::Cancelled}else{Error::Network}),
            };
            if n==0{break;}
            done=done.checked_add(n as u64).ok_or(Error::Changed)?;
            if done>resolver::MAX_VIDEO_BYTES{return Err(Error::Input("Video exceeds 8 GiB size limit"));}
            if total.is_some_and(|t|done>t){return Err(Error::Changed);}
            check_cancel(cancel)?;
            temp.write_all(&buf[..n])?;
            progress(Progress{downloaded:done,total});
        }
        if total.is_some_and(|t|t!=done) || variant.bytes.is_some_and(|t|t!=done) {return Err(Error::Changed);}
        check_cancel(cancel)?;
        // A valid magic prefix and HTTP length do not establish that an MP4
        // is playable or clear. Apply the same fail-closed validator to all
        // MP4 downloads before publishing the temporary file.
        if mime=="video/mp4" {validate_mp4(temp.as_file_mut(),done,cancel)?;}
        temp.as_file().sync_all()?;
        check_cancel(cancel)?;
        temp.persist_noclobber(&target).map_err(|e|if e.error.kind()==io::ErrorKind::AlreadyExists{Error::Exists}else{Error::Io(e.error)})?;
        Ok(Downloaded{path:target,bytes:done})
    }
}
fn validate_mp4(file:&mut fs::File,bytes:u64,cancel:&AtomicBool)->Result<()> {
    mp4::validate_clear_mp4(file,bytes,cancel).map_err(|e|match e{
        mp4::Mp4Error::Protected=>Error::ProtectedMp4,
        mp4::Mp4Error::Cancelled=>Error::Cancelled,
        mp4::Mp4Error::Io(e)=>Error::Io(e),
        mp4::Mp4Error::Invalid|mp4::Mp4Error::Unsupported=>Error::InvalidMp4,
    })
}
fn map_policy(e:resolver::ResolveError)->Error{
    use resolver::ResolveError::*;
    match e{
        InvalidUrl=>Error::Input("Invalid direct download URL"),
        AuthorizationRequired=>Error::Input("Authorization required"),
        RequiresOfficialDownload=>Error::Input("Official downloadable attachment is required; use the owner's Download button"),
        AttachmentRequired=>Error::Input("Official downloadable attachment is required"),
        UnsupportedManifest|NotVideo=>Error::Unsupported,
        RedirectDenied=>Error::Input("Redirect refused"),
        HttpStatus|EmptyResponse=>Error::Changed,
        SizeLimit=>Error::Input("Video exceeds 8 GiB size limit"),
    }
}
fn policy_candidate(raw:&str, official:bool)->Result<resolver::Candidate>{
    (if official{resolver::classify_official_link(raw,true)}else{resolver::classify(raw,true)}).map_err(map_policy)
}
pub fn can_use_official_link(raw:&str)->bool{resolver::classify_official_link(raw,true).is_ok()}
fn single_header<'a>(r:&'a ureq::Response,name:&str)->Result<Option<&'a str>>{
    let values=r.all(name);
    if values.len()>1{return Err(Error::Input("Ambiguous duplicate response header"));}
    Ok(values.first().copied())
}
fn strict_attachment(d:Option<&str>)->bool{
    const URL:&str="https://media.example.com/video.mp4";
    let Ok(c)=resolver::classify_official_link(URL,true)else{return false;};
    resolver::validate_response(&c,&[],URL,"video/mp4",d,200,Some(12)).is_ok()
}
fn validated_header(r:&ureq::Response,name:&str)->Result<Option<String>>{
    single_header(r,name)?.map(|s|if s.len()>512||!s.is_ascii()||s.bytes().any(|b|b<32||b==127){Err(Error::Changed)}else{Ok(s.to_owned())}).transpose()
}
fn documented_disposition(d:Option<&str>)->bool{
    let Some(s)=d else{return true;};
    if s.len()>4096||!s.is_ascii()||s.bytes().any(|b|b<32||b==127){return false;}
    let trimmed=s.trim_start();
    let token_end=trimmed.find(';').unwrap_or(trimmed.len());
    let token=trimmed[..token_end].trim_end();
    if token.eq_ignore_ascii_case("inline"){
        let normalized=format!("attachment{}", &trimmed[token_end..]);
        strict_attachment(Some(&normalized))
    }else{strict_attachment(Some(s))}
}
fn absolute_redirect(base:&Url, raw:&str)->Result<String>{
    if raw.is_empty() || raw.chars().any(|c|c.is_control()||c.is_whitespace()||c=='\\'||c=='#'){return Err(Error::Input("Invalid redirect"));}
    if raw.starts_with("https://")||raw.starts_with("http://"){return Ok(raw.to_owned());}
    let path=raw.split('?').next().unwrap_or("").to_ascii_lowercase();
    if path.split('/').any(|p|p=="."||p=="..") || ["%2e","%2f","%25","%5c"].iter().any(|p|path.contains(p)){
        return Err(Error::Input("Ambiguous relative redirect"));
    }
    base.join(raw).map(|u|u.to_string()).map_err(|_|Error::Input("Invalid redirect"))
}
// Exact documented HTTPS route only: permit the OS tunnel's standardized
// benchmark/fake-IP address range for this fixed origin, while leaving its
// hostname, native certificate verification, redirect and CDN policy intact.
// Generic URLs never receive this exception; never permit LAN/loopback/etc.
fn permitted_dns_ip(netloc:&str,fixture:bool,documented:bool,ip:IpAddr)->bool{
 if fixture{return ip.is_loopback();}
 if public_ip(ip){return true;}
 documented && netloc=="kinescope.io:443" && matches!(ip,IpAddr::V4(a) if {let [x,y,_,_]=a.octets();x==198&&(y==18||y==19)})
}
fn resolve_dns(netloc:&str, fixture:bool,documented:bool)->io::Result<Vec<SocketAddr>>{
    let addresses:Vec<_>=netloc.to_socket_addrs()?.collect();
    if addresses.is_empty()||addresses.iter().any(|a|!permitted_dns_ip(netloc,fixture,documented,a.ip())){
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,"Non-public or unexpected fixture address"));
    }
    Ok(addresses)
}
fn public_ip(ip:IpAddr)->bool{match ip{
    IpAddr::V4(a)=>{
        let [x,y,z,_]=a.octets();
        !a.is_private()&&!a.is_loopback()&&!a.is_link_local()&&!a.is_multicast()&&!a.is_broadcast()&&!a.is_documentation()&&!a.is_unspecified()
            && x!=0&&x<224&&!(x==100&&(64..=127).contains(&y))&&!(x==192&&y==0&&z==0)&&!(x==192&&y==88&&z==99)&&!(x==198&&(y==18||y==19))
    }
    IpAddr::V6(a)=>{
        let s=a.segments();
        (s[0]&0xe000)==0x2000 && !(s[0]==0x2001 && (s[1]<=0x01ff||s[1]==0x0db8)) && s[0]!=0x2002 && s[0]!=0x3fff
    }
}}
fn kinescope_host(u:&Url)->bool{
    u.host_str().is_some_and(|h| ["kinescope.io","kinescope.com","kinescope.ru","kinescopecdn.net"].iter().any(|d|h==*d||h.ends_with(&format!(".{d}"))))
}
fn check_cancel(c:&AtomicBool)->Result<()> { if c.load(Ordering::Relaxed){Err(Error::Cancelled)}else{Ok(())} }
/// Deliberately narrow HTTP exception for explicitly local fixture servers.
pub fn is_local_fixture_url(raw:&str)->bool{
    let Some(rest)=raw.strip_prefix("http://").or_else(||raw.strip_prefix("https://")) else{return false;};
    if raw.chars().any(|c|c.is_control()||c.is_whitespace()){return false;}
    let authority=rest.split(['/', '?', '#']).next().unwrap_or("");
    let port=if let Some(s)=authority.strip_prefix("[::1]"){s}
        else if let Some(s)=authority.strip_prefix("127.0.0.1"){s}
        else if let Some(s)=authority.strip_prefix("localhost"){s}
        else{return false;};
    if !port.is_empty(){
        let Some(n)=port.strip_prefix(':') else{return false;};
        if n.is_empty() || !n.bytes().all(|b|b.is_ascii_digit()) || n.parse::<u16>().ok().filter(|v|*v>0).is_none(){return false;}
    }
    let Ok(u)=Url::parse(raw) else{return false;};
    matches!(u.scheme(),"http"|"https") && u.username().is_empty() && u.password().is_none()
        && u.fragment().is_none() && matches!(u.host_str(),Some("localhost"|"127.0.0.1"|"[::1]"))
}
fn checked_url(raw:&str)->Result<Url>{
    if raw.len()>8192{return Err(Error::Input("URL too long"));}
    if raw.chars().any(|c|c.is_control()||c.is_whitespace()){return Err(Error::Input("URL contains whitespace or controls"));}
    let u=Url::parse(raw).map_err(|_|Error::Input("Enter a valid direct URL"))?;
    if !u.username().is_empty()||u.password().is_some(){return Err(Error::Input("Credentials in URL are not accepted"));}
    if u.host_str().is_none(){return Err(Error::Input("Missing hostname"));}
    let loopback=is_local_fixture_url(raw);
    if u.scheme()!="https" && !loopback{return Err(Error::Input("HTTPS required (HTTP only for localhost fixtures)"));}
    if u.fragment().is_some(){return Err(Error::Input("URL fragments are not accepted"));}
    let path=u.path().to_ascii_lowercase();
    if [".m3u8",".m3u",".mpd"].iter().any(|ext|path.ends_with(ext)){return Err(Error::Unsupported);}
    Ok(u)
}
fn content_type(response:&ureq::Response)->String{response.header("Content-Type").unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase()}
fn response_length(response:&ureq::Response)->Result<Option<u64>> {
    single_header(response,"Content-Length")?.map(|v|v.parse::<u64>().map_err(|_|Error::Changed)).transpose()
}
fn range_total(raw:&str)->Result<Option<u64>> {
    let v=raw.strip_prefix("bytes 0-").ok_or(Error::Changed)?;
    let (end,total)=v.split_once('/').ok_or(Error::Changed)?;
    let end=end.parse::<u64>().map_err(|_|Error::Changed)?;
    if total=="*"{return Ok(None);}
    let total=total.parse::<u64>().map_err(|_|Error::Changed)?;
    if total<=end || total<12{return Err(Error::Changed);}
    Ok(Some(total))
}
fn classify(head:&[u8;12], ct:&str, u:&Url)->Result<(&'static str,&'static str)>{
    let ebml=head[..4]==[0x1a,0x45,0xdf,0xa3];
    let iso=&head[4..8]==b"ftyp";
    let avi=&head[..4]==b"RIFF" && &head[8..12]==b"AVI ";
    if !iso && !ebml && !avi{return Err(Error::Unsupported);}
    let path=u.path().to_ascii_lowercase();
    let generic=matches!(ct,""|"application/octet-stream"|"binary/octet-stream");
    let (mime,ext)=if ebml && (ct=="video/webm" || (generic&&path.ends_with(".webm"))){("video/webm","webm")}
        else if iso && (ct=="video/quicktime" || (generic&&path.ends_with(".mov"))){("video/quicktime","mov")}
        else if iso && (matches!(ct,"video/mp4"|"video/x-m4v") || (generic&&(path.ends_with(".mp4")||path.ends_with(".m4v")))){("video/mp4","mp4")}
        else if ebml && (ct=="video/x-matroska" || (generic&&path.ends_with(".mkv"))){("video/x-matroska","mkv")}
        else if avi && (matches!(ct,"video/x-msvideo"|"video/avi"|"video/msvideo") || (generic&&path.ends_with(".avi"))){("video/x-msvideo","avi")}
        else{return Err(Error::Unsupported)};
    Ok((mime,ext))
}
fn filename(u:&Url,ext:&str)->String{
    let raw=u.path_segments().and_then(|mut s|s.next_back()).unwrap_or("video");
    let stem=raw.rsplit_once('.').map(|(a,_)|a).unwrap_or(raw);
    let mut clean:String=stem.chars().take(80).map(|c|if c.is_ascii_alphanumeric()||matches!(c,'-'|'_'){c}else{'_'}).collect();
    if clean.is_empty() || clean.chars().all(|c|c=='_'){clean="video".into();}
    let up=clean.to_ascii_uppercase();
    if matches!(up.as_str(),"CON"|"PRN"|"AUX"|"NUL") || (up.len()==4&&(up.starts_with("COM")||up.starts_with("LPT"))&&up.as_bytes()[3].is_ascii_digit()) {clean.insert_str(0,"video_");}
    format!("{clean}.{ext}")
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn only_strong_etag_can_authorize_range(){
        for raw in [None,Some("W/\"same\""),Some("unquoted"),Some("\"bad space\""),Some("\"bad\"quote\"")] {
            let v=Validators{etag:raw.map(str::to_owned),modified:Some("Fri, 25 Dec 2026 10:00:00 GMT".into())};assert!(v.if_range().is_none(),"{raw:?}");
        }
        let v=Validators{etag:Some("\"strong-123\"".into()),modified:None};assert_eq!(v.if_range(),Some("\"strong-123\""));
    }
    #[test]fn safe_names(){for (raw,name) in [("https://a.org/CON.mp4","video_CON.mp4"),("https://a.org/a%2Fb.mp4","a_2Fb.mp4"),("https://a.org/","video.mp4"),("https://a.org/a.mp4?token=secret","a.mp4")]{
        assert_eq!(filename(&Url::parse(raw).unwrap(),"mp4"),name);}}
    #[test]fn urls(){assert!(checked_url("https://a.example/video.mp4?secret=x").is_ok());
        for s in ["file:///etc/passwd","ftp://a.example/x","http://a.example/x","https://u:p@a.example/x","https://a.example/x#fragment"]{assert!(checked_url(s).is_err());}}
    #[test]fn share_page_policy_rejects_without_network(){assert!(matches!(policy_candidate("https://kinescope.io/SyntheticTestCaseExample12345",false),Err(Error::Input(_))));}
    #[test]fn literal_local_only(){
        for u in ["http://localhost:8080/a.mp4","http://127.0.0.1/a.mp4","http://[::1]:65535/a.mp4"]{assert!(is_local_fixture_url(u));}
        for u in ["http://localhost.evil/a.mp4","http://127.0.0.1.evil/a.mp4","http://localhost@evil/a.mp4","http://evil@localhost/a.mp4","http://127.1/a.mp4","http://127.0.0.1:/a.mp4","http://localhost:0/a.mp4","http://localhost:65536/a.mp4","http://localhost:abc/a.mp4","http://localhost/a.mp4#x","http://[::1].evil/a.mp4","http://localhost\\@evil/a.mp4"]{
            assert!(!is_local_fixture_url(u),"{u}");assert!(checked_url(u).is_err(),"{u}");
        }
    }
    #[test]fn public_address_gate(){
        for ip in ["127.0.0.1","10.0.0.1","192.168.1.1","169.254.169.254","100.64.0.1","198.18.0.1","192.0.0.1","::1","fc00::1","::ffff:127.0.0.1","2001:db8::1","2002::1"]{assert!(!public_ip(ip.parse().unwrap()),"{ip}");}
        for ip in ["8.8.8.8","1.1.1.1","2606:4700:4700::1111"]{assert!(public_ip(ip.parse().unwrap()),"{ip}");}
    }
    #[test]fn exact_documented_origin_fake_ip_only(){
        let fake:IpAddr="198.18.1.2".parse().unwrap();
        assert!(permitted_dns_ip("kinescope.io:443",false,true,fake));
        assert!(permitted_dns_ip("kinescope.io:443",false,true,"198.19.255.255".parse().unwrap()));
        assert!(!permitted_dns_ip("kinescope.io:443",false,false,fake));
        for n in ["kinescope.io:80","evil.example:443","kinescope.io.evil:443","edge.kinescopecdn.net:443","localhost:443","198.18.1.2:443"]{
         assert!(!permitted_dns_ip(n,false,true,fake),"{n}");
        }
        for n in ["10.0.0.1","127.0.0.1","192.168.1.1","169.254.1.1","100.64.0.1","::1","fc00::1","::ffff:198.18.1.2"]{
         assert!(!permitted_dns_ip("kinescope.io:443",false,true,n.parse().unwrap()),"{n}");
        }
        assert!(!permitted_dns_ip("kinescope.io:443",true,true,fake));
        assert!(permitted_dns_ip("edge.kinescopecdn.net:443",false,true,"1.1.1.1".parse().unwrap()));
    }
    #[test]fn documented_disposition_strict(){assert!(documented_disposition(None));assert!(documented_disposition(Some("inline; filename=\"file.mp4\"")));assert!(documented_disposition(Some("attachment; filename=file.mp4")));assert!(!documented_disposition(Some("inline, attachment")));assert!(!documented_disposition(Some("inline; broken")));}
    #[test]fn no_manifest(){assert!(matches!(checked_url("https://example.test/a.m3u8"),Err(Error::Unsupported)));}
    #[test]fn range_checks(){assert_eq!(range_total("bytes 0-63/4096").unwrap(),Some(4096)); assert!(range_total("bytes 10-63/4096").is_err());assert!(range_total("bytes 0-63/63").is_err());}
}
