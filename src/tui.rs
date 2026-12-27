//! Dependency-free ASCII UX. No network, file creation, or permission decisions here.
use std::{io::{self, BufRead, IsTerminal, Write}, path::Path, time::{Duration, Instant}};

const RESET: &str = "\x1b[0m";
const CYAN: &str = "\x1b[1;96m";
const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[1;92m";
const YELLOW: &str = "\x1b[1;93m";
const RED: &str = "\x1b[1;91m";

pub fn terminal_colors() -> bool {
    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").as_deref() != Ok("dumb")
        && (!cfg!(windows) || std::env::var_os("WT_SESSION").is_some()
            || std::env::var_os("ANSICON").is_some() || std::env::var_os("TERM").is_some())
}
fn styled(s: &str, code: &str, color: bool) -> String {
    if color { format!("{code}{s}{RESET}") } else { s.to_owned() }
}
/// Display untrusted text only; never use the result as its actual filename or URL.
pub fn display_text(s: &str, limit: usize) -> String {
    let mut result = String::new();
    let max = limit.max(3);
    for (n, ch) in s.chars().enumerate() {
        if n == max { result.push_str("..."); break; }
        if ch.is_control() || matches!(ch, '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'|'\u{2029}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
            result.push('?');
        } else { result.push(ch); }
    }
    result
}
pub fn banner(w: &mut impl Write, color: bool) -> io::Result<()> {
    writeln!(w, "{}", styled("  +-------------------------------------------------------+",CYAN,color))?;
    writeln!(w, "  |{:<55}|", "  K A D R  /  VIDEO DOWNLOADER              v0.1.6-rc2")?;
    writeln!(w, "{}", styled("  +-------------------------------------------------------+",CYAN,color))?;
    writeln!(w, "  {}",styled("01 LINK  >  02 QUALITY  >  03 SAVE",DIM,color))?;
    writeln!(w, "  Authorized downloads only. No DRM bypass.\n")
}
fn input(r: &mut impl BufRead, w: &mut impl Write, prompt: &str) -> io::Result<Option<String>> {
    write!(w,"  {prompt}")?; w.flush()?;
    let mut raw = String::new();
    if r.read_line(&mut raw)? == 0 { return Ok(None); }
    let trimmed = raw.trim_end_matches(['\r','\n']).trim();
    if trimmed.eq_ignore_ascii_case("q") || trimmed.eq_ignore_ascii_case("quit") { return Ok(None); }
    Ok(Some(trimmed.to_owned()))
}
pub fn prompt_url(r: &mut impl BufRead, w: &mut impl Write) -> io::Result<Option<String>> { prompt_url_with_mode(r,w,false) }
pub fn prompt_url_with_mode(r: &mut impl BufRead, w: &mut impl Write, local_test:bool) -> io::Result<Option<String>> {
    loop {
        let Some(url) = input(r,w,if local_test {"[01 LINK] Paste literal loopback fixture URL (q = quit): "}else{"[01 LINK] Paste HTTPS video URL (q = quit): "})? else { return Ok(None); };
        if url.len() <= 8192 && (if local_test{directvideo::is_local_fixture_url(&url)}else{url.starts_with("https://") && url.len() > 8})
            && !url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) { return Ok(Some(url)); }
        writeln!(w,"  [!] A valid HTTPS or literal-localhost fixture link is required. Try again.")?;
    }
}
/// Explicit opt-in; blank, no, EOF or quit are false. UI does not establish permission by itself.
pub fn prompt_authorization(r: &mut impl BufRead, w: &mut impl Write) -> io::Result<bool> {
    loop {
        let Some(answer)=input(r,w,"Do you own this video or have permission to download it? [y/N]: ")? else {return Ok(false);};
        match answer.to_ascii_lowercase().as_str() {
            "y"|"yes" => return Ok(true),
            ""|"n"|"no" => return Ok(false),
            _ => writeln!(w,"  [!] Type y to confirm permission, or Enter to stop.")?,
        }
    }
}
#[derive(Clone, Debug)]
pub struct Quality<'a> { pub label: &'a str, pub bytes: Option<u64> }
pub fn prompt_quality(r: &mut impl BufRead, w: &mut impl Write, title: &str, choices: &[Quality<'_>], color: bool) -> io::Result<Option<usize>> {
    writeln!(w,"\n  {}",styled("[02 QUALITY]",CYAN,color))?;
    writeln!(w,"  Video: {}",display_text(title,100))?;
    if choices.is_empty() { writeln!(w,"  [!] No permitted download options.")?; return Ok(None); }
    for (i,q) in choices.iter().enumerate() {
        let size = q.bytes.map(bytes).unwrap_or_else(|| "size unknown".into());
        writeln!(w,"    {:>2}. {}  ({size})",i+1,display_text(q.label,55))?;
    }
    loop {
        let Some(x) = input(r,w,"Select number (Enter = 1, q = quit): ")? else {return Ok(None);};
        if x.is_empty() {return Ok(Some(0));}
        if let Ok(n) = x.parse::<usize>() { if (1..=choices.len()).contains(&n) {return Ok(Some(n-1));} }
        writeln!(w,"  [!] Choose 1-{}.",choices.len())?;
    }
}
pub fn prompt_destination(r: &mut impl BufRead, w: &mut impl Write, default_dir: &Path) -> io::Result<Option<std::path::PathBuf>> {
    writeln!(w,"\n  [03 SAVE] Destination folder")?;
    writeln!(w,"  Default: {}",display_text(&default_dir.to_string_lossy(),100))?;
    loop {
        let Some(x) = input(r,w,"Enter = default, or type folder (q = quit): ")? else {return Ok(None);};
        if x.is_empty() {return Ok(Some(default_dir.to_owned()));}
        let value = x.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(&x);
        if !value.is_empty() && !value.chars().any(|ch| ch.is_control()) {return Ok(Some(value.into()));}
        writeln!(w,"  [!] Enter a folder path.")?;
    }
}
pub fn bytes(n: u64) -> String {
    let v=n as f64;
    if n < 1024 {format!("{n} B")}
    else if n < 1024*1024 {format!("{:.1} KiB",v/1024.)}
    else if n < 1024*1024*1024 {format!("{:.1} MiB",v/(1024.*1024.))}
    else {format!("{:.1} GiB",v/(1024.*1024.*1024.))}
}
fn eta(s: f64) -> String {
    if !s.is_finite() || !(0. ..=86400.).contains(&s) {return "--:--".into();}
    let s=s.ceil() as u64; format!("{:02}:{:02}:{:02}",s/3600,(s/60)%60,s%60)
}
pub fn progress_line(received: u64, total: Option<u64>, rate: f64, tick:u64) -> String {
    let rate=if rate.is_finite() && rate>0. {rate} else {0.};
    let speed=if rate>0. {format!("{}/s",bytes(rate as u64))} else {"--/s".into()};
    match total.filter(|n| *n>0) {
        Some(t) => {
            let frac=(received as f64/t as f64).clamp(0.,1.);
            let done=(frac*20.) as usize;
            let bar=format!("{}{}", "#".repeat(done),"-".repeat(20-done));
            if received>=t {format!("  [{bar}]  verifying...  {}  {speed}",bytes(received))}
            else {format!("  [{bar}] {:>5.1}%  {}/{}  {speed} ETA {}",(frac*100.).min(99.9),bytes(received),bytes(t),eta((t-received) as f64/rate))}
        },
        None => {let pos=(tick%18) as usize;format!("  [{}###{}]  {} received  {speed}","-".repeat(pos),"-".repeat(17-pos),bytes(received))}
    }
}
/// Throttles draws; redirected stdout gets ordinary newline-delimited updates.
pub struct ProgressRenderer<W:Write> { writer:W, interactive:bool, color:bool, start:Instant, last:Option<Instant>, last_len:usize, tick:u64 }
impl<W:Write> ProgressRenderer<W> {
    pub fn new(writer:W, interactive:bool, color:bool) -> Self {Self{writer,interactive,color,start:Instant::now(),last:None,last_len:0,tick:0}}
    pub fn draw(&mut self, received:u64, total:Option<u64>) -> io::Result<()> {
        let now=Instant::now(); let interval=Duration::from_millis(if self.interactive{100}else{1000});
        if self.last.is_some_and(|last|now.duration_since(last)<interval) && !total.is_some_and(|t|t>0&&received>=t) {return Ok(());}
        let secs=now.duration_since(self.start).as_secs_f64().max(0.001);
        let line=progress_line(received,total,received as f64/secs,self.tick);
        if self.interactive { write!(self.writer,"\r{}{}",styled(&line,CYAN,self.color)," ".repeat(self.last_len.saturating_sub(line.len())))?; }
        else {writeln!(self.writer,"{line}")?;}
        self.writer.flush()?; self.last=Some(now); self.last_len=line.len(); self.tick=self.tick.wrapping_add(1); Ok(())
    }
    pub fn end(mut self)->io::Result<W> {if self.interactive && self.last.is_some() {writeln!(self.writer)?;} self.writer.flush()?; Ok(self.writer)}
}
#[derive(Clone,Copy,Debug)]
pub enum Failure {InvalidLink, DownloadDisabled, Restricted, Network, Unsupported, Disk, Cancelled, Unknown}
pub fn show_error(w:&mut impl Write, kind:Failure, color:bool)->io::Result<()> {
    let (heading,action)=match kind {
        Failure::InvalidLink => ("INVALID LINK","Paste the original HTTPS video or authorized direct-download link."),
        Failure::DownloadDisabled => ("DOWNLOAD NOT AVAILABLE","No official download option was confirmed. Ask for an authorized file."),
        Failure::Restricted => ("ACCESS RESTRICTED","Check access with the video owner. No protected-media bypass."),
        Failure::Network => ("NETWORK ERROR","Check connection and retry. A partial file is not a completed download."),
        Failure::Unsupported => ("UNSUPPORTED SOURCE","Use an officially downloadable video or a permitted direct MP4 link."),
        Failure::Disk => ("SAVE FAILED","Check folder permissions, available space, and existing filenames."),
        Failure::Cancelled => ("CANCELLED","No completed file reported. You can start another download."),
        Failure::Unknown => ("DOWNLOAD FAILED","No completed file reported. Verify the link and retry."),
    };
    let style=if matches!(kind,Failure::Cancelled|Failure::DownloadDisabled){YELLOW}else{RED};
    writeln!(w,"\n  {}\n  {action}",styled(&format!("[!] {heading}"),style,color))
}
/// Call only after backend has verified and finalized file; do not report partials.
pub fn show_success(w:&mut impl Write,path:&Path,size:u64,color:bool)->io::Result<()> {
    writeln!(w,"\n  {}",styled("[OK] DOWNLOAD COMPLETE",GREEN,color))?;
    writeln!(w,"  File: {}\n  Size: {}\n",display_text(&path.to_string_lossy(),140),bytes(size))
}
#[cfg(test)]
mod tests {
 use super::*; use std::io::Cursor;
 #[test] fn sanitizes_escape_and_bidi(){assert_eq!(display_text("A\x1b[31m\n\u{202e}B",100),"A?[31m??B");assert_eq!(display_text("abcdef",3),"abc...");}
 #[test] fn url_reprompts_and_eof(){let mut r=Cursor::new(b"bad\nhttps://good.example/x\n");let mut w=vec![]; assert_eq!(prompt_url(&mut r,&mut w).unwrap().as_deref(),Some("https://good.example/x"));assert!(prompt_url(&mut r,&mut w).unwrap().is_none());}
 #[test] fn quality_validation(){let q=[Quality{label:"720p",bytes:None},Quality{label:"1080p",bytes:Some(1024)}];let mut r=Cursor::new(b"99\nabc\n2\n");let mut w=vec![];assert_eq!(prompt_quality(&mut r,&mut w,"Title",&q,false).unwrap(),Some(1));assert!(prompt_quality(&mut Cursor::new(b""),&mut w,"No",&[],false).unwrap().is_none());}
 #[test] fn quality_default_cancel(){let q=[Quality{label:"720p",bytes:None}];let mut w=vec![];assert_eq!(prompt_quality(&mut Cursor::new(b"\n"),&mut w,"Title",&q,false).unwrap(),Some(0));assert_eq!(prompt_quality(&mut Cursor::new(b"Q\n"),&mut w,"Title",&q,false).unwrap(),None);}
 #[test] fn path_preserves_unicode_quotes(){let mut w=vec![];assert_eq!(prompt_destination(&mut Cursor::new("\"C:\\Мои видео\"\n".as_bytes()),&mut w,Path::new("." )).unwrap().unwrap().to_string_lossy(),"C:\\Мои видео");}
 #[test] fn progress_does_not_claim_success(){let s=progress_line(10,Some(10),5.,0);assert!(s.contains("verifying"));assert!(!s.contains("100.0%"));assert!(progress_line(0,None,f64::NAN,0).contains("received"));assert!(progress_line(5,Some(10),1.,0).contains("50.0%"));assert!(progress_line(0,Some(0),0.,0).contains("received"));}
 #[test] fn errors_never_claim_success(){for e in [Failure::InvalidLink,Failure::DownloadDisabled,Failure::Restricted,Failure::Network,Failure::Unsupported,Failure::Disk,Failure::Cancelled,Failure::Unknown]{let mut w=vec![];show_error(&mut w,e,false).unwrap();assert!(!String::from_utf8(w).unwrap().contains("DOWNLOAD COMPLETE"));}}
 #[test] fn redirected_no_control(){let mut p=ProgressRenderer::new(Vec::new(),false,false);p.draw(1,Some(2)).unwrap();p.draw(2,Some(2)).unwrap();let line=String::from_utf8(p.end().unwrap()).unwrap();assert!(!line.contains('\x1b'));assert!(!line.contains('\r'));assert!(line.contains("verifying"));}
 #[test] fn success_only_explicit(){let mut w=vec![];show_success(&mut w,Path::new("test.mp4"),1024,false).unwrap();assert!(String::from_utf8(w).unwrap().contains("DOWNLOAD COMPLETE"));}
 #[test] fn authorization_explicit_yes_only(){let mut w=vec![];for b in [b"\n".as_slice(),b"n\n",b"q\n",b""]{assert!(!prompt_authorization(&mut Cursor::new(b),&mut w).unwrap());}assert!(prompt_authorization(&mut Cursor::new(b"wrong\ny\n"),&mut w).unwrap());}
 #[test] fn local_fixture_only(){let mut w=vec![]; let cases=b"http://localhost.evil/vid.mp4\nhttp://127.1/vid.mp4\nhttp://localhost@evil/vid.mp4\nhttp://localhost:0/vid.mp4\nhttp://127.0.0.1:8080/vid.mp4\n";assert_eq!(prompt_url_with_mode(&mut Cursor::new(cases),&mut w,true).unwrap().as_deref(),Some("http://127.0.0.1:8080/vid.mp4"));}
 #[test] fn banner_plain(){let mut w=vec![];banner(&mut w,false).unwrap();assert!(w.is_ascii());assert!(!w.contains(&27));}
}
