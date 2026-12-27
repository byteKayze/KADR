//! One-screen ASCII dashboard. Presentation only: does not read terminal
//! events, change the model, start network requests or open directories.
use crate::dashboard_state::{quality_label, Focus, Model, Phase};
use crossterm::{
    cursor::MoveTo,
    queue,
    style::{Color, Print, ResetColor, SetBackgroundColor, SetForegroundColor},
    terminal::{Clear, ClearType},
};
use std::io::{self, Write};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target { Focus(Focus), Quality(usize) }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hit { pub target: Target, pub x: u16, pub y: u16, pub width: u16 }

/// Coordinates are zero-based; only the bytes actually painted as visible
/// single-cell glyphs are clickable. The right edge is exclusive.
pub fn hit_test(hits:&[Hit],x:u16,y:u16)->Option<Target>{
    hits.iter().rev().find(|h|h.y==y && x>=h.x && x-h.x<h.width).map(|h|h.target)
}

/// ASCII ornaments and common Cyrillic only. Every returned character occupies
/// one terminal cell, so hostile ANSI/bidi/combining sequences cannot move hits.
fn safe_cell(ch:char)->char{
    match ch {
        '«'|'»'|'“'|'”'|'„'|'‟'=>'"',
        '‘'|'’'|'‚'|'‛'=>'\'',
        '…'=>'.', '–'|'—'|'−'=>'-', '\u{00a0}'|'\u{202f}'=>' ',
        ch if (' '..='~').contains(&ch) || matches!(ch,'\u{0400}'..='\u{045f}'|'\u{0490}'|'\u{0491}')=>ch,
        _=>'?',
    }
}
fn fit(value:&str,columns:usize)->String{value.chars().take(columns).map(safe_cell).collect()}
fn width(value:&str)->usize{value.chars().count()}
fn ellipsize(value:&str,columns:usize)->String{
    if width(value)<=columns{return fit(value,columns)}
    if columns<4{return fit(value,columns)}
    let mut s=fit(value,columns-3);s.push_str("...");s
}
fn pad(value:&str,columns:usize)->String{
    let mut s=fit(value,columns);s.extend(std::iter::repeat_n(' ',columns.saturating_sub(width(&s))));s
}
/// Keep a byte-indexed insertion cursor visible without splitting UTF-8. Only
/// the focused text entry reveals its full content; the unfocused URL masks query
/// and fragment data, never prints userinfo or full private share-link IDs.
fn editor(value:&str,byte_cursor:usize,columns:usize)->String{
    if columns==0{return String::new()}
    let char_cursor=value.char_indices().take_while(|(i,_)|*i<byte_cursor.min(value.len())).count();
    let mut cells:Vec<char>=value.chars().map(safe_cell).collect();
    cells.insert(char_cursor.min(cells.len()),'|');
    let start=char_cursor.saturating_sub(columns-1).min(cells.len().saturating_sub(columns));
    cells.into_iter().skip(start).take(columns).collect()
}
fn masked_url(value:&str)->String{
    if value.is_empty(){return "вставьте ссылку".into()}
    // Avoid echoing authentication, opaque video IDs, or query tokens while
    // reviewing the rest of the form. The full value remains in the model.
    if let Some((scheme,rest))=value.split_once("://"){
        let authority=rest.split(['/', '?', '#']).next().unwrap_or("");
        let host=authority.rsplit('@').next().unwrap_or("");
        let suffix=if rest.len()>authority.len(){"/..."}else{""};
        format!("{scheme}://{host}{suffix}")
    }else{"ссылка введена".into()}
}

#[derive(Clone,Copy)]
enum Tone { Brand, Muted, Normal, Focus, Disabled, Success, Error }
#[derive(Clone,Copy)]
struct Palette { bg:Color,fg:Color,accent:Color,muted:Color,selected:Color,good:Color,bad:Color,enabled:bool }
impl Palette {
    fn current()->Self{
        let enabled=std::env::var_os("NO_COLOR").is_none() && std::env::var("TERM").as_deref()!=Ok("dumb");
        let truecolor=std::env::var("COLORTERM").ok().is_some_and(|s|s.contains("truecolor")||s.contains("24bit")) || std::env::var_os("WT_SESSION").is_some();
        if truecolor{
            Self{bg:Color::Rgb{r:14,g:16,b:24},fg:Color::Rgb{r:229,g:231,b:242},accent:Color::Rgb{r:204,g:190,b:255},muted:Color::Rgb{r:141,g:149,b:176},selected:Color::Rgb{r:47,g:39,b:78},good:Color::Rgb{r:128,g:232,b:181},bad:Color::Rgb{r:255,g:146,b:162},enabled}
        }else{
            Self{bg:Color::Black,fg:Color::White,accent:Color::Magenta,muted:Color::Grey,selected:Color::DarkGrey,good:Color::Green,bad:Color::Red,enabled}
        }
    }
    fn colors(self,tone:Tone)->(Color,Color){match tone{
        Tone::Brand=>(self.accent,self.bg), Tone::Muted|Tone::Disabled=>(self.muted,self.bg), Tone::Normal=>(self.fg,self.bg),
        Tone::Focus=>(self.accent,self.selected), Tone::Success=>(self.good,self.bg), Tone::Error=>(self.bad,self.bg),
    }}
}
struct Painter<'a,W:Write>{out:&'a mut W,cols:u16,rows:u16,theme:Palette,hits:Vec<Hit>}
impl<'a,W:Write> Painter<'a,W>{
    fn put(&mut self,x:u16,y:u16,text:&str,tone:Tone,target:Option<Target>)->io::Result<u16>{
        if y>=self.rows||x>=self.cols.saturating_sub(1){return Ok(0)}
        let shown=fit(text,usize::from(self.cols.saturating_sub(1)-x));let n=width(&shown) as u16;
        if n==0{return Ok(0)}
        queue!(self.out,MoveTo(x,y))?;
        if self.theme.enabled{let (fg,bg)=self.theme.colors(tone);queue!(self.out,SetForegroundColor(fg),SetBackgroundColor(bg))?;}
        queue!(self.out,Print(shown))?;
        if let Some(target)=target {self.hits.push(Hit{target,x,y,width:n});}
        Ok(n)
    }
}

fn mark(selected:bool)->&'static str{if selected{"> "}else{"  "}}
fn field_text(label:&str,value:&str,active:bool,columns:usize,cursor:Option<usize>,drop:bool)->String{
    let prefix=format!("{}{label}: [",mark(active));
    let end=if drop{" v]"}else{"]"};
    let inner=columns.saturating_sub(width(&prefix)+width(end));
    if inner==0{return fit(&format!("{}{label}",mark(active)),columns)}
    let text=match cursor{Some(i)=>editor(value,i,inner),None=>ellipsize(value,inner)};
    format!("{prefix}{}{end}",pad(&text,inner))
}
fn check_text(label:&str,value:bool,active:bool)->String{format!("{}[{}] {label}",mark(active),if value{'x'}else{' '})}
fn btn_text(label:&str,active:bool)->String{format!("{}[ {label} ]",mark(active))}
fn progress(received:u64,total:Option<u64>,columns:usize)->String{
    let Some(total)=total.filter(|n|*n>0)else{return "[---] Получение файла...".into()};
    if received>=total{return "Проверяем файл...".into()}
    let frac=(received as f64/total as f64).clamp(0.,1.);
    let n=columns.saturating_sub(11).clamp(3,24);let done=(frac*n as f64) as usize;
    format!("[{}{}] {:>5.1}%","#".repeat(done),"-".repeat(n-done),(frac*100.).min(99.9))
}
fn bytes(n:u64)->String{if n<1024{format!("{n} B")}else if n<1024*1024{format!("{:.1} KiB",n as f64/1024.)}else if n<1024*1024*1024{format!("{:.1} MiB",n as f64/1048576.)}else{format!("{:.1} GiB",n as f64/1073741824.)}}
fn rate(model:&Model,columns:usize)->String{
    let valid=model.speed.is_finite()&&model.speed>0.;
    let speed=if valid{format!("{}/s",bytes(model.speed as u64))}else{"--/s".into()};
    match model.total.filter(|n|*n>0){
        Some(t)=>{let seconds=if valid{(t.saturating_sub(model.received) as f64/model.speed).ceil()}else{f64::INFINITY};
            let eta=if seconds.is_finite()&&seconds<=86400. {let s=seconds as u64;format!("{:02}:{:02}:{:02}",s/3600,(s/60)%60,s%60)}else{"--:--".into()};
            let full=format!("{}/{} {speed} ETA {eta}",bytes(model.received),bytes(t));
            if width(&full)>columns{format!("{speed} ETA {eta}")}else{full}},
        None=>{let full=format!("{}  {speed}",bytes(model.received));if width(&full)>columns{speed}else{full}},
    }
}
fn body_tone(active:bool,editable:bool)->Tone{if active&&editable{Tone::Focus}else if editable{Tone::Normal}else{Tone::Muted}}

/// Paint the dashboard from the current model. No terminal modes are changed.
/// Layout is recalculated on every resize; each focus hit corresponds exactly
/// to its visible control. A narrow terminal keeps all essential rows at 32x17.
pub fn render(out:&mut impl Write,model:&Model,width:u16,height:u16)->io::Result<Vec<Hit>>{
    if width<2||height==0{return Ok(Vec::new())}
    let theme=Palette::current();
    if theme.enabled{queue!(out,SetBackgroundColor(theme.bg),SetForegroundColor(theme.fg))?;}
    queue!(out,MoveTo(0,0),Clear(ClearType::All))?;
    let x=1;let columns=usize::from(width.saturating_sub(2)).min(92);
    let mut p=Painter{out,cols:width,rows:height,theme,hits:Vec::new()};
    // This title is never replaced by a modal or dropdown.
    let title="КАДР / Kinescope";
    p.put(x,0,title,Tone::Brand,None)?;
    let version=format!("v{}",env!("CARGO_PKG_VERSION"));
    if columns>=width_of(title)+width_of(&version)+3 {
        p.put(x+(columns-width_of(&version)) as u16,0,&version,Tone::Muted,None)?;
    }
    if height<10||width<24||(model.phase==Phase::Done&&height<13){
        draw_compact(&mut p,model,columns)?;
        if p.theme.enabled{queue!(p.out,ResetColor)?;}
        p.out.flush()?;
        return Ok(p.hits);
    }
    p.put(x,1,if model.local_test{"Бесплатный MP4 / ТЕСТ"}else{"Бесплатный MP4-загрузчик"},Tone::Muted,None)?;
    if model.text_selected(){p.put(x,2,"Ctrl+A: весь текст выделен",Tone::Brand,None)?;}else{p.put(x,2,&"-".repeat(columns),Tone::Muted,None)?;}

    let editable=matches!(model.phase,Phase::Form|Phase::Failed);
    let active_url=editable && model.focus==Focus::Url && !model.dropdown;
    let shown_url=if active_url {model.form.url.clone()}else{masked_url(&model.form.url)};
    let url_cursor=active_url.then(||model.cursor());
    let url=field_text("Ссылка",&shown_url,active_url,columns,url_cursor,false);
    p.put(x,3,&url,body_tone(active_url,editable),if editable&&!model.dropdown{Some(Target::Focus(Focus::Url))}else{None})?;
    let active_quality=editable && model.focus==Focus::Quality;
    let quality=field_text("Качество",quality_label(model.form.quality),active_quality,columns,None,true);
    p.put(x,4,&quality,body_tone(active_quality,editable),if editable&&!model.dropdown{Some(Target::Focus(Focus::Quality))}else{None})?;

    if editable && model.dropdown{
        let visible=usize::from(height.saturating_sub(7)).min(7).max(1);
        let chosen=model.form.quality.min(6);
        let start=chosen.saturating_sub(visible-1).min(7-visible);
        for (row,i) in (start..(start+visible).min(7)).enumerate(){
            let active=i==chosen;
            let option=format!("{}[{}] {}",mark(active),if active{'x'}else{' '},quality_label(i));
            p.put(x,5+row as u16,&ellipsize(&option,columns),if active{Tone::Focus}else{Tone::Normal},Some(Target::Quality(i)))?;
        }
        p.put(x,5+visible as u16,&ellipsize("Enter/клик - выбрать | Esc - назад",columns),Tone::Muted,None)?;
    } else {
        let active_folder=editable&&model.focus==Focus::Folder;
        let folder=field_text("Папка",&model.form.folder,active_folder,columns,active_folder.then(||model.cursor()),false);
        p.put(x,5,&folder,body_tone(active_folder,editable),editable.then_some(Target::Focus(Focus::Folder)))?;
        let active_perm=editable&&model.focus==Focus::Permission;
        let perm=check_text("Есть права на скачивание",model.form.authorized,active_perm);
        p.put(x,6,&ellipsize(&perm,columns),body_tone(active_perm,editable),editable.then_some(Target::Focus(Focus::Permission)))?;
        let mut row=7;
        if model.need_attachment && !model.local_test{
            let active=editable&&model.focus==Focus::Attachment;
            let attachment=check_text("Из кнопки скачивания",model.form.attachment,active);
            p.put(x,row,&ellipsize(&attachment,columns),body_tone(active,editable),editable.then_some(Target::Focus(Focus::Attachment)))?;row+=1;
        }
        if editable{
            let download=btn_text("Скачать",model.focus==Focus::Download);
            let n=p.put(x,row,&download,if model.focus==Focus::Download{Tone::Focus}else if model.can_submit(){Tone::Brand}else{Tone::Disabled},Some(Target::Focus(Focus::Download)))?;
            let exit=btn_text("Выход",model.focus==Focus::Exit);
            p.put(x+n+1,row,&exit,if model.focus==Focus::Exit{Tone::Focus}else{Tone::Normal},Some(Target::Focus(Focus::Exit)))?;
            row+=1;
            // Keep the actionable status visible without wrapping beyond a cell row.
            let status=if model.status.is_empty(){"Вставьте ссылку и выберите Скачать"}else{&model.status};
            put_status(&mut p,x,row,status,columns,if model.phase==Phase::Failed{Tone::Error}else{Tone::Muted})?;
            if height>row+2{
                let hint=if columns>=45{"Tab | Ctrl+Y/клик - права; Enter - действие"}else{"Ctrl+Y/клик - права | Enter"};
                p.put(x,height-1,&ellipsize(hint,columns),Tone::Muted,None)?;
            }
        } else if model.phase==Phase::Running{
            p.put(x,row,&btn_text("Отмена",model.focus==Focus::Cancel),if model.focus==Focus::Cancel{Tone::Focus}else{Tone::Normal},Some(Target::Focus(Focus::Cancel)))?;row+=1;
            let text=progress(model.received,model.total,columns);
            p.put(x,row,&ellipsize(&text,columns),Tone::Brand,None)?;row+=1;
            p.put(x,row,&ellipsize(&rate(model,columns),columns),Tone::Muted,None)?;row+=1;
            put_status(&mut p,x,row,&model.status,columns,Tone::Muted)?;
            if height>row+2{p.put(x,height-1,&ellipsize("Esc или Отмена - остановить",columns),Tone::Muted,None)?;}
        }else{
            p.put(x,row,"[OK] Готово",Tone::Success,None)?;row+=1;
            if let Some(result)=&model.result{
                put_status(&mut p,x,row,result,columns,Tone::Normal)?;row+=2;
                p.put(x,row,&btn_text("Открыть папку",model.focus==Focus::OpenFolder),if model.focus==Focus::OpenFolder{Tone::Focus}else{Tone::Brand},Some(Target::Focus(Focus::OpenFolder)))?;row+=1;
            }
            let n=p.put(x,row,&btn_text("Новое видео",model.focus==Focus::New),if model.focus==Focus::New{Tone::Focus}else{Tone::Normal},Some(Target::Focus(Focus::New)))?;
            let exit=btn_text("Выход",model.focus==Focus::Exit);
            let (exit_x,exit_row)=if usize::from(n)+1+width_of(&exit)>columns{(x,row+1)}else{(x+n+1,row)};
            p.put(exit_x,exit_row,&exit,if model.focus==Focus::Exit{Tone::Focus}else{Tone::Normal},Some(Target::Focus(Focus::Exit)))?;
            row=exit_row;
            if !model.status.is_empty(){put_status(&mut p,x,row+1,&model.status,columns,Tone::Muted)?;}
            if height>row+3{p.put(x,height-1,&ellipsize("Tab/клик/Enter - действие",columns),Tone::Muted,None)?;}
        }
    }
    if p.theme.enabled{queue!(p.out,ResetColor)?;}
    p.out.flush()?;
    Ok(p.hits)
}
/// Extremely small resize: keep the current focus reachable; in Running the
/// cancel action and progress remain at the top even if the form no longer fits.
fn draw_compact<W:Write>(p:&mut Painter<'_,W>,model:&Model,columns:usize)->io::Result<()>{
    let x=1;
    if model.phase==Phase::Running{
        p.put(x,1,&btn_text("Отмена",true),Tone::Focus,Some(Target::Focus(Focus::Cancel)))?;
        p.put(x,2,&ellipsize(&progress(model.received,model.total,columns),columns),Tone::Brand,None)?;
        p.put(x,3,&ellipsize(&rate(model,columns),columns),Tone::Muted,None)?;
        return Ok(());
    }
    if model.phase==Phase::Done{
        p.put(x,1,"[OK] Готово",Tone::Success,None)?;
        if p.rows<6||columns<18{
            let label=match model.focus{Focus::OpenFolder=>"Открыть папку",Focus::Exit=>"Выход",_=>"Новое видео"};
            p.put(x,2,&btn_text(label,true),Tone::Focus,Some(Target::Focus(model.focus)))?;
            p.put(x,3,"Tab/Enter",Tone::Muted,None)?;
        }else{
            let mut row=2;
            if let Some(result)=&model.result{
                p.put(x,row,&ellipsize(result,columns),Tone::Muted,None)?;row+=1;
                p.put(x,row,&btn_text("Открыть папку",model.focus==Focus::OpenFolder),if model.focus==Focus::OpenFolder{Tone::Focus}else{Tone::Brand},Some(Target::Focus(Focus::OpenFolder)))?;row+=1;
            }
            p.put(x,row,&btn_text("Новое видео",model.focus==Focus::New),if model.focus==Focus::New{Tone::Focus}else{Tone::Normal},Some(Target::Focus(Focus::New)))?;
            p.put(x,row+1,&btn_text("Выход",model.focus==Focus::Exit),if model.focus==Focus::Exit{Tone::Focus}else{Tone::Normal},Some(Target::Focus(Focus::Exit)))?;
            if p.rows>row+2{p.put(x,row+2,"Tab/клик/Enter",Tone::Muted,None)?;}
        }
        return Ok(());
    }
    if model.dropdown{
        let available=usize::from(p.rows.saturating_sub(2)).clamp(1,7);
        let selected=model.form.quality.min(6);
        let start=selected.saturating_sub(available-1).min(7-available);
        for (row,i) in (start..(start+available).min(7)).enumerate(){
            p.put(x,1+row as u16,&format!("{}{}",mark(i==selected),quality_label(i)),if i==selected{Tone::Focus}else{Tone::Normal},Some(Target::Quality(i)))?;
        }
        return Ok(());
    }
    let text=match model.focus{
        Focus::Url=>field_text("Ссылка",&model.form.url,true,columns,Some(model.cursor()),false),
        Focus::Quality=>field_text("Качество",quality_label(model.form.quality),true,columns,None,true),
        Focus::Folder=>field_text("Папка",&model.form.folder,true,columns,Some(model.cursor()),false),
        Focus::Permission=>check_text("Есть права",model.form.authorized,true),
        Focus::Attachment=>check_text("Из кнопки",model.form.attachment,true),
        Focus::Download=>btn_text("Скачать",true),Focus::New=>btn_text("Новое видео",true),Focus::Exit=>btn_text("Выход",true),_=>btn_text("Выход",true),
    };
    p.put(x,1,&text,Tone::Focus,Some(Target::Focus(model.focus)))?;
    p.put(x,2,if model.text_selected(){"Текст выделен"}else if matches!(model.focus,Focus::Permission|Focus::Attachment){"Ctrl+Y/клик - права"}else{"Tab/Enter"},Tone::Muted,None)?;
    put_status(p,x,3,&model.status,columns,if model.phase==Phase::Failed{Tone::Error}else{Tone::Muted})?;
    Ok(())
}
fn width_of(s:&str)->usize{width(s)}
/// At most two sanitized lines, prioritized over decorative hints; use simple
/// per-cell splitting so no word wrapping or ANSI sequences can steal focus.
fn put_status<W:Write>(p:&mut Painter<'_,W>,x:u16,y:u16,text:&str,columns:usize,tone:Tone)->io::Result<()>{
    if columns==0||text.is_empty(){return Ok(())}
    let text:Vec<char>=text.chars().map(safe_cell).collect();
    let cut=if text.len()>columns{
        text[..columns].iter().rposition(|c|*c==' ').filter(|i|*i>0).unwrap_or(columns)
    }else{text.len()};
    let first:String=text.iter().take(cut).collect();
    p.put(x,y,&first,tone,None)?;
    if text.len()>cut{
        let rest:String=text.iter().skip(cut).skip_while(|c|**c==' ').collect();
        p.put(x,y+1,&ellipsize(&rest,columns),tone,None)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn exact_hit_edges(){let hits=[Hit{target:Target::Focus(Focus::Download),x:3,y:7,width:11},Hit{target:Target::Quality(2),x:1,y:8,width:5}];assert_eq!(hit_test(&hits,2,7),None);assert_eq!(hit_test(&hits,3,7),Some(Target::Focus(Focus::Download)));assert_eq!(hit_test(&hits,13,7),Some(Target::Focus(Focus::Download)));assert_eq!(hit_test(&hits,14,7),None);assert_eq!(hit_test(&hits,5,8),Some(Target::Quality(2)));assert_eq!(hit_test(&hits,6,8),None);}
    #[test] fn hostile_strings_single_cell(){assert_eq!(fit("a\x1b\u{202e}\u{200b}\nЖ中",20),"a????Ж?");assert_eq!(width(&fit("Ссылка",4)),4);assert_eq!(ellipsize("Качество",5),"Ка...");}
    #[test] fn benign_typography_stays_one_cell(){assert_eq!(fit("«Скачать» — да…\u{00a0}“OK”",40),"\"Скачать\" - да. \"OK\"");}
    #[test] fn field_clips_to_terminal(){for cols in 0..50{let s=field_text("Ссылка","https://example.test/very/long/xxxxxxxxxxxxxxxxxxxxxxxxx",true,cols,Some(43),false);assert!(width(&s)<=cols);if cols>18{assert!(s.ends_with(']'));assert!(s.contains('|'));}}}
    #[test] fn mask_private_query_and_authority(){assert_eq!(masked_url("https://user:pass@example.test/privateid?token=abc#x"),"https://example.test/...");assert!(!masked_url("opaque_secret").contains("secret"));}
    #[test] fn insertion_cursor_byte_index(){assert_eq!(editor("АБВ",2,8),"А|БВ");assert_eq!(editor("123456789",9,4),"789|");}
    #[test] fn form_all_controls_visible_narrow(){
        let model=Model::new("Downloads".into(),false);let mut out=vec![];
        let hits=render(&mut out,&model,32,17).unwrap();
        for focus in [Focus::Url,Focus::Quality,Focus::Folder,Focus::Permission,Focus::Download,Focus::Exit]{assert!(hits.iter().any(|h|h.target==Target::Focus(focus)),"{focus:?}");}
        assert!(hits.iter().all(|h|h.x+h.width<32&&h.y<17));
        assert_eq!(hits.iter().filter(|h|h.target==Target::Focus(Focus::Attachment)).count(),0);
    }
    #[test] fn dropdown_and_running_resize_still_have_targets(){
        let mut model=Model::new("Downloads".into(),false);model.focus=Focus::Quality;model.dropdown=true;let mut out=vec![];
        let hits=render(&mut out,&model,32,17).unwrap();assert_eq!(hits.len(),7);assert_eq!(hit_test(&hits,1,5),Some(Target::Quality(0)));
        model.dropdown=false;model.phase=Phase::Running;model.focus=Focus::Cancel;
        let hits=render(&mut out,&model,18,6).unwrap();assert_eq!(hit_test(&hits,1,1),Some(Target::Focus(Focus::Cancel)));
        model.phase=Phase::Done;model.result=Some("Downloads/example.mp4".into());model.focus=Focus::New;
        let hits=render(&mut out,&model,30,12).unwrap();for f in [Focus::OpenFolder,Focus::New,Focus::Exit]{assert!(hits.iter().any(|h|h.target==Target::Focus(f)));}
    }
    #[test] fn no_false_completion(){assert!(progress(100,Some(100),28).contains("Проверяем"));assert!(!progress(100,Some(100),28).contains("100.0%"));}
}
