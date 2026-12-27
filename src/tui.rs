//! Compact terminal UX. No network, file creation, or permission decisions here.
use std::{io::{self, BufRead, IsTerminal, Write}, path::Path, time::{Duration, Instant}};

const RESET: &str = "\x1b[0m";
const CYAN: &str = "\x1b[1;95m";
const GREEN: &str = "\x1b[1;92m";
const YELLOW: &str = "\x1b[1;93m";
const RED: &str = "\x1b[1;91m";

pub fn terminal_colors() -> bool {
    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").as_deref() != Ok("dumb")
        && crate::console_modes::ansi_output_enabled()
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
    writeln!(w, "\n  {}  /  Kinescope", styled("КАДР", CYAN, color))?;
    writeln!(w, "  Бесплатно | v{}", env!("CARGO_PKG_VERSION"))?;
    writeln!(w, "  --------------------------")
}
fn input(r: &mut impl BufRead, w: &mut impl Write, prompt: &str) -> io::Result<Option<String>> {
    write!(w,"  {prompt}")?; w.flush()?;
    let mut raw = String::new();
    if r.read_line(&mut raw)? == 0 { return Ok(None); }
    let trimmed = raw.trim_end_matches(['\r','\n']).trim();
    if matches!(trimmed.to_lowercase().as_str(), "q"|"quit"|"выход") { return Ok(None); }
    Ok(Some(trimmed.to_owned()))
}
/// Use raw interactive menus only for actual terminals; pipes and test fixtures use line input.
fn menu(w: &mut impl Write, title: &str, choices: &[String], initial: usize) -> io::Result<crate::terminal_select::Selection> {
    if cfg!(test) || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(crate::terminal_select::Selection::Unavailable);
    }
    w.flush()?;
    crate::terminal_select::select(title, choices, initial)
}
pub fn prompt_url(r: &mut impl BufRead, w: &mut impl Write) -> io::Result<Option<String>> { prompt_url_with_mode(r,w,false) }
pub fn prompt_url_with_mode(r: &mut impl BufRead, w: &mut impl Write, local_test:bool) -> io::Result<Option<String>> {
    loop {
        let Some(url) = input(r,w,if local_test {"Ссылка (тест, Q - выход): "}else{"Ссылка (Q - выход): "})? else { return Ok(None); };
        if url.len() <= 8192 && (if local_test{directvideo::is_local_fixture_url(&url)}else{url.starts_with("https://") && url.len() > 8})
            && !url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) { return Ok(Some(url)); }
        writeln!(w,"  [!] {}",if local_test{"Нужна ссылка на локальный тестовый сервер."}else{"Нужна корректная HTTPS-ссылка."})?;
    }
}
/// Explicit opt-in; blank, no, EOF or quit are false.
fn prompt_yes_no(r: &mut impl BufRead,w:&mut impl Write,title:&str,yes_label:&str)->io::Result<bool>{
    use crate::terminal_select::Selection;
    let choices = [yes_label.to_owned(), "Нет, отменить".to_owned()];
    let selected=if cfg!(test) || !io::stdin().is_terminal() || !io::stdout().is_terminal(){Selection::Unavailable}else{w.flush()?;crate::terminal_select::select_with_yes_no(title,&choices,1)?};
    match selected {
        Selection::Selected(index) => return Ok(index==0),
        Selection::Cancelled => return Ok(false),
        Selection::Unavailable => {}
    }
    let prompt=format!("{title} [y/N]: ");
    loop {
        let Some(answer)=input(r,w,&prompt)? else {return Ok(false);};
        match answer.to_lowercase().as_str() {
            "y"|"yes"|"д"|"да" => return Ok(true),
            ""|"n"|"no"|"н"|"нет" => return Ok(false),
            _ => writeln!(w,"  [!] Да (Y) или нет (Enter).")?,
        }
    }
}
/// UI does not establish permission by itself.
pub fn prompt_authorization(r: &mut impl BufRead, w: &mut impl Write) -> io::Result<bool> {
    prompt_yes_no(r,w,"Есть право на скачивание?","Да, имею право")
}
/// Only confirm an exact URL explicitly obtained from the provider's Download button.
pub fn prompt_official_attachment(r:&mut impl BufRead,w:&mut impl Write)->io::Result<bool>{
    prompt_yes_no(r,w,"Ссылка из официальной кнопки скачивания?","Да, из кнопки скачивания")
}
#[derive(Clone, Debug)]
pub struct Quality<'a> { pub label: &'a str, pub bytes: Option<u64> }
pub fn prompt_quality(r: &mut impl BufRead, w: &mut impl Write, title: &str, choices: &[Quality<'_>], color: bool) -> io::Result<Option<usize>> {
    use crate::terminal_select::Selection;
    if choices.is_empty() { writeln!(w,"  [!] Скачивание недоступно.")?; return Ok(None); }
    let choices_text: Vec<String> = choices.iter().map(|q| {
        let label=display_text(q.label,55);
        match q.bytes { Some(n)=>format!("{label}  ({})", bytes(n)), None=>label }
    }).collect();
    let caption=format!("Качество / {}",display_text(title,65));
    match menu(w,&caption,&choices_text,0)? {
        Selection::Selected(index) => return Ok((index<choices.len()).then_some(index)),
        Selection::Cancelled => return Ok(None),
        Selection::Unavailable => {}
    }
    writeln!(w,"\n  {}",styled(&caption,CYAN,color))?;
    for (i,q) in choices_text.iter().enumerate() {
        writeln!(w,"    {:>2}. {q}",i+1)?;
    }
    loop {
        let Some(x) = input(r,w,"Enter - Auto/первое; Q - выход: ")? else {return Ok(None);};
        if x.is_empty() {return Ok(Some(0));}
        if let Ok(n) = x.parse::<usize>() { if (1..=choices.len()).contains(&n) {return Ok(Some(n-1));} }
        // Accept an exact quality label, too (e.g. "720p"), without requiring a number.
        if let Some(i)=choices.iter().position(|q|q.label.eq_ignore_ascii_case(&x)){return Ok(Some(i));}
        if x.eq_ignore_ascii_case("auto") && choices[0].label.to_ascii_lowercase().starts_with("auto"){return Ok(Some(0));}
        writeln!(w,"  [!] Выберите качество.")?;
    }
}
pub fn prompt_destination(r: &mut impl BufRead, w: &mut impl Write, default_dir: &Path) -> io::Result<Option<std::path::PathBuf>> {
    use crate::terminal_select::Selection;
    let shown=display_text(&default_dir.to_string_lossy(),75);
    let choices=[format!("По умолчанию: {shown}"),"Другая папка...".to_owned(),"Отмена".to_owned()];
    match menu(w,"Куда сохранить?",&choices,0)? {
        Selection::Selected(0) => return Ok(Some(default_dir.to_owned())),
        Selection::Selected(1) => {},
        Selection::Unavailable => writeln!(w,"  Папка: {shown}")?,
        Selection::Selected(_) | Selection::Cancelled => return Ok(None),
    }
    loop {
        let Some(x) = input(r,w,"Путь или Enter: ")? else {return Ok(None);};
        if x.is_empty() {return Ok(Some(default_dir.to_owned()));}
        let value = x.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(&x);
        if !value.is_empty() && !value.chars().any(|ch| ch.is_control()) {return Ok(Some(value.into()));}
        writeln!(w,"  [!] Введите путь к папке.")?;
    }
}
/// True means start another download; false means exit. EOF is an exit.
pub fn prompt_restart(r: &mut impl BufRead,w:&mut impl Write)->io::Result<bool>{
    use crate::terminal_select::Selection;
    let choices=["Ещё одно видео".to_owned(),"Выход".to_owned()];
    match menu(w,"Что дальше?",&choices,0)? {
        Selection::Selected(i)=>return Ok(i==0),
        Selection::Cancelled=>return Ok(false),
        Selection::Unavailable=>{}
    }
    loop {
        let Some(x)=input(r,w,"Enter/R - ещё | Q - выход: ")? else{return Ok(false);};
        match x.to_lowercase().as_str(){
            ""|"r"|"retry"|"ещё"|"еще"=>return Ok(true),
            "exit"=>return Ok(false),
            _=>writeln!(w,"  [!] Enter - ещё, Q - выход.")?,
        }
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
            let done=(frac*12.) as usize;
            let bar=format!("{}{}", "#".repeat(done),"-".repeat(12-done));
            if received>=t {format!("  [{bar}] Проверка... {}  {speed}",bytes(received))}
            else {format!("  [{bar}] {:>5.1}%  {}/{}  {speed} ETA {}",(frac*100.).min(99.9),bytes(received),bytes(t),eta((t-received) as f64/rate))}
        },
        None => {let pos=(tick%10) as usize;format!("  [{}###{}] Получено {}  {speed}","-".repeat(pos),"-".repeat(9-pos),bytes(received))}
    }
}
fn narrow_progress_line(received:u64,total:Option<u64>,rate:f64)->String{
    let speed=if rate.is_finite() && rate>0. {format!("{}/s",bytes(rate as u64))}else{"--/s".to_owned()};
    match total.filter(|n|*n>0){
        Some(t) if received>=t=>format!("  Проверка... {}",bytes(received)),
        Some(t)=>format!("  {:>5.1}%  {}",(received as f64/t as f64*100.).min(99.9),speed),
        None=>format!("  Получено {}  {speed}",bytes(received)),
    }
}
/// Throttles draws; redirected stdout gets ordinary newline-delimited updates.
pub struct ProgressRenderer<W:Write> { writer:W, interactive:bool, color:bool, start:Instant, last:Option<Instant>, tick:u64 }
impl<W:Write> ProgressRenderer<W> {
    pub fn new(writer:W, interactive:bool, color:bool) -> Self {Self{writer,interactive,color,start:Instant::now(),last:None,tick:0}}
    pub fn draw(&mut self, received:u64, total:Option<u64>) -> io::Result<()> {
        let now=Instant::now(); let interval=Duration::from_millis(if self.interactive{100}else{1000});
        if self.last.is_some_and(|last|now.duration_since(last)<interval) && !total.is_some_and(|t|t>0&&received>=t) {return Ok(());}
        let secs=now.duration_since(self.start).as_secs_f64().max(0.001);
        let rate=received as f64/secs;
        let mut line=progress_line(received,total,rate,self.tick);
        if self.interactive && crate::console_modes::ansi_output_enabled() {
            if let Ok((columns,_))=crossterm::terminal::size(){
                // Leave the last column unused to avoid terminal autowrap.
                let usable=usize::from(columns.saturating_sub(1));
                if line.chars().count()>usable {line=narrow_progress_line(received,total,rate);}
                line=line.chars().take(usable).collect();
            }
            // Clear exactly one line; padding from a wider pre-resize terminal could wrap.
            crossterm::queue!(self.writer,crossterm::cursor::MoveToColumn(0),crossterm::terminal::Clear(crossterm::terminal::ClearType::CurrentLine))?;
            write!(self.writer,"{}",styled(&line,CYAN,self.color))?;
        }
        else {writeln!(self.writer,"{line}")?;}
        self.writer.flush()?; self.last=Some(now); self.tick=self.tick.wrapping_add(1); Ok(())
    }
    pub fn end(mut self)->io::Result<W> {if self.interactive && crate::console_modes::ansi_output_enabled() && self.last.is_some() {writeln!(self.writer)?;} self.writer.flush()?; Ok(self.writer)}
}
#[derive(Clone,Copy,Debug)]
pub enum Failure {InvalidLink, DownloadDisabled, Restricted, Network, Unsupported, Disk, Cancelled, Unknown, QualityUnavailable, RateLimited}
pub fn show_error(w:&mut impl Write, kind:Failure, color:bool)->io::Result<()> {
    let (heading,action)=match kind {
        Failure::InvalidLink => ("Неверная ссылка","Вставьте HTTPS-ссылку на видео."),
        Failure::DownloadDisabled => ("Скачивание недоступно","Нужна разрешённая ссылка или файл."),
        Failure::Restricted => ("Доступ закрыт","Проверьте права на скачивание."),
        Failure::Network => ("Ошибка сети","Проверьте подключение и повторите."),
        Failure::QualityUnavailable => ("Качество недоступно","Попробуйте Auto или другое качество."),
        Failure::RateLimited => ("Слишком много запросов","Попробуйте позже."),
        Failure::Unsupported => ("Формат не поддержан","Нужна доступная ссылка на видео."),
        Failure::Disk => ("Ошибка сохранения","Проверьте папку, место и имя файла."),
        Failure::Cancelled => ("Отменено","Файл не сохранён."),
        Failure::Unknown => ("Загрузка не удалась","Проверьте ссылку и повторите."),
    };
    let style=if matches!(kind,Failure::Cancelled|Failure::DownloadDisabled){YELLOW}else{RED};
    writeln!(w,"\n  {}. {action}",styled(&format!("[!] {heading}"),style,color))
}
/// Call only after backend has verified and finalized file; do not report partials.
pub fn show_success(w:&mut impl Write,path:&Path,size:u64,color:bool)->io::Result<()> {
    writeln!(w,"\n  {}  {}",styled("[OK] Готово",GREEN,color),bytes(size))?;
    writeln!(w,"  {}",display_text(&path.to_string_lossy(),140))
}
#[cfg(test)]
mod tests {
 use super::*; use std::io::Cursor;
 #[test] fn sanitizes_escape_and_bidi(){assert_eq!(display_text("A\x1b[31m\n\u{202e}B",100),"A?[31m??B");assert_eq!(display_text("abcdef",3),"abc...");}
 #[test] fn url_reprompts_and_eof(){let mut r=Cursor::new(b"bad\nhttps://good.example/x\n");let mut w=vec![]; assert_eq!(prompt_url(&mut r,&mut w).unwrap().as_deref(),Some("https://good.example/x"));assert!(prompt_url(&mut r,&mut w).unwrap().is_none());}
 #[test] fn quality_validation(){let q=[Quality{label:"720p",bytes:None},Quality{label:"1080p",bytes:Some(1024)}];let mut r=Cursor::new(b"99\nabc\n2\n");let mut w=vec![];assert_eq!(prompt_quality(&mut r,&mut w,"Title",&q,false).unwrap(),Some(1));assert!(prompt_quality(&mut Cursor::new(b""),&mut w,"No",&[],false).unwrap().is_none());}
 #[test] fn quality_default_cancel(){let q=[Quality{label:"720p",bytes:None}];let mut w=vec![];assert_eq!(prompt_quality(&mut Cursor::new(b"\n"),&mut w,"Title",&q,false).unwrap(),Some(0));assert_eq!(prompt_quality(&mut Cursor::new(b"Q\n"),&mut w,"Title",&q,false).unwrap(),None);}
 #[test] fn path_preserves_unicode_quotes(){let mut w=vec![];assert_eq!(prompt_destination(&mut Cursor::new("\"C:\\Мои видео\"\n".as_bytes()),&mut w,Path::new("." )).unwrap().unwrap().to_string_lossy(),"C:\\Мои видео");}
 #[test] fn progress_does_not_claim_success(){let s=progress_line(10,Some(10),5.,0);assert!(s.contains("Проверка..."));assert!(!s.contains("100.0%"));assert!(progress_line(0,None,f64::NAN,0).contains("Получено"));assert!(progress_line(5,Some(10),1.,0).contains("50.0%"));assert!(progress_line(0,Some(0),0.,0).contains("Получено"));}
 #[test] fn errors_never_claim_success(){for e in [Failure::InvalidLink,Failure::DownloadDisabled,Failure::Restricted,Failure::Network,Failure::Unsupported,Failure::Disk,Failure::Cancelled,Failure::Unknown,Failure::QualityUnavailable,Failure::RateLimited]{let mut w=vec![];show_error(&mut w,e,false).unwrap();assert!(!String::from_utf8(w).unwrap().contains("[OK] Готово"));}}
 #[test] fn redirected_no_control(){let mut p=ProgressRenderer::new(Vec::new(),false,false);p.draw(1,Some(2)).unwrap();p.draw(2,Some(2)).unwrap();let line=String::from_utf8(p.end().unwrap()).unwrap();assert!(!line.contains('\x1b'));assert!(!line.contains('\r'));assert!(line.contains("Проверка..."));}
 #[test] fn success_only_explicit(){let mut w=vec![];show_success(&mut w,Path::new("test.mp4"),1024,false).unwrap();assert!(String::from_utf8(w).unwrap().contains("[OK] Готово"));}
 #[test] fn authorization_explicit_yes_only(){let mut w=vec![];for b in [b"\n".as_slice(),b"n\n",b"q\n",b""]{assert!(!prompt_authorization(&mut Cursor::new(b),&mut w).unwrap());}assert!(prompt_authorization(&mut Cursor::new(b"wrong\ny\n"),&mut w).unwrap());}
 #[test] fn local_fixture_only(){let mut w=vec![]; let cases=b"http://localhost.evil/vid.mp4\nhttp://127.1/vid.mp4\nhttp://localhost@evil/vid.mp4\nhttp://localhost:0/vid.mp4\nhttp://127.0.0.1:8080/vid.mp4\n";assert_eq!(prompt_url_with_mode(&mut Cursor::new(cases),&mut w,true).unwrap().as_deref(),Some("http://127.0.0.1:8080/vid.mp4"));}
 #[test] fn restart_fallback(){let mut w=vec![]; assert!(prompt_restart(&mut Cursor::new(b"\n"),&mut w).unwrap());assert!(prompt_restart(&mut Cursor::new(b"r\n"),&mut w).unwrap());assert!(!prompt_restart(&mut Cursor::new(b"q\n"),&mut w).unwrap());assert!(!prompt_restart(&mut Cursor::new(b""),&mut w).unwrap());}
 #[test] fn russian_permission(){let mut w=vec![];assert!(prompt_authorization(&mut Cursor::new("ДА\n".as_bytes()),&mut w).unwrap());assert!(!prompt_authorization(&mut Cursor::new("нет\n".as_bytes()),&mut w).unwrap());}
 #[test] fn official_attachment_explicit_confirmation(){let mut w=vec![]; assert!(!prompt_official_attachment(&mut Cursor::new(b"\n"),&mut w).unwrap());assert!(!prompt_official_attachment(&mut Cursor::new(b"n\n"),&mut w).unwrap());assert!(!prompt_official_attachment(&mut Cursor::new(b"q\n"),&mut w).unwrap());assert!(prompt_official_attachment(&mut Cursor::new("да\n".as_bytes()),&mut w).unwrap());assert!(prompt_official_attachment(&mut Cursor::new(b"y\n"),&mut w).unwrap());}
 #[test] fn banner_plain(){let mut w=vec![];banner(&mut w,false).unwrap();assert!(String::from_utf8_lossy(&w).contains("КАДР"));assert!(!w.contains(&27));}
}
