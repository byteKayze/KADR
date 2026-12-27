//! Single-screen dashboard runtime. All filesystem/network transfer work is
//! delegated to the backend thread; only the UI owns terminal input and output.
use crate::console_modes::ConsoleModes;
use crate::dashboard_backend::{self, Update};
use crate::dashboard_render::{self, Hit, Target};
use crate::dashboard_state::{Action, Focus, Form, Model, Phase};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture,
        EnableBracketedPaste, EnableFocusChange, EnableMouseCapture, Event, KeyCode,
        KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    execute, queue,
    style::{Print, ResetColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
const MIN_WIDTH: u16 = 30;
const MIN_HEIGHT: u16 = 12;
const TICK: Duration = Duration::from_millis(50);
const ACTIVATION_GAP: Duration = Duration::from_millis(120);

/// The application's Ctrl-C handler calls this before any process::exit. The
/// active dashboard cancels its worker and waits for cleanup itself.
pub fn request_interrupt_if_active() -> bool {
    if ACTIVE.load(Ordering::SeqCst) {
        INTERRUPTED.store(true, Ordering::SeqCst);
        true
    } else {
        false
    }
}

fn sufficient(width: u16, height: u16) -> bool {
    width >= MIN_WIDTH && height >= MIN_HEIGHT
}

pub fn is_supported() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && std::env::var("TERM").as_deref() != Ok("dumb")
        && terminal::size().is_ok_and(|(width, height)| sufficient(width, height))
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "dashboard interrupted")
}
fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "dashboard terminal unavailable")
}

/// Own raw mode, alternate screen and all input modes. Even partially
/// successful enabling commands must be paired with best-effort cleanup.
struct Screen {
    stdout: io::Stdout,
    raw: bool,
    modes: Option<ConsoleModes>,
}
impl Screen {
    fn open(outer_cancel: &AtomicBool) -> io::Result<Self> {
        if outer_cancel.load(Ordering::SeqCst) { return Err(interrupted()); }
        INTERRUPTED.store(false, Ordering::SeqCst);
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(io::Error::other("dashboard already active"));
        }
        // Catch Ctrl-C in the tiny interval before ACTIVE was published.
        if outer_cancel.load(Ordering::SeqCst) || INTERRUPTED.load(Ordering::SeqCst) {
            ACTIVE.store(false, Ordering::SeqCst);
            return Err(interrupted());
        }
        let modes = match ConsoleModes::capture() {
            Ok(modes) => modes,
            Err(_) => {
                ACTIVE.store(false, Ordering::SeqCst);
                return Err(if outer_cancel.load(Ordering::SeqCst) || INTERRUPTED.load(Ordering::SeqCst) { interrupted() } else { unsupported() });
            }
        };
        let mut screen = Self { stdout: io::stdout(), raw: false, modes: Some(modes) };
        if outer_cancel.load(Ordering::SeqCst) || INTERRUPTED.load(Ordering::SeqCst) { return Err(interrupted()); }
        if screen.modes.as_ref().is_some_and(|m|m.ensure_vt_output().is_err()){return Err(unsupported());}
        if terminal::enable_raw_mode().is_err() {
            // A partial native mode change must be restored before legacy UI
            // is considered. A restore failure is not an Unsupported fallback.
            screen.finish().map_err(io::Error::other)?;
            return Err(if outer_cancel.load(Ordering::SeqCst) || INTERRUPTED.load(Ordering::SeqCst) { interrupted() } else { unsupported() });
        }
        screen.raw = true;
        if execute!(screen.stdout, EnterAlternateScreen, Hide).is_err() {
            screen.finish().map_err(io::Error::other)?;
            return Err(if outer_cancel.load(Ordering::SeqCst) || INTERRUPTED.load(Ordering::SeqCst) { interrupted() } else { unsupported() });
        }
        // Older Windows consoles may not implement one or more VT modes. The
        // keyboard path is still usable; always attempt the inverse commands.
        let _ = execute!(screen.stdout, EnableBracketedPaste);
        let _ = execute!(screen.stdout, EnableFocusChange);
        let _ = execute!(screen.stdout, EnableMouseCapture);
        if outer_cancel.load(Ordering::SeqCst) || INTERRUPTED.load(Ordering::SeqCst) { return Err(interrupted()); }
        Ok(screen)
    }
    fn finish(&mut self) -> io::Result<()> {
        let mut cleanup = Ok(());
        if self.raw {
            // Optional unsupported features should not block restoring the
            // core screen; all essential inverse operations are attempted.
            let _ = execute!(self.stdout, DisableMouseCapture);
            let _ = execute!(self.stdout, DisableFocusChange);
            let _ = execute!(self.stdout, DisableBracketedPaste);
            let _ = execute!(self.stdout, ResetColor);
            let show = execute!(self.stdout, Show).map(|_| ());
            let leave = execute!(self.stdout, LeaveAlternateScreen).map(|_| ());
            let flush = self.stdout.flush();
            let raw = terminal::disable_raw_mode();
            cleanup = show.and(leave).and(flush).and(raw);
            self.raw = cleanup.is_err(); // permit Drop to retry failed cleanup
        }
        // Restore exact captured Win32 flags after crossterm cleanup, even if
        // an essential inverse operation failed. Surface native readback error.
        let restored = self.modes.as_mut().map_or(Ok(()), ConsoleModes::restore);
        restored.and(cleanup)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.finish();
        // The native guard may retry restore on drop; keep ACTIVE true until
        // that final retry is complete.
        drop(self.modes.take());
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

fn worker_failed() -> Update {
    Update::Failed { message: "Скачивание не завершилось. Попробуйте снова.".into(), need_attachment: false }
}

/// If any UI error unwinds run(), Drop cancels and joins the worker before
/// Screen restores the terminal. No detached download can outlive the UI.
struct Worker {
    cancel: Arc<AtomicBool>,
    updates: Receiver<Update>,
    handle: Option<JoinHandle<()>>,
    terminal_update: Option<Update>,
    started: Instant,
}
impl Worker {
    fn start(form: Form, local_test: bool, force_documented: bool) -> io::Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (send, updates) = mpsc::channel();
        let handle = thread::Builder::new().name("kadr-download".into()).spawn(move || {
            if INTERRUPTED.load(Ordering::SeqCst){worker_cancel.store(true,Ordering::SeqCst);}
            dashboard_backend::run(form, local_test, force_documented, worker_cancel, send);
        })?;
        Ok(Self { cancel, updates, handle: Some(handle), terminal_update: None, started: Instant::now() })
    }
    fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
    /// Drain a bounded number of updates per frame. A final message does not
    /// change the phase until the actual backend thread has stopped and joined.
    fn poll(&mut self, model: &mut Model) -> (bool, Option<Update>) {
        let mut changed = false;
        let mut drained = false;
        for _ in 0..128 {
            match self.updates.try_recv() {
                Ok(Update::Status(message)) => {
                    if self.terminal_update.is_none() && !self.cancel.load(Ordering::SeqCst) {
                        model.status = message;
                        changed = true;
                    }
                }
                Ok(Update::Progress { received, total }) => {
                    if self.terminal_update.is_none() {
                        model.received = received;
                        model.total = total;
                        model.speed = received as f64 / self.started.elapsed().as_secs_f64().max(0.001);
                        changed = true;
                    }
                }
                Ok(update @ (Update::Done { .. } | Update::Failed { .. })) => {
                    // A worker protocol error must never become fake success.
                    self.terminal_update = Some(if self.terminal_update.is_some() { worker_failed() } else { update });
                }
                Err(TryRecvError::Empty) => { break; }
                Err(TryRecvError::Disconnected) => {
                    if self.terminal_update.is_none() { self.cancel(); }
                    drained = true;
                    break;
                }
            }
        }
        if drained && self.handle.as_ref().is_some_and(JoinHandle::is_finished) {
            let joined = self.handle.take().expect("finished worker").join().is_ok();
            let outcome = if joined {
                self.terminal_update.take().unwrap_or_else(worker_failed)
            } else {
                worker_failed()
            };
            return (true, Some(outcome));
        }
        (changed, None)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.cancel();
            let _ = handle.join();
        }
    }
}

fn start_worker(model: &mut Model, local_test: bool, force_documented: bool) -> io::Result<Worker> {
    // Snapshot the user-approved form. The UI cannot mutate it mid-transfer.
    let form = Form {
        url: model.form.url.clone(),
        quality: model.form.quality,
        folder: model.form.folder.clone(),
        authorized: model.form.authorized,
        attachment: model.form.attachment,
    };
    let worker = Worker::start(form, local_test, force_documented)?;
    model.phase = Phase::Running;
    model.status = "Подготовка скачивания...".into();
    model.result = None;
    model.received = 0;
    model.total = None;
    model.speed = 0.0;
    model.set_focus(Focus::Cancel);
    Ok(worker)
}

fn finish_worker(model: &mut Model, result_path: &mut Option<PathBuf>, update: Update) {
    match update {
        Update::Done { path, bytes } => {
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Файл сохранён".into());
            model.phase = Phase::Done;
            model.result = Some(name);
            *result_path = Some(path);
            model.received = bytes;
            model.total = Some(bytes);
            model.status = "Готово. Файл сохранён.".into();
            model.need_attachment = false;
            model.set_focus(Focus::New);
        }
        Update::Failed { message, need_attachment } => {
            model.phase = Phase::Failed;
            model.status = message;
            model.result = None;
            *result_path = None;
            model.speed = 0.0;
            model.need_attachment = need_attachment;
            if need_attachment {
                model.form.attachment = false;
                model.set_focus(Focus::Attachment);
            } else {
                model.set_focus(Focus::Url);
            }
        }
        _ => unreachable!("worker outcome is terminal"),
    }
}

fn open_folder(model: &mut Model, path: Option<&Path>, local_test: bool) {
    if local_test {
        model.status = "Открытие папки отключено в тестовом режиме.".into();
        return;
    }
    let Some(parent) = path.and_then(Path::parent) else {
        model.status = "Нет сохранённого файла.".into();
        return;
    };
    // An absolute path is never interpreted as an option by xdg-open. Pass the
    // exact folder as a single argument; never construct or invoke a shell.
    let folder = if parent.is_absolute() { parent.to_owned() }
    else if let Ok(cwd) = std::env::current_dir() { cwd.join(parent) }
    else { model.status = "Не удалось определить папку.".into(); return; };
    if !folder.is_dir() {
        model.status = "Папка не найдена.".into();
        return;
    }
    #[cfg(windows)]
    let mut command = {
        let Some(explorer) = std::env::var_os("SystemRoot").map(PathBuf::from).map(|p| p.join("explorer.exe")) else {
            model.status = "Проводник недоступен.".into();
            return;
        };
        Command::new(explorer)
    };
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut command = Command::new("xdg-open");
    match command.arg(folder).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(mut child) => {
            // Avoid zombies without blocking terminal input on the file manager.
            let _ = thread::Builder::new().name("kadr-folder".into()).spawn(move || { let _ = child.wait(); });
            model.status = "Открываем папку...".into();
        }
        Err(_) => model.status = "Не удалось открыть папку.".into(),
    }
}

fn is_ctrl_c(key: KeyEvent) -> bool { crate::hotkeys::cancel_key(key) }
fn is_activation(key: KeyEvent, focus: Focus) -> bool {
    matches!(key.code, KeyCode::Enter | KeyCode::Esc)
        || (key.code == KeyCode::Char(' ') && !matches!(focus, Focus::Url | Focus::Folder))
        || (crate::hotkeys::permission_key(key) && matches!(focus,Focus::Permission|Focus::Attachment))
}
struct ActivationGuard {
    last: Option<(KeyCode, KeyModifiers, Instant)>,
}
impl ActivationGuard {
    fn accepts(&mut self, key: KeyEvent, focus: Focus, now: Instant) -> bool {
        if key.kind == KeyEventKind::Release {
            if self.last.is_some_and(|(code, modifiers, _)| code == key.code && modifiers == key.modifiers) {
                self.last = None;
            }
            return false;
        }
        if !is_activation(key, focus) { return true; }
        // Windows reports repeats explicitly; many VT terminals cannot. A
        // sustained sequence of same activation presses is never re-confirmed
        // merely because the form switched to another phase.
        let duplicate = self.last.is_some_and(|(code, modifiers, when)| {
            code == key.code && modifiers == key.modifiers && now.duration_since(when) < ACTIVATION_GAP
        });
        self.last = Some((key.code, key.modifiers, now));
        key.kind == KeyEventKind::Press && !duplicate
    }
}

fn same_hits(left: &[Hit], right: &[Hit]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| {
        a.target == b.target && a.x == b.x && a.y == b.y && a.width == b.width
    })
}
fn render(screen: &mut Screen, model: &Model, width: u16, height: u16) -> io::Result<Vec<Hit>> {
    let hits = dashboard_render::render(&mut screen.stdout, model, width, height)?;
    if sufficient(width, height) { return Ok(hits); }
    // Preserve the renderer's compact status/progress while a window is too
    // small; don't expose hidden or clipped actions to keyboard or mouse.
    if width > 1 && height > 0 {
        let text: String = "Увеличьте окно | Esc/Ctrl+C".chars().take(usize::from(width - 1)).collect();
        queue!(screen.stdout, MoveTo(0, height - 1), Clear(ClearType::CurrentLine), Print(text))?;
        screen.stdout.flush()?;
    }
    Ok(Vec::new())
}

pub fn run(default_folder: PathBuf, local_test: bool, force_documented: bool, outer_cancel: &AtomicBool) -> io::Result<()> {
    if outer_cancel.load(Ordering::SeqCst) { return Err(interrupted()); }
    if !is_supported() { return Err(unsupported()); }
    let Ok((width, height)) = terminal::size() else { return Err(unsupported()); };
    if !sufficient(width, height) { return Err(unsupported()); }
    let mut screen = Screen::open(outer_cancel)?;
    // Worker belongs to run_loop and is cancelled/joined on every return path
    // before finish() restores the console flags. No error after entering the
    // dashboard can fall back to another UI and accidentally start work twice.
    let result = run_loop(&mut screen, default_folder, local_test, force_documented, outer_cancel, width, height);
    let restored = screen.finish();
    restored.map_err(io::Error::other)?;
    if outer_cancel.load(Ordering::SeqCst) || INTERRUPTED.load(Ordering::SeqCst) { return Err(interrupted()); }
    match result {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => Err(io::Error::other(e)),
        other => other,
    }
}

fn run_loop(screen: &mut Screen, default_folder: PathBuf, local_test: bool, force_documented: bool,
            outer_cancel: &AtomicBool, mut width: u16, mut height: u16) -> io::Result<()> {
    let mut model = Model::new(default_folder.to_string_lossy().into_owned(), local_test);
    let mut worker: Option<Worker> = None;
    let mut result_path: Option<PathBuf> = None;
    let mut hits = Vec::new();
    let mut armed: Option<Target> = None;
    let mut focused = true;
    let mut dirty = true;
    let mut quit = false;
    let mut ctrl_c_exit = false;
    let mut blocked_until = Instant::now();
    let mut keys = ActivationGuard { last: None };

    loop {
        if INTERRUPTED.load(Ordering::SeqCst) || outer_cancel.load(Ordering::SeqCst) {
            quit = true;
            ctrl_c_exit = true;
            armed = None;
            if let Some(active) = &worker {
                if !active.cancel.load(Ordering::SeqCst) {
                    active.cancel();
                    model.status = "Отмена. Ожидаем завершения...".into();
                    dirty = true;
                }
            }
        }
        if let Some(active) = worker.as_mut() {
            let (changed, outcome) = active.poll(&mut model);
            dirty |= changed;
            if let Some(outcome) = outcome {
                // The worker has joined already; replacing it is nonblocking.
                worker = None;
                finish_worker(&mut model, &mut result_path, outcome);
                armed = None;
                blocked_until = Instant::now() + ACTIVATION_GAP;
                dirty = true;
            }
        }
        if quit && worker.is_none() { break; }
        if dirty {
            let new_hits = render(screen, &model, width, height)?;
            if !same_hits(&hits, &new_hits) { armed = None; }
            hits = new_hits;
            dirty = false;
        }
        if !event::poll(TICK)? { continue; }
        let input = event::read()?;
        if let Event::Key(key) = input {
            if is_ctrl_c(key) {
                INTERRUPTED.store(true, Ordering::SeqCst);
                continue;
            }
        }
        if quit { continue; }
        let now = Instant::now();
        let action = match input {
            Event::Resize(_, _) => {
                // Re-read the actual window size; queued event dimensions can
                // be stale after a second resize. All prior hitboxes are lost.
                (width, height) = terminal::size()?;
                armed = None;
                hits.clear();
                dirty = true;
                Action::None
            }
            Event::FocusLost => { focused = false; armed = None; Action::None }
            Event::FocusGained => { focused = true; armed = None; Action::None }
            Event::Key(key) if focused => {
                armed = None;
                if key.kind == KeyEventKind::Release {
                    // Both guards must observe Releases to clear their own
                    // debounce state. The reducer cannot activate on release.
                    let _ = keys.accepts(key, model.focus, now);
                    let _ = model.handle_key(key);
                    Action::None
                } else if !sufficient(width, height) && key.code != KeyCode::Esc {
                    Action::None
                } else if !keys.accepts(key, model.focus, now) || (now < blocked_until && is_activation(key, model.focus) && key.code != KeyCode::Esc) {
                    Action::None
                } else {
                    dirty = true;
                    model.handle_key(key)
                }
            }
            Event::Paste(text) if focused => {
                armed = None;
                if now >= blocked_until && sufficient(width, height) {
                    model.handle_paste(text);
                    dirty = true;
                }
                Action::None
            }
            Event::Mouse(mouse) if focused && now >= blocked_until && sufficient(width, height) && mouse.modifiers.is_empty() => {
                let hit = dashboard_render::hit_test(&hits, mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => { armed = hit; Action::None }
                    MouseEventKind::Up(MouseButton::Left) => {
                        let pressed = armed.take();
                        if let Some(target) = pressed.filter(|target| Some(*target) == hit) {
                            dirty = true;
                            match target {
                                Target::Focus(focus) => model.activate(focus),
                                Target::Quality(index) => model.choose_quality(index),
                            }
                        } else { Action::None }
                    }
                    MouseEventKind::Moved => {
                        if armed.is_some() && armed != hit { armed = None; }
                        Action::None
                    }
                    _ => { armed = None; Action::None }
                }
            }
            _ => { armed = None; Action::None }
        };
        match action {
            Action::None => {},
            Action::Start => {
                if worker.is_none() && model.can_submit() && !outer_cancel.load(Ordering::SeqCst) && !INTERRUPTED.load(Ordering::SeqCst) {
                    result_path = None;
                    match start_worker(&mut model, local_test, force_documented) {
                        Ok(active) => worker = Some(active),
                        Err(_) => finish_worker(&mut model, &mut result_path, worker_failed()),
                    }
                    armed = None;
                    blocked_until = now + ACTIVATION_GAP;
                    dirty = true;
                }
            }
            Action::Cancel => {
                if let Some(active) = &worker {
                    active.cancel();
                    model.status = "Отмена. Ожидаем завершения...".into();
                    dirty = true;
                }
            }
            Action::Exit => {
                quit = true;
                if let Some(active) = &worker {
                    active.cancel();
                    model.status = "Отмена. Ожидаем завершения...".into();
                    dirty = true;
                }
            }
            Action::New => {
                if worker.is_none() {
                    model.reset();
                    result_path = None;
                    armed = None;
                    blocked_until = now + ACTIVATION_GAP;
                    dirty = true;
                }
            }
            Action::OpenFolder => {
                if worker.is_none() {
                    open_folder(&mut model, result_path.as_deref(), local_test);
                    dirty = true;
                }
            }
        }
    }
    if ctrl_c_exit { Err(interrupted()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_activation_cannot_confirm_next_phase() {
        let mut guard = ActivationGuard { last: None };
        let now = Instant::now();
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(guard.accepts(enter, Focus::Download, now));
        assert!(!guard.accepts(enter, Focus::Cancel, now + Duration::from_millis(30)));
        assert!(!guard.accepts(enter, Focus::New, now + Duration::from_millis(100)));
        assert!(guard.accepts(enter, Focus::New, now + Duration::from_millis(300)));
    }
    #[test]
    fn resize_threshold() {
        assert!(sufficient(30, 12));
        assert!(!sufficient(29, 12));
        assert!(!sufficient(30, 11));
    }
}
