//! Dashboard worker: only this thread owns the existing Loader during a transfer.
use crate::dashboard_state::Form;
use directvideo::{kinescope::QUALITIES, Error, Loader};
use std::{
    path::PathBuf,
    sync::{atomic::{AtomicBool, Ordering}, mpsc::Sender, Arc},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub enum Update {
    Status(String),
    Progress { received: u64, total: Option<u64> },
    Done { path: PathBuf, bytes: u64 },
    Failed { message: String, need_attachment: bool },
}

fn failed(send: &Sender<Update>, message: impl Into<String>, need_attachment: bool) {
    let _ = send.send(Update::Failed { message: message.into(), need_attachment });
}

// Deliberately use fixed messages: errors from transport, TLS and filesystem
// layers are not copied to the dashboard (they can contain a private URL/path).
fn error_message(e: &Error) -> &'static str {
    match e {
        Error::Input(m) if m.contains("attachment") => "Скачивание не разрешено. Нужна официальная ссылка на файл.",
        Error::Input(m) if m.contains("Output folder") => "Выбранная папка не существует.",
        Error::Input(m) if m.contains("size limit") => "Файл превышает лимит 8 ГиБ.",
        Error::Input(_) => "Неверная или неподдерживаемая ссылка.",
        Error::Status(401 | 403) | Error::DocumentedStatus(401 | 403) | Error::ProtectedMp4 => "Доступ к файлу запрещён или он защищён.",
        Error::DocumentedStatus(404) => "Выбранное качество недоступно.",
        Error::Status(404) => "Файл не найден.",
        Error::Status(429) | Error::DocumentedStatus(429) => "Лимит сервера. Попробуйте позже.",
        Error::Unsupported | Error::InvalidMp4 => "Файл не поддерживается или повреждён.",
        Error::Cancelled => "Скачивание отменено.",
        Error::Exists => "Файл уже существует. Выберите другую папку.",
        Error::Changed => "Файл изменился или получен не полностью.",
        Error::Io(_) => "Не удалось сохранить файл. Проверьте папку и свободное место.",
        Error::Network | Error::DocumentedNetwork | Error::DocumentedDns | Error::Status(_) | Error::DocumentedStatus(_) => "Ошибка сети или сервера. Проверьте подключение.",
    }
}

fn attachment_needed(e: &Error, url: &str, local_test: bool, documented: bool) -> bool {
    !local_test && !documented
        && matches!(e, Error::Input(m) if m.contains("Download button"))
        && directvideo::can_use_official_link(url)
}

fn preflight(form: &Form, cancel: &AtomicBool) -> Result<(), &'static str> {
    // Permission is checked before any call to Loader, including its constructor.
    if !form.authorized { return Err("Подтвердите право на скачивание."); }
    if cancel.load(Ordering::SeqCst) { return Err(error_message(&Error::Cancelled)); }
    if form.quality > QUALITIES.len() { return Err("Выберите доступное качество."); }
    if form.url.trim().is_empty() { return Err("Вставьте ссылку на видео."); }
    Ok(())
}

pub fn run(form: Form, local_test: bool, force_documented: bool, cancel: Arc<AtomicBool>, send: Sender<Update>) {
    if let Err(message) = preflight(&form, &cancel) { failed(&send, message, false); return; }
    let url = form.url.trim();
    let folder = if form.folder.trim().is_empty() {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        match home.map(PathBuf::from).map(|p| p.join("Downloads")).filter(|p| p.is_dir()).map(Ok).unwrap_or_else(std::env::current_dir) {
            Ok(p) => p,
            Err(_) => { failed(&send, "Выберите папку для сохранения.", false); return; }
        }
    } else { PathBuf::from(&form.folder) };
    if !folder.is_dir() { failed(&send, "Выбранная папка не существует.", false); return; }
    if cancel.load(Ordering::SeqCst) { failed(&send, error_message(&Error::Cancelled), false); return; }
    let documented = force_documented || (!local_test && directvideo::kinescope::parse_share(url).is_some());
    if send.send(Update::Status(if documented { "Проверяем качество…" } else { "Проверяем ссылку…" }.into())).is_err() { return; }
    let loader = match if local_test { Loader::local_test() } else { Loader::new() } {
        Ok(loader) => loader,
        Err(e) => { failed(&send, error_message(&e), false); return; }
    };
    let mut resolved = if documented {
        if form.quality == 0 { loader.resolve_kinescope_auto(url, form.authorized, &cancel) }
        else if let Some(q) = form.quality.checked_sub(1).and_then(|i| QUALITIES.get(i)).copied() { loader.resolve_kinescope_mp4(url, q, form.authorized, &cancel) }
        else { failed(&send, "Выберите доступное качество.", false); return; }
    } else { loader.resolve(url, &cancel) };
    // An explicit check box never widens the initial route. Only the exact
    // existing RC4 "Download button" error can trigger the official retry.
    let ask_attachment = resolved.as_ref().err().is_some_and(|e| attachment_needed(e, url, local_test, documented));
    if ask_attachment && form.attachment && !cancel.load(Ordering::SeqCst) {
        resolved = loader.resolve_with_policy(url, true, &cancel);
    }
    let resolved = match resolved {
        Ok(resolved) => resolved,
        Err(e) => {
            let needs = ask_attachment && !form.attachment && !cancel.load(Ordering::SeqCst);
            failed(&send, if cancel.load(Ordering::SeqCst) { error_message(&Error::Cancelled) } else { error_message(&e) }, needs);
            return;
        }
    };
    let Some(variant) = resolved.variants.first() else { failed(&send, "Нет доступного файла.", false); return; };
    // Loader currently returns exactly one selected rendition. A generic
    // dashboard quality value must not alter or re-resolve a direct file.
    if cancel.load(Ordering::SeqCst) { failed(&send, error_message(&Error::Cancelled), false); return; }
    if send.send(Update::Status("Скачиваем…".into())).is_err() { return; }
    let mut last_update: Option<Instant> = None;
    let result = loader.download(variant, &folder, &cancel, |progress| {
        let now = Instant::now();
        let final_progress = progress.total.is_some_and(|total| total == progress.downloaded);
        if last_update.is_none_or(|last| now.duration_since(last) >= Duration::from_millis(100)) || final_progress {
            last_update = Some(now);
            if send.send(Update::Progress { received: progress.downloaded, total: progress.total }).is_err() {
                // The dashboard exited: give Loader a chance to clean up .part.
                cancel.store(true, Ordering::SeqCst);
            }
        }
    });
    match result {
        // Done is only emitted after the unchanged Loader has persisted the
        // completed file. A late cancellation must not misreport a saved file.
        Ok(file) => { let _ = send.send(Update::Done { path: file.path, bytes: file.bytes }); }
        Err(e) => failed(&send, error_message(&e), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::ErrorKind, sync::mpsc};
    fn form(authorized: bool, quality: usize) -> Form {
        Form { url: "https://example.invalid/private.mp4".into(), quality, folder: ".".into(), authorized, attachment: true }
    }
    fn denied(f: Form, cancelled: bool) -> Update {
        let (tx, rx) = mpsc::channel();
        run(f, false, false, Arc::new(AtomicBool::new(cancelled)), tx);
        let result = rx.try_recv().expect("terminal failure update");
        assert!(rx.try_recv().is_err());
        result
    }
    #[test]
    fn no_rights_rejects_before_loader() {
        assert!(matches!(denied(form(false, 0), false), Update::Failed { message, need_attachment: false } if message.contains("право")));
    }
    #[test]
    fn invalid_quality_rejected_without_panicking() {
        assert!(matches!(denied(form(true, usize::MAX), false), Update::Failed { message, need_attachment: false } if message.contains("качество")));
    }
    #[test]
    fn cancelled_rejected_before_loader() {
        assert!(matches!(denied(form(true, 0), true), Update::Failed { message, need_attachment: false } if message.contains("отменено")));
    }
    #[test]
    fn errors_and_attachment_are_strict() {
        let e = Error::Io(std::io::Error::new(ErrorKind::Other, "https://example.invalid/private-token"));
        assert!(!error_message(&e).contains("private-token"));
        let required = Error::Input("Official downloadable attachment is required; use the owner's Download button");
        let official = "https://edge.kinescopecdn.net/a/opaque.mp4?token=synthetic";
        assert!(attachment_needed(&required, official, false, false));
        assert!(!attachment_needed(&required, "http://example.invalid/a.mp4", false, false));
        assert!(!attachment_needed(&Error::Input("Official downloadable attachment is required"), official, false, false));
        assert!(!attachment_needed(&required, official, true, false));
        assert!(!attachment_needed(&required, official, false, true));
        assert!(!attachment_needed(&Error::Status(403), official, false, false));
    }
}
