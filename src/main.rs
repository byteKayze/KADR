mod tui;
mod terminal_select;
mod dashboard_state;
mod dashboard_render;
mod dashboard_backend;
mod dashboard;
mod console_modes;
mod hotkeys;
use directvideo::{Loader, Progress, Error};
use std::{io::{self,Write,IsTerminal}, path::PathBuf, sync::{Arc,atomic::{AtomicBool,Ordering}}, time::Instant};

fn ask(s:&str)->io::Result<String>{
    print!("{s}"); io::stdout().flush()?; let mut line=String::new();
    if io::stdin().read_line(&mut line)?==0{return Err(io::Error::new(io::ErrorKind::UnexpectedEof,"Input closed"));}
    Ok(line.trim().to_owned())
}
fn help(){println!("KADR 0.1.6-rc6\n  DirectVideo.exe                     Interactive dashboard\n  DirectVideo.exe --legacy-ui         Compatible line/selector mode\n  DirectVideo.exe --url URL --out DIR --yes [--official-download]\n  DirectVideo.exe --url KINESCOPE_SHARE --kinescope-quality 720 --out DIR --yes\n  DirectVideo.exe --local-test [--kinescope] [--url LOOPBACK --out DIR --yes]\n\nOnly authorized direct HTTPS MP4, MOV, WebM, MKV or AVI URLs.\nDocumented public Kinescope MP4: 360/480/720/1080/1440/2160p; only if authorized and DRM-free.\nNo page extraction, DRM, cookies, logins or access bypass.");}
fn failure_kind(e:&Error)->tui::Failure{match e{
    Error::Input(m) if m.contains("attachment")=>tui::Failure::DownloadDisabled,
    Error::Input(_)=>tui::Failure::InvalidLink,
    Error::Network=>tui::Failure::Network,
    Error::Status(401|403)|Error::DocumentedStatus(401|403)|Error::ProtectedMp4=>tui::Failure::Restricted,
    Error::DocumentedStatus(404)=>tui::Failure::QualityUnavailable,
    Error::Status(429)|Error::DocumentedStatus(429)=>tui::Failure::RateLimited,
    Error::Status(_)|Error::DocumentedStatus(_)|Error::DocumentedNetwork|Error::DocumentedDns=>tui::Failure::Network,
    Error::Unsupported|Error::InvalidMp4=>tui::Failure::Unsupported,
    Error::Cancelled=>tui::Failure::Cancelled,
    Error::Io(_)|Error::Exists=>tui::Failure::Disk,
    Error::Changed=>tui::Failure::Unknown,
}}
enum Attempt { Exit, Continue }
struct InputGuard<'a>(&'a AtomicBool);
impl Drop for InputGuard<'_>{fn drop(&mut self){self.0.store(false,Ordering::SeqCst);}}
fn ui_input<T>(waiting:&AtomicBool,cancel:&AtomicBool,read:impl FnOnce()->T)->T{
    waiting.store(true,Ordering::SeqCst);
    let _guard=InputGuard(waiting);
    if cancel.load(Ordering::SeqCst){std::process::exit(130);}
    let result=read();
    if cancel.load(Ordering::SeqCst){std::process::exit(130);}
    result
}
fn is_kinescope_watch_page(url:&str)->bool{
    url::Url::parse(url).ok().is_some_and(|u|
        matches!(u.host_str(),Some("kinescope.io"|"kinescope.ru"|"kinescope.com"|"www.kinescope.io"|"www.kinescope.ru"|"www.kinescope.com"|"player.kinescope.io"|"player.kinescope.ru"|"player.kinescope.com"))
        && !directvideo::can_use_official_link(url))
}
fn default_download_dir()->io::Result<PathBuf>{
    let home=std::env::var_os(if cfg!(windows){"USERPROFILE"}else{"HOME"});
    if let Some(dir)=home.map(PathBuf::from).map(|p|p.join("Downloads")).filter(|p|p.is_dir()) {return Ok(dir);}
    std::env::current_dir()
}
fn interactive_once(cancel:&AtomicBool,waiting:&AtomicBool,local_test:bool,force_documented:bool)->Result<Attempt,Box<dyn std::error::Error>>{
    let color=tui::terminal_colors(); let terminal=io::stdout().is_terminal();
    let stdin=io::stdin();let stdout=io::stdout();
    let mut r=stdin.lock();let mut w=stdout.lock();
    tui::banner(&mut w,color)?;
    let choice=ui_input(waiting,cancel,||if local_test{tui::prompt_url_with_mode(&mut r,&mut w,true)}else{tui::prompt_url(&mut r,&mut w)})?;
    let Some(url)=choice else{return Ok(Attempt::Exit);};
    if !ui_input(waiting,cancel,||tui::prompt_authorization(&mut r,&mut w))?{writeln!(w,"  Отменено.")?;return Ok(Attempt::Continue);}
    let loader=if local_test{Loader::local_test()?}else{Loader::new()?};
    let documented=force_documented||(!local_test&&directvideo::kinescope::parse_share(&url).is_some());
    let mut result=if documented{
        let labels:Vec<_>=std::iter::once("Auto (сначала 720p)".to_owned()).chain(directvideo::kinescope::QUALITIES.iter().map(|q|q.label())).collect();
        let qualities:Vec<_>=labels.iter().map(|s|tui::Quality{label:s,bytes:None}).collect();
        let Some(index)=ui_input(waiting,cancel,||tui::prompt_quality(&mut r,&mut w,"Kinescope",&qualities,color))?else{return Ok(if terminal{Attempt::Continue}else{Attempt::Exit});};
        writeln!(w,"  Проверяем качество...")?;
        if index==0 { loader.resolve_kinescope_auto(&url,true,cancel) }
        else { loader.resolve_kinescope_mp4(&url,directvideo::kinescope::QUALITIES[index-1],true,cancel) }
    }else{
        writeln!(w,"  Проверяем ссылку...")?;
        loader.resolve(&url,cancel)
    };
    if !documented&&!local_test && matches!(&result,Err(Error::Input(m)) if m.contains("Download button")) && directvideo::can_use_official_link(&url){
        if ui_input(waiting,cancel,||tui::prompt_official_attachment(&mut r,&mut w))?{result=loader.resolve_with_policy(&url,true,cancel);}
    }
    let resolved=match result{Ok(v)=>v,Err(e)=>{
        tui::show_error(&mut w,failure_kind(&e),color)?;
        if matches!(&e,Error::Input(m) if m.contains("Download button"))&&is_kinescope_watch_page(&url){
            writeln!(w,"  Откройте скачивание у владельца или вставьте официальную ссылку на файл.")?;
        }
        if cancel.load(Ordering::SeqCst){return Err(e.into());}
        if !terminal{eprintln!("ERROR: {e}");}
        return Ok(Attempt::Continue);
    }};
    let choices:Vec<_>=resolved.variants.iter().map(|v|tui::Quality{label:&v.label,bytes:v.bytes}).collect();
    let it=if documented{let first=resolved.variants.first().ok_or("No downloadable file")?;
        writeln!(w,"  Качество: {} ({})",tui::display_text(&first.label,55),first.bytes.map(tui::bytes).unwrap_or_else(||"размер неизвестен".into()))?;
        0
    }else if terminal && choices.len()==1{0}else{let Some(index)=ui_input(waiting,cancel,||tui::prompt_quality(&mut r,&mut w,&resolved.title,&choices,color))? else{return Ok(if terminal{Attempt::Continue}else{Attempt::Exit});};index};
    let default=default_download_dir()?;
    let Some(dest)=ui_input(waiting,cancel,||tui::prompt_destination(&mut r,&mut w,&default))? else{return Ok(if terminal{Attempt::Continue}else{Attempt::Exit});};
    let mut renderer=tui::ProgressRenderer::new(&mut w,terminal,color);
    let result=loader.download(&resolved.variants[it],&dest,cancel,|p| { let _=renderer.draw(p.downloaded,p.total);});
    renderer.end()?;
    match result{
        Ok(v)=>tui::show_success(&mut w,&v.path,v.bytes,color)?,
        Err(e)=>{tui::show_error(&mut w,failure_kind(&e),color)?;if cancel.load(Ordering::SeqCst){return Err(e.into());}if !terminal{eprintln!("ERROR: {e}");}}
    }
    Ok(Attempt::Continue)
}
fn interactive(cancel:&AtomicBool,waiting:&AtomicBool,local_test:bool,force_documented:bool)->Result<(),Box<dyn std::error::Error>>{
    loop{
        match interactive_once(cancel,waiting,local_test,force_documented){
            Ok(Attempt::Exit)=>return Ok(()),
            Ok(Attempt::Continue)=>{},
            Err(e)=>{
                // Keep the result visible. An active transfer interrupt must
                // exit only after the backend has cleaned up its temporary file.
                if e.downcast_ref::<io::Error>().is_some_and(|e|e.kind()==io::ErrorKind::Interrupted){std::process::exit(130);}
                if cancel.load(Ordering::SeqCst){return Err(e);}
                if !io::stdout().is_terminal(){eprintln!("ERROR: {e}");}
                else {eprintln!("  [!] Не удалось выполнить операцию. Проверьте ввод или папку.");}
            }
        }
        if cancel.load(Ordering::SeqCst){return Ok(());}
        let stdin=io::stdin();let stdout=io::stdout();
        let mut r=stdin.lock();let mut w=stdout.lock();
        if !ui_input(waiting,cancel,||tui::prompt_restart(&mut r,&mut w))?{return Ok(());}

    }
}
fn run()->Result<(),Box<dyn std::error::Error>>{
    let cancel=Arc::new(AtomicBool::new(false));
    let waiting=Arc::new(AtomicBool::new(false));
    let c=cancel.clone();let ui=waiting.clone();
    ctrlc::set_handler(move||{
        c.store(true,Ordering::SeqCst);
        // No network or file transfer runs while interactive input is waiting.
        // On Windows a Ctrl+C handler otherwise leaves ReadConsole blocked.
        if dashboard::request_interrupt_if_active() || terminal_select::request_interrupt_if_active(){return;}
        if ui.load(Ordering::SeqCst){std::process::exit(130);}
    })?;
    let mut args:Vec<_>=std::env::args().skip(1).collect();
    let local_test=args.iter().any(|s|s=="--local-test");args.retain(|s|s!="--local-test");
    let force_documented=args.iter().any(|s|s=="--kinescope");args.retain(|s|s!="--kinescope");
    let legacy_ui=args.iter().any(|s|s=="--legacy-ui");args.retain(|s|s!="--legacy-ui");
    if args.iter().any(|a|matches!(a.as_str(),"-h"|"--help")){help();return Ok(());}
    let mut url=String::new(); let mut dir=PathBuf::from("."); let mut yes=false; let mut require_attachment=false; let mut quality=None;
    if args.is_empty(){
        if !legacy_ui && dashboard::is_supported(){
            match dashboard::run(default_download_dir()?,local_test,force_documented,&cancel){
                Ok(())=>return Ok(()),
                Err(e) if e.kind()==io::ErrorKind::Unsupported=>{},
                Err(e)=>return Err(e.into()),
            }
        }
        return interactive(&cancel,&waiting,local_test,force_documented);
    }
    let mut it=args.into_iter();
    while let Some(a)=it.next(){match a.as_str(){
        "--url"=>url=it.next().ok_or("--url requires a value")?,
        "--out"=>dir=PathBuf::from(it.next().ok_or("--out requires a folder")?),
        "--yes"=>yes=true,
        "--kinescope-quality"=>quality=Some(directvideo::kinescope::Quality::parse(&it.next().ok_or("--kinescope-quality requires a value")?).ok_or("Valid qualities: 360, 480, 720, 1080, 1440, 2160")?),
        "--require-attachment"|"--official-download"=>require_attachment=true,
        _=>return Err(format!("Unknown option: {a}").into())
    }}
    if url.is_empty(){return Err("Use --url URL".into());}
    if !yes && !matches!(ask(" Confirm authorized download? [y/N] ")?.to_ascii_lowercase().as_str(),"y"|"yes"){println!(" Cancelled.");return Ok(());}
    let loader=if local_test{Loader::local_test()?}else{Loader::new()?};
    println!("\n Checking direct file...");
    let documented=force_documented||quality.is_some();
    if documented&&require_attachment{return Err("Choose either documented Kinescope MP4 or official attachment mode".into());}
    let resolved=if documented{loader.resolve_kinescope_mp4(&url,quality.unwrap_or(directvideo::kinescope::QUALITIES[0]),true,&cancel)?}else{loader.resolve_with_policy(&url,require_attachment,&cancel)?};
    let variant=resolved.variants.first().ok_or("No downloadable file")?;
    println!(" File     : {}\n Type     : {}\n Size     : {}\n Folder   : {}",resolved.title,variant.mime,variant.bytes.map(|n|format!("{n} B")).unwrap_or("unknown".into()),dir.display());
    let start=Instant::now(); let mut last=Instant::now()-std::time::Duration::from_secs(1);
    let mut report=|p:Progress|{
        if last.elapsed().as_millis()<125 && p.downloaded!=0 && Some(p.downloaded)!=p.total{return;}
        last=Instant::now(); let elapsed=start.elapsed().as_secs_f64().max(0.001); let speed=p.downloaded as f64/elapsed/1048576.;
        if let Some(t)=p.total.filter(|&t|t>0){let pc=(p.downloaded as f64/t as f64).clamp(0.,1.);let blocks=(pc*24.).floor() as usize;
            print!("\r [{}{}] {:5.1}%  {:.2} MiB/s     ","#".repeat(blocks),".".repeat(24-blocks),pc*100.,speed);
        }else{print!("\r Received {:>12} B    {:.2} MiB/s      ",p.downloaded,speed);}
        let _=io::stdout().flush();
    };
    let result=loader.download(variant,&dir,&cancel,&mut report);
    println!();
    let downloaded=result?;
    println!(" Saved    : {}\n Bytes    : {}",downloaded.path.display(),downloaded.bytes);
    Ok(())
}
fn main(){if let Err(e)=run(){if e.downcast_ref::<io::Error>().is_some_and(|e|e.kind()==io::ErrorKind::Interrupted){std::process::exit(130);}eprintln!("ERROR: {e}");std::process::exit(1);}}
