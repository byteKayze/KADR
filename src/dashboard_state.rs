//! Unified dashboard state and input reducer. No I/O, network, or filesystem
//! operations take place here. The runtime alone executes returned actions.
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

pub const QUALITY_COUNT: usize = 7;
const URL_LIMIT: usize = 8192;
const FOLDER_LIMIT: usize = 8192;

pub fn quality_label(index: usize) -> &'static str {
    match index {
        0 => "Auto (сначала 720p)",
        1 => "720p",
        2 => "480p",
        3 => "360p",
        4 => "1080p",
        5 => "1440p",
        6 => "2160p",
        _ => "Auto (сначала 720p)",
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Form {
    pub url: String,
    pub quality: usize,
    pub folder: String,
    pub authorized: bool,
    pub attachment: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Focus { Url, Quality, Folder, Permission, Attachment, Download, Cancel, New, OpenFolder, Exit }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action { None, Start, Cancel, Exit, New, OpenFolder }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase { Form, Running, Done, Failed }

#[derive(Debug)]
pub struct Model {
    pub form: Form,
    pub focus: Focus,
    pub phase: Phase,
    pub dropdown: bool,
    pub status: String,
    pub received: u64,
    pub total: Option<u64>,
    pub speed: f64,
    pub result: Option<String>,
    pub need_attachment: bool,
    pub local_test: bool,
    url_cursor: usize,
    folder_cursor: usize,
    select_all: bool,
    dropdown_original: usize,
    // These private attestations bind each checkbox to the exact URL at the
    // moment of explicit confirmation, even if a public field is modified.
    authorized_url: Option<String>,
    attachment_url: Option<String>,
    // Most terminals report Repeat/Release; classic terminals may report
    // typematic repeats as Press. Debounce dangerous consecutive activations
    // unless a matching release or another deliberate key has intervened.
    last_activation: Option<(KeyCode, Instant)>,
}

fn is_text(focus: Focus) -> bool { matches!(focus, Focus::Url | Focus::Folder) }
fn clean_url(s: &str, local_test: bool) -> bool {
    if s.is_empty() || s.len() > URL_LIMIT || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if local_test { return directvideo::is_local_fixture_url(s); }
    // This is only preliminary syntax validation; Loader retains strict
    // scheme, destination, credentials, DNS, access and content policies.
    if !s.starts_with("https://") { return false; }
    url::Url::parse(s).is_ok_and(|u| {
        u.scheme() == "https" && u.host_str().is_some() && u.username().is_empty()
            && u.password().is_none() && u.fragment().is_none()
    })
}
fn clean_folder(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= FOLDER_LIMIT && !s.chars().any(char::is_control)
}
fn boundary(s: &str, mut pos: usize) -> usize {
    pos = pos.min(s.len());
    while !s.is_char_boundary(pos) { pos -= 1; }
    pos
}
fn previous(s: &str, pos: usize) -> usize {
    let pos = boundary(s,pos);
    s[..pos].char_indices().last().map_or(0, |(p,_)| p)
}
fn next(s: &str, pos: usize) -> usize {
    let pos = boundary(s,pos);
    s[pos..].chars().next().map_or(pos, |c| pos + c.len_utf8())
}

impl Model {
    pub fn new(folder: String, local_test: bool) -> Self {
        let folder_cursor = folder.len();
        Self {
            form: Form { url: String::new(), quality: 0, folder, authorized: false, attachment: false },
            focus: Focus::Url,
            phase: Phase::Form,
            dropdown: false,
            status: String::from("Вставьте ссылку на видео."),
            received: 0, total: None, speed: 0.0, result: None,
            need_attachment: false, local_test,
            url_cursor: 0, folder_cursor, select_all: false, dropdown_original: 0,
            authorized_url: None, attachment_url: None, last_activation: None,
        }
    }

    fn editable(&self) -> bool { matches!(self.phase, Phase::Form | Phase::Failed) }
    pub fn reset(&mut self) {
        let folder = self.form.folder.clone();
        let local = self.local_test;
        *self = Self::new(folder, local);
    }

    pub fn can_submit(&self) -> bool {
        self.editable()
            && clean_url(&self.form.url,self.local_test)
            && clean_folder(&self.form.folder)
            && self.form.quality < QUALITY_COUNT
            && self.form.authorized
            && self.authorized_url.as_deref() == Some(self.form.url.as_str())
            && (!self.need_attachment || self.form.attachment)
            && (!self.form.attachment || self.attachment_url.as_deref() == Some(self.form.url.as_str()))
            && (!self.local_test || !self.form.attachment)
    }
    pub fn cursor(&self) -> usize {
        match self.focus {
            Focus::Url => boundary(&self.form.url,self.url_cursor),
            Focus::Folder => boundary(&self.form.folder,self.folder_cursor),
            _ => 0,
        }
    }
    pub fn text_selected(&self) -> bool { self.select_all && is_text(self.focus) }

    fn focus_list(&self) -> Vec<Focus> {
        match self.phase {
            Phase::Running => vec![Focus::Cancel],
            Phase::Done => {
                let mut v = vec![Focus::New];
                if self.result.is_some() { v.push(Focus::OpenFolder); }
                v.push(Focus::Exit);
                v
            }
            Phase::Form | Phase::Failed => {
                let mut v = vec![Focus::Url,Focus::Quality,Focus::Folder,Focus::Permission];
                if self.need_attachment && !self.local_test { v.push(Focus::Attachment); }
                v.push(Focus::Download);
                v.push(Focus::Exit);
                v
            }
        }
    }
    pub fn set_focus(&mut self, focus: Focus) {
        if !self.focus_list().contains(&focus) { return; }
        if self.focus != focus {
            if self.dropdown { self.close_quality(true); }
            self.select_all = false;
            self.focus = focus;
        }
    }
    fn move_focus(&mut self, backwards: bool) {
        let list = self.focus_list();
        let pos = list.iter().position(|f| *f == self.focus);
        let index = match pos {
            None if backwards => list.len() - 1,
            None => 0,
            Some(i) if backwards => i.checked_sub(1).unwrap_or(list.len()-1),
            Some(i) => (i+1)%list.len(),
        };
        self.set_focus(list[index]);
    }
    fn normalize_focus(&mut self) {
        let list = self.focus_list();
        if !list.contains(&self.focus) { self.set_focus(list[0]); }
    }

    fn invalidate_url(&mut self) {
        self.form.authorized = false;
        self.form.attachment = false;
        self.authorized_url = None;
        self.attachment_url = None;
        self.need_attachment = false;
        self.status = if self.form.url.is_empty() { "Вставьте ссылку на видео.".into() }
            else { "Подтвердите право на скачивание.".into() };
    }
    fn toggle_permission(&mut self) {
        // A checkbox never authorizes malformed or empty input. Exact input
        // changes revoke the attestation instead of silently reusing it.
        if self.form.authorized {
            self.form.authorized = false;
            self.form.attachment = false;
            self.authorized_url = None;
            self.attachment_url = None;
            self.status = "Право на скачивание не подтверждено.".into();
        } else if clean_url(&self.form.url,self.local_test) {
            self.form.authorized = true;
            self.authorized_url = Some(self.form.url.clone());
            self.status = "Право подтверждено. Можно нажать «Скачать».".into();
        } else {
            self.status = "Сначала укажите корректную ссылку.".into();
        }
    }
    fn toggle_attachment(&mut self) {
        if !self.need_attachment || self.local_test { return; }
        if self.form.attachment {
            self.form.attachment = false;
            self.attachment_url = None;
            self.status = "Подтверждение ссылки не установлено.".into();
        } else if self.form.authorized && self.authorized_url.as_deref() == Some(self.form.url.as_str()) {
            self.form.attachment = true;
            self.attachment_url = Some(self.form.url.clone());
            self.status = "Источник подтверждён. Можно повторить скачивание.".into();
        } else {
            self.status = "Сначала подтвердите право на скачивание.".into();
        }
    }

    fn open_quality(&mut self) {
        self.form.quality = self.form.quality.min(QUALITY_COUNT-1);
        self.dropdown_original = self.form.quality;
        self.dropdown = true;
    }
    fn close_quality(&mut self, commit: bool) {
        if !commit { self.form.quality = self.dropdown_original; }
        self.dropdown = false;
    }
    fn quality_step(&mut self, backwards: bool) {
        let current = self.form.quality.min(QUALITY_COUNT-1);
        self.form.quality = if backwards { current.checked_sub(1).unwrap_or(QUALITY_COUNT-1) }
            else { (current+1)%QUALITY_COUNT };
    }
    pub fn choose_quality(&mut self, index: usize) -> Action {
        if self.editable() && self.dropdown && index < QUALITY_COUNT {
            self.form.quality = index;
            self.dropdown = false;
            self.set_focus(Focus::Quality);
        }
        Action::None
    }

    fn submit(&mut self) -> Action {
        if self.can_submit() { return Action::Start; }
        if !clean_url(&self.form.url,self.local_test) {
            self.status = "Укажите корректную ссылку.".into();
            self.set_focus(Focus::Url);
        } else if !clean_folder(&self.form.folder) {
            self.status = "Укажите папку сохранения.".into();
            self.set_focus(Focus::Folder);
        } else if self.form.quality >= QUALITY_COUNT {
            self.status = "Выберите качество.".into();
            self.set_focus(Focus::Quality);
        } else if !self.form.authorized || self.authorized_url.as_deref() != Some(self.form.url.as_str()) {
            // Recover from a programmatic edit of the public URL/form fields,
            // never treat the visible checkbox alone as an attestation.
            self.invalidate_url();
            self.status = "Подтвердите право на скачивание.".into();
            self.set_focus(Focus::Permission);
        } else if self.need_attachment || self.form.attachment {
            self.form.attachment = false;
            self.attachment_url = None;
            self.status = "Подтвердите ссылку из официальной кнопки скачивания.".into();
            self.set_focus(Focus::Attachment);
        } else {
            self.status = "Скачивание пока недоступно.".into();
        }
        Action::None
    }
    /// Mouse reducer: runtime calls only on matched press/release of the same
    /// currently drawn hitbox, not from pointer hover or MouseDown.
    pub fn activate(&mut self, focus: Focus) -> Action {
        if !self.focus_list().contains(&focus) { return Action::None; }
        self.set_focus(focus);
        match focus {
            Focus::Url | Focus::Folder => { self.select_all = false; Action::None }
            Focus::Quality => {
                if self.dropdown { self.close_quality(true); } else { self.open_quality(); }
                Action::None
            }
            Focus::Permission => { self.toggle_permission(); Action::None }
            Focus::Attachment => { self.toggle_attachment(); Action::None }
            Focus::Download => self.submit(),
            Focus::Cancel => Action::Cancel,
            Focus::New => Action::New,
            Focus::OpenFolder => if self.result.is_some() { Action::OpenFolder } else { Action::None },
            Focus::Exit => Action::Exit,
        }
    }

    fn text_parts(&mut self) -> (&mut String, &mut usize) {
        match self.focus {
            Focus::Url => (&mut self.form.url,&mut self.url_cursor),
            _ => (&mut self.form.folder,&mut self.folder_cursor),
        }
    }
    fn update_text_status(&mut self, changed: bool) {
        if !changed { return; }
        if self.focus == Focus::Url { self.invalidate_url(); }
        else { self.status = "Папка сохранения изменена.".into(); }
    }
    fn replace_text(&mut self, value: &str) -> bool {
        let limit = if self.focus == Focus::Url { URL_LIMIT } else { FOLDER_LIMIT };
        let replace_all = self.select_all;
        let (text,cursor) = self.text_parts();
        let pos = boundary(text,*cursor);
        let range = if replace_all { 0..text.len() } else { pos..pos };
        if text.len().saturating_sub(range.len()).saturating_add(value.len()) > limit { return false; }
        let changed = &text[range.clone()] != value;
        let start = range.start;
        text.replace_range(range,value);
        *cursor = start + value.len();
        self.select_all = false;
        self.update_text_status(changed);
        true
    }
    fn erase(&mut self, backwards: bool) {
        let replace_all = self.select_all;
        let (text,cursor) = self.text_parts();
        let pos = boundary(text,*cursor);
        let range = if replace_all { 0..text.len() } else if backwards { previous(text,pos)..pos }
            else { pos..next(text,pos) };
        let changed = !range.is_empty();
        let start = range.start;
        text.replace_range(range,"");
        *cursor = start;
        self.select_all = false;
        self.update_text_status(changed);
    }
    fn move_cursor(&mut self, code: KeyCode) {
        let selected = self.select_all;
        let (text,cursor) = self.text_parts();
        let pos = boundary(text,*cursor);
        *cursor = match code {
            KeyCode::Home => 0,
            KeyCode::End => text.len(),
            KeyCode::Left if selected => 0,
            KeyCode::Right if selected => text.len(),
            KeyCode::Left => previous(text,pos),
            KeyCode::Right => next(text,pos),
            _ => pos,
        };
        self.select_all = false;
    }
    pub fn handle_paste(&mut self, value: String) {
        if !self.editable() || !is_text(self.focus) || self.dropdown { return; }
        // Reject embedded newlines/control characters and multiline URLs;
        // never turn a malformed paste into another URL by stripping content.
        let mut value = value.trim_matches(|c: char| c.is_whitespace());
        if self.focus == Focus::Folder {
            value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
        }
        let valid = !value.is_empty() && !value.chars().any(|c| c.is_control()
            || (self.focus == Focus::Url && c.is_whitespace()));
        if !valid || !self.replace_text(value) {
            // An attempted source replacement must not leave a stale grant.
            if self.focus == Focus::Url { self.invalidate_url(); }
            self.status = "Вставьте одну корректную строку.".into();
        }
    }
    fn text_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('a'|'A') if ctrl && !alt && key.kind == KeyEventKind::Press => self.select_all = true,
            KeyCode::Char('u'|'U') if ctrl && !alt && key.kind == KeyEventKind::Press => {
                self.select_all = true;
                self.erase(true);
            }
            KeyCode::Backspace => self.erase(true),
            KeyCode::Delete => self.erase(false),
            code @ (KeyCode::Left|KeyCode::Right|KeyCode::Home|KeyCode::End) => self.move_cursor(code),
            KeyCode::Char(c) if !ctrl && !alt && !key.modifiers.contains(KeyModifiers::SUPER)
                && !c.is_control() && !(self.focus == Focus::Url && c.is_whitespace()) => {
                let mut buf = [0;4];
                if !self.replace_text(c.encode_utf8(&mut buf)) {
                    self.status = "Слишком длинная строка.".into();
                }
            }
            _ => {}
        }
    }

    // Only security/side-effect activations are debounced. A terminal with
    // real key-up events resets immediately; legacy typematic Press events
    // cannot repeatedly toggle or launch from one physical hold in the usual
    // repeat interval. Mouse actions use the runtime's matched click gate.
    fn permit_activation(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press { return false; }
        let now = Instant::now();
        let repeat = self.last_activation.is_some_and(|(code,at)| {
            code == key.code && now.duration_since(at) < Duration::from_millis(650)
        });
        self.last_activation = Some((key.code,now));
        !repeat
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            if self.last_activation.is_some_and(|(c,_)| c == key.code) { self.last_activation = None; }
            return Action::None;
        }
        let press = key.kind == KeyEventKind::Press;
        self.normalize_focus();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let unmodified = !ctrl && !alt && !key.modifiers.contains(KeyModifiers::SUPER);
        if crate::hotkeys::cancel_key(key) {
            return if self.phase == Phase::Running { Action::Cancel } else { Action::Exit };
        }
        if press && self.last_activation.is_some_and(|(c,_)| c != key.code) {
            self.last_activation = None;
        }
        // A legacy Windows console can deliver clipboard paste as plain
        // typed characters (including Tab/Space/Enter), not Event::Paste.
        // Require an explicit Control modifier for keyboard attestation.
        if self.editable() && matches!(self.focus,Focus::Permission|Focus::Attachment)
            && crate::hotkeys::permission_key(key)
        {
            if self.permit_activation(key) { return self.activate(self.focus); }
            return Action::None;
        }
        if self.dropdown && self.editable() {
            if !unmodified { return Action::None; }
            match key.code {
                KeyCode::Up|KeyCode::Left => self.quality_step(true),
                KeyCode::Down|KeyCode::Right => self.quality_step(false),
                KeyCode::Home => self.form.quality = 0,
                KeyCode::End => self.form.quality = QUALITY_COUNT-1,
                KeyCode::Enter|KeyCode::Char(' ') if press => self.close_quality(true),
                KeyCode::Esc if press => self.close_quality(false),
                KeyCode::Tab if press => { self.close_quality(true); self.move_focus(false); }
                KeyCode::BackTab if press => { self.close_quality(true); self.move_focus(true); }
                _ => {}
            }
            return Action::None;
        }
        if unmodified && press && key.code == KeyCode::Esc {
            return if self.phase == Phase::Running { Action::Cancel } else { Action::Exit };
        }
        if unmodified && matches!(key.code,KeyCode::Tab|KeyCode::BackTab) {
            self.move_focus(key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT));
            return Action::None;
        }
        if is_text(self.focus) && self.editable() {
            if key.code == KeyCode::Enter && press && unmodified {
                self.move_focus(false);
            } else if matches!(key.code,KeyCode::Up|KeyCode::Down) && unmodified {
                self.move_focus(key.code == KeyCode::Up);
            } else {
                self.text_key(key);
            }
            return Action::None;
        }
        if !unmodified { return Action::None; }
        if self.focus == Focus::Quality && self.editable() {
            match key.code {
                KeyCode::Left|KeyCode::Up => self.quality_step(true),
                KeyCode::Right|KeyCode::Down => self.quality_step(false),
                KeyCode::Enter|KeyCode::Char(' ') if press => self.open_quality(),
                _ => {}
            }
            return Action::None;
        }
        if matches!(key.code,KeyCode::Up|KeyCode::Left|KeyCode::Down|KeyCode::Right) {
            self.move_focus(matches!(key.code,KeyCode::Up|KeyCode::Left));
            return Action::None;
        }
        // Keyboard rights confirmation is Ctrl+Y only (above). Unmodified
        // characters and whitespace from typed or pasted input never grant it.
        if matches!(self.focus,Focus::Permission|Focus::Attachment) {
            return Action::None;
        }
        // Space is reserved for quality selection; action buttons require
        // explicit Enter or a matched pointer click.
        if key.code == KeyCode::Enter && self.permit_activation(key) {
            return self.activate(self.focus);
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn press(c: KeyCode) -> KeyEvent { KeyEvent::new(c,KeyModifiers::NONE) }
    fn repeat(c: KeyCode) -> KeyEvent { KeyEvent::new_with_kind(c,KeyModifiers::NONE,KeyEventKind::Repeat) }
    fn consent(kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(KeyCode::Char('y'),KeyModifiers::CONTROL,kind)
    }
    fn release(c: KeyCode) -> KeyEvent { KeyEvent::new_with_kind(c,KeyModifiers::NONE,KeyEventKind::Release) }
    fn model() -> Model { Model::new("C:\\Users\\Test\\Downloads".into(),false) }
    fn ready() -> Model {
        let mut m = model();
        m.handle_paste("https://example.com/movie.mp4".into());
        m.activate(Focus::Permission);
        assert!(m.can_submit());
        m
    }
    #[test]
    fn permission_default_false_no_submit_from_url() {
        let mut m=model();
        assert!(!m.can_submit());
        m.handle_paste("https://example.com/movie.mp4".into());
        assert_eq!(m.handle_key(press(KeyCode::Enter)),Action::None);
        assert_eq!(m.focus,Focus::Quality);
        m.set_focus(Focus::Permission);
        assert_eq!(m.handle_key(press(KeyCode::Enter)),Action::None);
        assert!(!m.form.authorized);
        assert_eq!(m.activate(Focus::Download),Action::None);
        assert_eq!(m.focus,Focus::Permission);
        assert_eq!(m.handle_key(consent(KeyEventKind::Press)),Action::None);
        assert!(m.form.authorized);
        assert!(m.can_submit());
        assert_eq!(m.activate(Focus::Download),Action::Start);
    }
    #[test]
    fn permission_repeats_and_releases() {
        let mut m=model();
        m.handle_paste("https://example.com/movie.mp4".into());
        m.set_focus(Focus::Permission);
        m.handle_key(consent(KeyEventKind::Press));
        assert!(m.form.authorized);
        m.handle_key(consent(KeyEventKind::Repeat));
        m.handle_key(consent(KeyEventKind::Press));
        assert!(m.form.authorized);
        m.handle_key(consent(KeyEventKind::Release));
        m.handle_key(consent(KeyEventKind::Press));
        assert!(!m.form.authorized);
    }
    #[test]
    fn stale_enter_does_not_cancel_new_transfer() {
        let mut m=ready();
        m.set_focus(Focus::Download);
        assert_eq!(m.handle_key(press(KeyCode::Enter)),Action::Start);
        m.phase=Phase::Running;
        assert_eq!(m.handle_key(press(KeyCode::Enter)),Action::None);
        assert_eq!(m.handle_key(repeat(KeyCode::Enter)),Action::None);
        m.handle_key(release(KeyCode::Enter));
        assert_eq!(m.handle_key(press(KeyCode::Enter)),Action::Cancel);
    }
    #[test]
    fn legacy_plain_paste_keys_cannot_grant_rights_or_start() {
        let mut m=model();
        m.handle_paste("https://example.com/movie.mp4".into());
        m.set_focus(Focus::Permission);
        for code in [KeyCode::Char(' '),KeyCode::Enter,KeyCode::Char('y'),KeyCode::Char('Y')] {
            assert_eq!(m.handle_key(press(code)),Action::None);
            assert!(!m.form.authorized);
        }
        assert_eq!(m.handle_key(KeyEvent::new(KeyCode::Char('y'),KeyModifiers::CONTROL|KeyModifiers::ALT)),Action::None);
        assert!(!m.form.authorized);
        m.handle_key(press(KeyCode::Tab));
        assert_eq!(m.focus,Focus::Download);
        assert_eq!(m.handle_key(press(KeyCode::Enter)),Action::None);
        assert!(!m.form.authorized);
        m.set_focus(Focus::Permission);
        m.handle_key(consent(KeyEventKind::Repeat));
        assert!(!m.form.authorized);
        m.handle_key(consent(KeyEventKind::Press));
        assert!(m.form.authorized);
        m.set_focus(Focus::Download);
        assert_eq!(m.handle_key(press(KeyCode::Char(' '))),Action::None);
        m.need_attachment=true;
        m.set_focus(Focus::Attachment);
        for code in [KeyCode::Char(' '),KeyCode::Enter,KeyCode::Char('y')] {
            assert_eq!(m.handle_key(press(code)),Action::None);
            assert!(!m.form.attachment);
        }
        m.handle_key(consent(KeyEventKind::Press));
        assert!(m.form.attachment);
        assert!(m.can_submit());
    }
    #[test]
    fn exact_url_binding_and_edit_invalidates() {
        let mut m=ready();
        m.form.url.push('x');
        assert!(!m.can_submit());
        assert_eq!(m.activate(Focus::Download),Action::None);
        assert!(!m.form.authorized);
        m.activate(Focus::Permission);
        assert!(m.can_submit());
        m.set_focus(Focus::Url);
        m.handle_key(press(KeyCode::Backspace));
        assert!(!m.form.authorized && !m.can_submit());
    }
    #[test]
    fn paste_rejects_embedded_newlines_without_rewriting() {
        let mut m=ready();
        let old=m.form.url.clone();
        m.set_focus(Focus::Url);
        m.handle_key(KeyEvent::new(KeyCode::Char('a'),KeyModifiers::CONTROL));
        m.handle_paste("https://example.com/a.mp4\nhttps://example.com/b.mp4".into());
        assert_eq!(m.form.url,old);
        assert!(!m.form.authorized);
        m.handle_paste("  https://example.com/c.mp4\r\n ".into());
        assert_eq!(m.form.url,"https://example.com/c.mp4");
        assert!(!m.form.authorized);
    }
    #[test]
    fn utf8_editing_never_splits_characters_and_folder_keeps_permission() {
        let mut m=ready();
        m.set_focus(Focus::Folder);
        m.handle_key(KeyEvent::new(KeyCode::Char('a'),KeyModifiers::CONTROL));
        m.handle_paste("C:\\Видео🎬".into());
        assert_eq!(m.form.folder,"C:\\Видео🎬");
        m.handle_key(press(KeyCode::Left));
        m.handle_key(press(KeyCode::Backspace));
        assert_eq!(m.form.folder,"C:\\Виде🎬");
        m.handle_key(press(KeyCode::Delete));
        assert_eq!(m.form.folder,"C:\\Виде");
        assert!(m.can_submit());
    }
    #[test]
    fn quality_rc2_order_and_dropdown_cancel() {
        let mut m=model();
        assert_eq!(quality_label(0),"Auto (сначала 720p)");
        assert_eq!((1..QUALITY_COUNT).map(quality_label).collect::<Vec<_>>(),["720p","480p","360p","1080p","1440p","2160p"]);
        m.activate(Focus::Quality);
        assert!(m.dropdown);
        m.handle_key(press(KeyCode::Down));
        assert_eq!(m.form.quality,1);
        assert_eq!(m.handle_key(press(KeyCode::Esc)),Action::None);
        assert!(!m.dropdown);
        assert_eq!(m.form.quality,0);
        m.activate(Focus::Quality);
        m.choose_quality(5);
        assert!(!m.dropdown);
        assert_eq!(m.form.quality,5);
    }
    #[test]
    fn attachment_requires_separate_exact_attestation() {
        let mut m=ready();
        m.need_attachment=true;
        assert!(!m.can_submit());
        m.activate(Focus::Attachment);
        assert!(m.can_submit());
        m.set_focus(Focus::Url);
        m.handle_key(press(KeyCode::Backspace));
        assert!(!m.form.authorized && !m.form.attachment && !m.need_attachment);
        assert!(!m.can_submit());
    }
    #[test]
    fn running_and_done_actions_respect_phase() {
        let mut m=ready();
        m.phase=Phase::Running;
        assert_eq!(m.activate(Focus::Download),Action::None);
        assert_eq!(m.handle_key(press(KeyCode::Esc)),Action::Cancel);
        assert_eq!(m.activate(Focus::Cancel),Action::Cancel);
        m.phase=Phase::Done;
        assert_eq!(m.activate(Focus::OpenFolder),Action::None);
        m.result=Some("test.mp4".into());
        assert_eq!(m.activate(Focus::OpenFolder),Action::OpenFolder);
        assert_eq!(m.activate(Focus::New),Action::New);
        m.phase=Phase::Failed;
        assert_eq!(m.activate(Focus::New),Action::None);
        let folder=m.form.folder.clone();
        m.reset();
        assert_eq!(m.form.folder,folder);
        assert!(!m.can_submit() && m.result.is_none());
    }
    #[test]
    fn safe_local_mode_and_limits() {
        let mut m = Model::new("out".into(),true);
        m.handle_paste("https://example.com/movie.mp4".into());
        m.activate(Focus::Permission);
        assert!(!m.can_submit());
        m.set_focus(Focus::Url);
        m.handle_key(KeyEvent::new(KeyCode::Char('a'),KeyModifiers::CONTROL));
        m.handle_paste("http://127.0.0.1:8080/movie.mp4".into());
        m.activate(Focus::Permission);
        assert!(m.can_submit());
        m.set_focus(Focus::Url);
        m.handle_paste("x".repeat(URL_LIMIT));
        assert!(!m.form.authorized);
        assert!(m.form.url.len() <= URL_LIMIT);
    }
}
