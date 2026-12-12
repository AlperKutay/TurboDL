//! "Download complete" notifications (TS `notifications.ts`, `CompletionNotifier.show`), and the
//! profile list's (`showText`, TS `notifyListFinished`). The
//! preview never uses the Electron app's identity: its toasts carry [`APP_ID`], so Electron's
//! Start Menu shortcut and toast activator are left alone.
//!
//! Clicking a notification (TS: reveal the file) is not part of this slice: on Windows it needs a
//! registered activator, so a click does nothing.

use std::sync::{Arc, Once};

use tokio::task::JoinHandle;

use crate::core::{AppCore, CoreEvent};

/// The preview's Windows AppUserModelId (never `com.turbodl.app`).
pub const APP_ID: &str = "TurboDL.RustPreview";
/// The preview's name where a notification shows one.
pub const APP_NAME: &str = "TurboDL (Rust preview)";
/// TS `TITLE`.
pub const TITLE: &str = "Download complete";

/// Shows a notification (injected so tests show nothing).
pub trait Notifier: Send + Sync {
    fn notify(&self, title: &str, body: &str);
}

/// Where Windows looks up an AppUserModelId that has no Start Menu shortcut.
#[cfg(windows)]
pub const APP_ID_KEY: &str = r"Software\Classes\AppUserModelId\TurboDL.RustPreview";

/// Windows shows no toast for an AppUserModelId that nothing registered. This registers the
/// preview's under HKCU (no shortcut, nothing of the Electron app's): the key's `DisplayName`.
#[cfg(windows)]
pub fn register_app_id(key: &str) -> std::io::Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(key)?;
    key.set_value("DisplayName", &APP_NAME)
}

/// Runs `register` the first time only (per `once`); a failure is reported and not retried.
pub fn register_once(once: &Once, register: impl FnOnce() -> std::io::Result<()>) {
    once.call_once(|| {
        if let Err(err) = register() {
            eprintln!("Cannot register the notification identity: {err}");
        }
    });
}

/// The desktop's notifications, through `notify-rust`.
pub struct SystemNotifier;

impl Notifier for SystemNotifier {
    fn notify(&self, title: &str, body: &str) {
        #[cfg(windows)]
        {
            static REGISTERED: Once = Once::new();
            register_once(&REGISTERED, || register_app_id(APP_ID_KEY));
        }
        let mut note = notify_rust::Notification::new();
        note.summary(title).body(body);
        #[cfg(windows)]
        note.app_id(APP_ID);
        #[cfg(not(windows))]
        note.appname(APP_NAME);
        if let Err(err) = note.show() {
            eprintln!("Cannot show a notification: {err}");
        }
    }
}

/// What a notification of a text shows (TS `noticeOf`): its title before the first `": "`, the
/// rest as its body; a text without one is the body under "TurboDL".
pub fn notice_of(text: &str) -> (String, String) {
    match text.find(": ") {
        Some(at) if at > 0 => (text[..at].to_string(), text[at + 2..].to_string()),
        _ => ("TurboDL".to_string(), text.to_string()),
    }
}

/// Shows a notification for every completed download while `notifyOnComplete` is on (the body
/// is the file's name), and one for every profile list's notice whatever that setting is (TS
/// `showText`: a list finished, or stopped by itself). Abort the returned task to end it.
pub fn follow_completions(core: Arc<AppCore>, notifier: Arc<dyn Notifier>) -> JoinHandle<()> {
    // subscribed before the snapshot is taken, so a change in between is not missed
    let mut events = core.subscribe();
    let mut enabled = core.snapshot().settings.notify_on_complete;
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                CoreEvent::Settings(settings) => enabled = settings.notify_on_complete,
                CoreEvent::Resync(snapshot) => enabled = snapshot.settings.notify_on_complete,
                CoreEvent::Completed(view) if enabled => {
                    let notifier = notifier.clone();
                    let name = view.record.filename;
                    // a toast can take a moment: never on the task reading events
                    drop(tokio::task::spawn_blocking(move || {
                        notifier.notify(TITLE, &name);
                    }));
                }
                CoreEvent::ListNotice(text) => {
                    let notifier = notifier.clone();
                    let (title, body) = notice_of(&text);
                    drop(tokio::task::spawn_blocking(move || {
                        notifier.notify(&title, &body);
                    }));
                }
                _ => {}
            }
        }
    })
}
