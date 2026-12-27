//! Interactive, terminal-only selection. This module owns only presentation
//! and input; callers retain all access, validation and download decisions.
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
        MouseButton, MouseEventKind,
    },
    execute, queue,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    io::{self, IsTerminal, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
static ACTIVE: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Call from the app's Ctrl-C handler before process::exit. While a selector
/// owns raw mode, let its event loop clean up rather than terminate immediately.
pub fn request_interrupt_if_active() -> bool {
    if ACTIVE.load(Ordering::SeqCst) {
        INTERRUPTED.store(true, Ordering::SeqCst);
        true
    } else {
        false
    }
}

const MIN_WIDTH: u16 = 34;
const MIN_HEIGHT: u16 = 7;
const FIRST_ROW: u16 = 3;
const BUTTON_LEFT: u16 = 1;
const BUTTON_PREFIX: usize = 6; // "> [x] " or "  [ ] "
const TRANSITION_QUIET: Duration = Duration::from_millis(80);
const TRANSITION_LIMIT: Duration = Duration::from_millis(320);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Selection {
    Selected(usize),
    Cancelled,
    Unavailable,
}

/// A redirected or dumb terminal must continue using the plain line-input UI.
pub fn is_supported() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && std::env::var("TERM").as_deref() != Ok("dumb")
        && terminal::size().is_ok_and(|(w, h)| w >= MIN_WIDTH && h >= MIN_HEIGHT)
}

/// Owns the terminal state even if switching to the interactive screen only
/// partially succeeded. No download or filesystem operation runs in raw mode.
struct Screen {
    stdout: io::Stdout,
    raw: bool,
    colored: bool,
    mouse_cleanup_needed: bool,
    console_modes: crate::console_modes::ConsoleModes,
}
impl Screen {
    fn open(colored: bool) -> io::Result<Self> {
        let console_modes=crate::console_modes::ConsoleModes::capture()?;
        INTERRUPTED.store(false, Ordering::SeqCst);
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(io::Error::other("terminal selector already active"));
        }
        let mut screen = Self { stdout: io::stdout(), raw: false, colored, mouse_cleanup_needed: false, console_modes };
        screen.console_modes.ensure_vt_output()?;
        terminal::enable_raw_mode()?;
        screen.raw = true;
        execute!(screen.stdout, EnterAlternateScreen, Hide)?;
        let _ = execute!(screen.stdout, EnableFocusChange);
        Ok(screen)
    }
    fn start_mouse(&mut self) {
        // Enable only after the pre-draw drain; pointer-motion cannot starve
        // an opening menu. Even a failed command may have partially enabled it.
        self.mouse_cleanup_needed = true;
        let _ = execute!(self.stdout, EnableMouseCapture);
    }
    fn stop_mouse(&mut self) {
        if self.mouse_cleanup_needed && execute!(self.stdout, DisableMouseCapture).is_ok() {
            self.mouse_cleanup_needed = false;
        }
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        // Keep cleanup commands separate so failure in one cannot prevent the others.
        if self.raw {
            let _ = execute!(self.stdout, DisableFocusChange);
            self.stop_mouse();
            if self.colored { let _ = execute!(self.stdout, ResetColor); }
            let _ = execute!(self.stdout, Show);
            let _ = execute!(self.stdout, LeaveAlternateScreen);
            let _ = self.stdout.flush();
            let _ = terminal::disable_raw_mode();
        }
        let _ = self.console_modes.restore();
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// Remove terminal controls and direction overrides. Count non-ASCII glyphs
/// conservatively as two columns unless they're ordinary Cyrillic or Latin.
fn fitted(text: &str, max_columns: usize) -> String {
    let mut result = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let ch = if ch.is_control()
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            '?'
        } else {
            ch
        };
        let width = if ch.is_ascii() || matches!(ch, '\u{00a0}'..='\u{052f}') { 1 } else { 2 };
        if used + width > max_columns { break; }
        used += width;
        result.push(ch);
    }
    result
}

/// Menu button text is uniformly single-cell ASCII/Russian in the layout.
/// Escape other characters visibly (without changing the original choice)
/// rather than drawing ambiguous-width/zero-width glyphs past the hitbox.
fn button_label(text: &str, width: u16) -> String {
    let count = usize::from(width.saturating_sub(2)).saturating_sub(BUTTON_PREFIX);
    text.chars()
        .take(count)
        .map(|ch| if (' '..='~').contains(&ch)
            || matches!(ch, '\u{0400}'..='\u{045f}' | '\u{0490}' | '\u{0491}')
        { ch } else { '?' })
        .collect::<String>().trim_end().to_owned()
}

#[derive(Clone, Copy, Debug)]
struct Menu {
    selected: usize,
    start: usize,
    len: usize,
    visible: usize,
    armed: Option<usize>,
    focused: bool,
}
impl Menu {
    fn new(len: usize, initial: usize, visible: usize) -> Self {
        let mut m = Self { selected: initial.min(len.saturating_sub(1)), start: 0, len, visible, armed: None, focused: true };
        m.reveal();
        m
    }
    fn reveal(&mut self) {
        self.start = self.start.min(self.len.saturating_sub(self.visible));
        if self.selected < self.start { self.start = self.selected; }
        if self.selected >= self.start.saturating_add(self.visible) {
            self.start = self.selected.saturating_add(1).saturating_sub(self.visible);
        }
    }
    fn resize(&mut self, height: u16) {
        self.armed = None;
        // Title + instructions + blank + one footer; leave one spare row.
        self.visible = usize::from(height.saturating_sub(FIRST_ROW + 2)).max(1);
        self.reveal();
    }
    fn move_by(&mut self, direction: i8) {
        self.armed = None;
        if self.len == 0 { return; }
        self.selected = if direction < 0 {
            self.selected.checked_sub(1).unwrap_or(self.len - 1)
        } else {
            (self.selected + 1) % self.len
        };
        self.reveal();
    }
    fn clicked(&self, x: u16, y: u16, width: u16, choices: &[String]) -> Option<usize> {
        if x < BUTTON_LEFT || x >= width.saturating_sub(1) || y < FIRST_ROW { return None; }
        let row = usize::from(y - FIRST_ROW);
        if row >= self.visible { return None; }
        let index = self.start.saturating_add(row);
        let label = button_label(choices.get(index)?, width);
        // Same start and exact displayed label as draw(), no padded blank row.
        let end = usize::from(BUTTON_LEFT) + BUTTON_PREFIX + label.chars().count();
        (usize::from(x) < end).then_some(index)
    }
    /// Hotkeys in the specifically labelled permission menu only select a
    /// value. Enter or an explicit click is still needed to accept it.
    fn permission_shortcut(&mut self, event: &Event) -> bool {
        if let Event::Key(k) = event {
            if k.kind != KeyEventKind::Press || k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) { return false; }
            match k.code {
                KeyCode::Char('y' | 'Y' | 'д' | 'Д' | '1') => self.selected = 0,
                KeyCode::Char('n' | 'N' | 'н' | 'Н' | '2') => self.selected = 1,
                _ => return false,
            }
            self.armed = None;
            self.reveal();
            return true;
        }
        false
    }
    fn input(&mut self, event: Event, width: u16, choices: &[String], yes_no: bool) -> Option<Selection> {
        match event {
            Event::FocusLost => { self.focused = false; self.armed = None; }
            Event::FocusGained => { self.focused = true; self.armed = None; }
            Event::Resize(_, _) => { self.armed = None; }
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                self.armed = None;
                if !self.focused { return None; }
                match k.code {
                    KeyCode::Up | KeyCode::Left | KeyCode::BackTab => self.move_by(-1),
                    KeyCode::Down | KeyCode::Right | KeyCode::Tab => self.move_by(1),
                    KeyCode::Home => { self.selected = 0; self.reveal(); }
                    KeyCode::End => { self.selected = self.len.saturating_sub(1); self.reveal(); }
                    KeyCode::PageUp => { self.selected = self.selected.saturating_sub(self.visible); self.reveal(); }
                    KeyCode::PageDown => { self.selected = self.selected.saturating_add(self.visible).min(self.len.saturating_sub(1)); self.reveal(); }
                    KeyCode::Enter if k.kind == KeyEventKind::Press
                        && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => return Some(Selection::Selected(self.selected)),
                    KeyCode::Esc | KeyCode::Char('q' | 'Q') if k.kind == KeyEventKind::Press => return Some(Selection::Cancelled),
                    KeyCode::Char(c @ '1'..='9') if !yes_no && k.kind == KeyEventKind::Press
                        && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                        let index = (c as usize) - ('1' as usize);
                        if index < self.len { return Some(Selection::Selected(index)); }
                    }
                    _ => {}
                }
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    self.armed = None;
                    if self.focused {
                        if let Some(index) = self.clicked(m.column, m.row, width, choices) {
                            self.selected = index;
                            self.reveal();
                            self.armed = Some(index);
                        }
                    }
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    // A release alone cannot act, nor can a release from
                    // another menu or an arm invalidated by a layout change.
                    let armed = self.armed.take();
                    if self.focused {
                        if let (Some(index), Some(hit)) = (armed, self.clicked(m.column, m.row, width, choices)) {
                            if index == hit && index == self.selected { return Some(Selection::Selected(index)); }
                        }
                    }
                }
                MouseEventKind::Moved => {
                    if self.armed.is_some() && self.clicked(m.column, m.row, width, choices) != self.armed {
                        self.armed = None;
                    }
                }
                MouseEventKind::ScrollUp => self.move_by(-1),
                MouseEventKind::ScrollDown => self.move_by(1),
                // Any drag (including starting and ending inside the button),
                // other button or scroll direction invalidates a pending click.
                _ => { self.armed = None; }
            },
            _ => {}
        }
        None
    }
}
fn is_ctrl_c(event: &Event) -> bool { matches!(event,Event::Key(k) if crate::hotkeys::cancel_key(*k)) }
fn draw(out: &mut impl Write, title: &str, choices: &[String], menu: Menu, width: u16, height: u16, yes_no: bool, accent: Option<Color>) -> io::Result<()> {
    let max = usize::from(width.saturating_sub(2));
    queue!(out, MoveTo(0, 0), Clear(ClearType::All), MoveTo(1, 0))?;
    if let Some(color) = accent { queue!(out, SetForegroundColor(color))?; }
    queue!(out, Print(fitted(title, max)))?;
    if accent.is_some() { queue!(out, ResetColor)?; }
    let hint = if yes_no {
        "Y/N / клик / Enter / Esc"
    } else if width >= 46 { "Стрелки / Tab / клик / Enter    Esc - назад" } else { "Tab / клик / Enter / Esc" };
    queue!(out, MoveTo(1, 1), Print(fitted(hint, max)))?;
    for (row, (index, label)) in choices.iter().enumerate().skip(menu.start).take(menu.visible).enumerate() {
        let marker = if index == menu.selected { "> [x]" } else { "  [ ]" };
        let label = button_label(label, width);
        queue!(out, MoveTo(BUTTON_LEFT, FIRST_ROW + row as u16))?;
        let color = accent.filter(|_| index == menu.selected);
        if let Some(color) = color { queue!(out, SetForegroundColor(color))?; }
        queue!(out, Print(format!("{marker} {label}")))?;
        if color.is_some() { queue!(out, ResetColor)?; }
    }
    queue!(out, MoveTo(1, height.saturating_sub(1)), Print(fitted(&format!("Выбрано: {} / {}", menu.selected + 1, menu.len), max)))?;
    out.flush()
}

/// Select with a complete left click on one button, or with keyboard.
/// The caller should use its existing buffered plain prompt on Unavailable.
/// No terminal state survives return, including cancellation or an I/O error.
pub fn select(title: &str, choices: &[String], initial: usize) -> io::Result<Selection> {
    finish_selection(select_impl(title, choices, initial, false))
}
/// Explicit two-choice confirmation. Choices must be [Yes, No]; Y/Д and
/// N/Н only move the highlight, never confirm the action on their own.
pub fn select_with_yes_no(title: &str, choices: &[String], initial: usize) -> io::Result<Selection> {
    if choices.len() != 2 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected Yes and No choices"));
    }
    // Fail closed even if a future caller passes an incorrect default.
    let _ = initial;
    finish_selection(select_impl(title, choices, 1, true))
}
fn finish_selection(result: io::Result<Selection>) -> io::Result<Selection> {
    // At this point Screen has been dropped. Never enter a blocking fallback
    // after a signal that arrived during opening/closing the interactive screen.
    if INTERRUPTED.swap(false, Ordering::SeqCst) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "terminal selector interrupted"));
    }
    result
}
/// Discard already queued events while raw mode still owns the terminal.
/// Require a quiet interval, bounded by a hard deadline; an input flood
/// cancels rather than forwarding stale activation into the next menu.
fn drain_transition() -> io::Result<bool> {
    let deadline = Instant::now() + TRANSITION_LIMIT;
    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "terminal selector interrupted"));
        }
        let now = Instant::now();
        if now >= deadline { return Ok(false); }
        let timeout = TRANSITION_QUIET.min(deadline.saturating_duration_since(now));
        if !event::poll(timeout)? { return Ok(timeout == TRANSITION_QUIET); }
        let ev = event::read()?;
        if is_ctrl_c(&ev) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "terminal selector interrupted"));
        }
    }
}
fn select_impl(title: &str, choices: &[String], initial: usize, yes_no: bool) -> io::Result<Selection> {
    if choices.is_empty() { return Ok(Selection::Cancelled); }
    if !is_supported() { return Ok(Selection::Unavailable); }
    let Ok((mut width, mut height)) = terminal::size() else { return Ok(Selection::Unavailable); };
    if width < MIN_WIDTH || height < MIN_HEIGHT { return Ok(Selection::Unavailable); }
    let accent = if std::env::var_os("NO_COLOR").is_some() { None }
        else if std::env::var("COLORTERM").is_ok_and(|v| matches!(v.as_str(), "truecolor" | "24bit")) {
            Some(Color::Rgb { r: 196, g: 181, b: 253 })
        } else { Some(Color::Magenta) };
    let mut screen = match Screen::open(accent.is_some()) {
        Ok(screen) => screen,
        Err(_) => return Ok(Selection::Unavailable),
    };
    if !drain_transition()? { return Ok(Selection::Cancelled); }
    // A resize may have been swallowed as stale input before the first frame.
    (width, height) = terminal::size()?;
    if width < MIN_WIDTH || height < MIN_HEIGHT { return Ok(Selection::Unavailable); }
    screen.start_mouse();
    let mut menu = Menu::new(choices.len(), initial, usize::from(height - FIRST_ROW - 2));
    let mut redraw = true;
    loop {
        if redraw {
            draw(&mut screen.stdout, title, choices, menu, width, height, yes_no, accent)?;
        }
        loop {
            if INTERRUPTED.load(Ordering::SeqCst) {
                return Ok(Selection::Cancelled);
            }
            if event::poll(Duration::from_millis(80))? { break; }
        }
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Ok(Selection::Cancelled);
        }
        let ev = event::read()?;
        if is_ctrl_c(&ev) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "terminal selector interrupted"));
        }
        let before = (menu.selected, menu.start);
        if yes_no && menu.focused && menu.permission_shortcut(&ev) {
            redraw = before != (menu.selected, menu.start);
            continue;
        }
        if let Event::Resize(w, h) = ev {
            menu.armed = None;
            if w < MIN_WIDTH || h < MIN_HEIGHT {
                screen.stop_mouse();
                if !drain_transition()? { return Ok(Selection::Cancelled); }
                return Ok(Selection::Unavailable);
            }
            width = w;
            height = h;
            menu.resize(h);
            redraw = true;
        } else {
            if let Some(selection) = menu.input(ev, width, choices, yes_no) {
                // Capture has done its job. Stop receiving pointer-motion
                // floods while discarding events queued behind the activation.
                screen.stop_mouse();
                if !drain_transition()? { return Ok(Selection::Cancelled); }
                return Ok(selection);
            }
            redraw = before != (menu.selected, menu.start);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, MouseEvent};

    #[test]
    fn keyboard_wraps_and_selects() {
        let mut m = Menu::new(3, 0, 2);
        assert_eq!(m.input(Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)), 80, &[], false), None);
        assert_eq!((m.selected, m.start), (2, 1));
        assert_eq!(m.input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), 80, &[], false), Some(Selection::Selected(2)));
        m.input(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)), 80, &[], false);
        assert_eq!((m.selected, m.start), (0, 0));
    }
    #[test]
    fn tab_and_backtab_move_selection() {
        let mut m = Menu::new(3, 0, 3);
        m.input(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)), 80, &[], false);
        assert_eq!(m.selected, 1);
        m.input(Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)), 80, &[], false);
        assert_eq!(m.selected, 0);
    }
    fn mouse(kind: MouseEventKind, x: u16, y: u16) -> Event {
        Event::Mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE })
    }
    fn down(x: u16, y: u16) -> Event { mouse(MouseEventKind::Down(MouseButton::Left), x, y) }
    fn up(x: u16, y: u16) -> Event { mouse(MouseEventKind::Up(MouseButton::Left), x, y) }
    fn labels(n: usize) -> Vec<String> { (0..n).map(|i| format!("Label {i}")).collect() }
    #[test]
    fn click_requires_matching_down_and_up_inside_exact_label() {
        let q = labels(8);
        let mut m = Menu::new(q.len(), 6, 3);
        assert_eq!(m.input(up(10, FIRST_ROW + 1), 80, &q, false), None);
        assert_eq!(m.input(down(10, FIRST_ROW + 1), 80, &q, false), None);
        assert_eq!(m.armed, Some(5));
        assert_eq!(m.selected, 5);
        assert_eq!(m.input(up(10, FIRST_ROW + 1), 80, &q, false), Some(Selection::Selected(5)));
        assert_eq!(m.input(up(10, FIRST_ROW + 1), 80, &q, false), None);
        for (x,y) in [(0,FIRST_ROW),(14,FIRST_ROW),(79,FIRST_ROW),(10,FIRST_ROW+3)] {
            assert_eq!(m.input(down(x,y), 80, &q, false), None);
            assert_eq!(m.input(up(x,y), 80, &q, false), None);
        }
    }
    #[test]
    fn drag_mismatch_outside_scroll_resize_and_focus_cancel_arm() {
        let q = labels(5);
        for interrupt in [
            mouse(MouseEventKind::Drag(MouseButton::Left), 10, FIRST_ROW),
            mouse(MouseEventKind::Moved, 70, FIRST_ROW),
            mouse(MouseEventKind::ScrollDown, 10, FIRST_ROW),
            Event::Resize(80, 8),
            Event::FocusLost, Event::FocusGained,
            Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            down(70,FIRST_ROW),
        ] {
            let mut m = Menu::new(q.len(), 0, 3);
            m.input(down(10,FIRST_ROW),80,&q,false);
            assert_eq!(m.armed,Some(0));
            assert_eq!(m.input(interrupt,80,&q,false),None);
            assert_eq!(m.armed,None);
            assert_eq!(m.input(up(10,FIRST_ROW),80,&q,false),None);
        }
        let mut m = Menu::new(q.len(), 0, 3);
        m.input(down(10,FIRST_ROW),80,&q,false);
        assert_eq!(m.input(up(10,FIRST_ROW+1),80,&q,false),None);
        assert_eq!(m.input(up(10,FIRST_ROW),80,&q,false),None);
        m.input(down(10,FIRST_ROW),80,&q,false);
        m.resize(9);
        assert_eq!(m.input(up(10,FIRST_ROW),80,&q,false),None);
    }
    #[test]
    fn repeats_cannot_activate_and_permission_digits_never_commit() {
        let q = labels(2);
        let mut m = Menu::new(q.len(), 1, 2);
        for code in [KeyCode::Enter, KeyCode::Char('1'), KeyCode::Esc, KeyCode::Char('q')] {
            let ev = Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat));
            assert!(!m.permission_shortcut(&ev));
            assert_eq!(m.input(ev,80,&q,false),None);
        }
        let digit = Event::Key(KeyEvent::new(KeyCode::Char('1'),KeyModifiers::NONE));
        assert_eq!(m.input(digit.clone(),80,&q,true),None);
        assert_eq!(m.selected,1);
        assert!(m.permission_shortcut(&digit));
        assert_eq!(m.selected,0);
        let repeat = Event::Key(KeyEvent::new_with_kind(KeyCode::Enter,KeyModifiers::NONE,KeyEventKind::Repeat));
        assert_eq!(m.input(repeat,80,&q,true),None);
        assert_eq!(m.input(Event::Key(KeyEvent::new(KeyCode::Enter,KeyModifiers::NONE)),80,&q,true),Some(Selection::Selected(0)));
    }
    #[test]
    fn drawn_label_and_hitbox_share_boundary_after_truncation() {
        let q = vec!["Да  ".to_owned(), "x\u{0301}😃".to_owned(), "a".repeat(90)];
        let m = Menu::new(q.len(),0,3);
        assert_eq!(button_label(&q[0],80),"Да");
        assert_eq!(m.clicked(8,FIRST_ROW,80,&q),Some(0));
        assert_eq!(m.clicked(9,FIRST_ROW,80,&q),None);
        assert_eq!(button_label(&q[1],80),"x??");
        assert_eq!(m.clicked(9,FIRST_ROW+1,80,&q),Some(1));
        assert_eq!(m.clicked(10,FIRST_ROW+1,80,&q),None);
        assert_eq!(button_label(&q[2],34).len(),26);
        assert_eq!(m.clicked(32,FIRST_ROW+2,34,&q),Some(2));
        assert_eq!(m.clicked(33,FIRST_ROW+2,34,&q),None);
    }
    #[test]
    fn cancelled_with_escape_and_control_c() {
        let mut m = Menu::new(2, 0, 1);
        assert_eq!(m.input(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), 80, &[], false), Some(Selection::Cancelled));
        assert!(is_ctrl_c(&Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))));
        assert!(!is_ctrl_c(&Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))));
    }
    #[test]
    fn permission_hotkeys_need_explicit_confirmation() {
        let mut m = Menu::new(2, 1, 2);
        let y = Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(m.permission_shortcut(&y));
        assert_eq!(m.selected, 0);
        assert!(m.permission_shortcut(&Event::Key(KeyEvent::new(KeyCode::Char('Н'), KeyModifiers::NONE))));
        assert_eq!(m.selected, 1);
        assert!(!m.permission_shortcut(&Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL))));
        assert_eq!(m.selected, 1);
        assert!(m.permission_shortcut(&Event::Key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE))));
        assert_eq!(m.selected, 0);
        // A numeric shortcut changes focus only; it is not a Selection result.
        assert!(m.permission_shortcut(&Event::Key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE))));
        assert_eq!(m.selected, 1);
    }
    #[test]
    fn resize_does_not_hide_current_item() {
        let mut m = Menu::new(8, 7, 5);
        m.resize(7);
        assert_eq!((m.selected, m.start, m.visible),(7, 6, 2));
        m.resize(20);
        assert_eq!(m.start,0);
    }
    #[test]
    fn avoids_control_and_bidi() {
        assert_eq!(fitted("Z\x1b\u{202e}A", 20),"Z??A");
        assert_eq!(fitted("123456", 4),"1234");
    }
}
