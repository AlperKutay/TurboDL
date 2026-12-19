//! "Download complete" notifications (TS `notifications.ts`, `CompletionNotifier.show`), and the
//! profile list's (`showText`, TS `notifyListFinished`), under the app's identity
//! ([`notification_identity`]): the installed app's toasts carry [`APP_ID`], the AppUserModelId
//! its Start Menu shortcut carries; debug builds and test runs have their own.
//!
//! Clicking a notification (TS: reveal the file) is not ported yet: on Windows it needs a
//! registered activator, so a click does nothing (a start it causes, with `-Embedding`, is a
//! background start).

use std::sync::{Arc, Once};

use tokio::task::JoinHandle;

use crate::core::{AppCore, CoreEvent};

/// The installed app's Windows AppUserModelId (TS `APP_USER_MODEL_ID`) and macOS bundle id.
pub const APP_ID: &str = "com.turbodl.app";
/// The app's name where a notification shows one.
pub const APP_NAME: &str = "TurboDL";
/// TS `TITLE`.
pub const TITLE: &str = "Download complete";

/// Which AppUserModelId the notifications carry, and whether there are any (TS
/// `NotificationIdentity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationIdentity {
    pub app_user_model_id: &'static str,
    pub enabled: bool,
}

/// TS `notificationIdentity`: test runs (`TURBODL_USER_DATA`) get their own id and show no
/// notifications at all; debug builds (TS: not packaged) get their own id, so they never take
/// over the installed app's; the installed app gets [`APP_ID`].
pub fn notification_identity(debug: bool, test_run: bool) -> NotificationIdentity {
    if test_run {
        NotificationIdentity {
            app_user_model_id: "com.turbodl.app.test",
            enabled: false,
        }
    } else if debug {
        NotificationIdentity {
            app_user_model_id: "com.turbodl.app.dev",
            enabled: true,
        }
    } else {
        NotificationIdentity {
            app_user_model_id: APP_ID,
            enabled: true,
        }
    }
}

/// Shows a notification (injected so tests show nothing).
pub trait Notifier: Send + Sync {
    fn notify(&self, title: &str, body: &str);
}

/// Where Windows looks up an AppUserModelId that has no Start Menu shortcut (a portable run).
pub fn app_id_key(app_id: &str) -> String {
    format!(r"Software\Classes\AppUserModelId\{app_id}")
}

/// Windows shows no toast for an AppUserModelId that nothing registered. This registers one under
/// HKCU: the key's `DisplayName`. Harmless next to the installer's shortcut, which carries the id
/// too.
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

/// The desktop's notifications, through `notify-rust`, as `app_id` (an id of
/// [`notification_identity`]).
pub struct SystemNotifier {
    // Linux notifications carry only the name
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    app_id: &'static str,
}

impl SystemNotifier {
    pub fn new(app_id: &'static str) -> Self {
        Self { app_id }
    }
}

impl Notifier for SystemNotifier {
    fn notify(&self, title: &str, body: &str) {
        #[cfg(windows)]
        {
            static REGISTERED: Once = Once::new();
            register_once(&REGISTERED, || register_app_id(&app_id_key(self.app_id)));
        }
        // macOS notifies as the bundle it is told (else Terminal's or Finder's); only the
        // installed app has a bundle with this id
        #[cfg(target_os = "macos")]
        if self.app_id == APP_ID {
            static SET: Once = Once::new();
            register_once(&SET, || {
                notify_rust::set_application(APP_ID)
                    .map_err(|err| std::io::Error::other(err.to_string()))
            });
        }
        let mut note = notify_rust::Notification::new();
        note.summary(title).body(body);
        #[cfg(windows)]
        note.app_id(self.app_id);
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
