//! `ClipboardWatcher`: port of `apps/desktop/test/clipboard-watcher.test.ts` (an injected reader
//! and a paused clock, never the real clipboard), and the wiring that follows the
//! `watchClipboard` setting. Completion notifications: `Completed` through an injected notifier;
//! a profile list's notice split as `notifications.test.ts`'s `noticeOf` says.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use turbodl_app::clipboard::{ClipboardReader, ClipboardWatcher, follow_setting};
use turbodl_app::core::{AppCore, AppPaths, CoreEvent, NoOpener, StartOptions};
use turbodl_app::notify::{Notifier, TITLE, follow_completions, notice_of};
use turbodl_core::manager::Mode;
use turbodl_testkit::{FileSpec, TestServer};

/// A clipboard held in memory; reading can be made to fail.
#[derive(Default)]
struct FakeClipboard {
    text: Mutex<String>,
    fail: AtomicBool,
    reads: AtomicUsize,
}

impl FakeClipboard {
    fn set(&self, text: &str) {
        *self.text.lock().unwrap() = text.to_string();
    }
}

#[async_trait]
impl ClipboardReader for FakeClipboard {
    async fn read(&self) -> Result<String, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err("busy".to_string());
        }
        Ok(self.text.lock().unwrap().clone())
    }
}

type Seen = Arc<Mutex<Vec<String>>>;

fn watcher(clip: &Arc<FakeClipboard>) -> (ClipboardWatcher, Seen) {
    let seen: Seen = Seen::default();
    let sink = seen.clone();
    let watcher = ClipboardWatcher::start(
        clip.clone(),
        Duration::from_secs(1),
        Arc::new(move |text| sink.lock().unwrap().push(text)),
    );
    (watcher, seen)
}

/// Lets the watcher's task run, then moves the paused clock one interval at a time.
async fn run_for(secs: u64) {
    for _ in 0..secs {
        settle().await;
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    settle().await;
}

async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

fn texts(seen: &Seen) -> Vec<String> {
    seen.lock().unwrap().clone()
}

#[tokio::test(start_paused = true)]
async fn reports_newly_copied_text_once_ignoring_what_was_there_at_start() {
    let clip = Arc::new(FakeClipboard::default());
    clip.set("https://old.example/a.zip");
    let (watcher, seen) = watcher(&clip);
    run_for(3).await;
    assert!(texts(&seen).is_empty());
    clip.set("https://new.example/b.zip");
    run_for(4).await;
    assert_eq!(texts(&seen), ["https://new.example/b.zip"]);
    clip.set("");
    run_for(1).await;
    clip.set("https://new.example/b.zip");
    run_for(1).await;
    assert_eq!(
        texts(&seen),
        ["https://new.example/b.zip", "https://new.example/b.zip"]
    );
    watcher.stop();
    clip.set("https://after.example/c.zip");
    run_for(5).await;
    assert_eq!(texts(&seen).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn keeps_going_when_the_clipboard_cannot_be_read() {
    let clip = Arc::new(FakeClipboard::default());
    clip.set("a");
    let (watcher, seen) = watcher(&clip);
    settle().await;
    clip.fail.store(true, Ordering::SeqCst);
    run_for(2).await;
    clip.fail.store(false, Ordering::SeqCst);
    clip.set("b");
    run_for(1).await;
    assert_eq!(texts(&seen), ["b"]);
    watcher.stop();
}

#[tokio::test(start_paused = true)]
async fn a_failed_first_read_leaves_an_empty_last_text() {
    let clip = Arc::new(FakeClipboard::default());
    clip.set("c");
    clip.fail.store(true, Ordering::SeqCst);
    let (watcher, seen) = watcher(&clip);
    run_for(2).await;
    clip.fail.store(false, Ordering::SeqCst);
    // TS: the failed first read leaves "" as the last text, so "c" is the first copy it sees
    run_for(1).await;
    assert_eq!(texts(&seen), ["c"]);
    watcher.stop();
}

#[tokio::test(start_paused = true)]
async fn dropping_the_watcher_stops_it() {
    let clip = Arc::new(FakeClipboard::default());
    let (watcher, seen) = watcher(&clip);
    run_for(2).await;
    drop(watcher);
    settle().await;
    let reads = clip.reads.load(Ordering::SeqCst);
    clip.set("x");
    run_for(3).await;
    assert_eq!(clip.reads.load(Ordering::SeqCst), reads);
    assert!(texts(&seen).is_empty());
}

struct Fixture {
    _root: tempfile::TempDir,
    core: Arc<AppCore>,
}

async fn start(settings: serde_json::Value) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    let mut merged = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
    for (k, v) in settings.as_object().unwrap() {
        merged[k] = v.clone();
    }
    std::fs::write(data.join("settings.json"), merged.to_string()).unwrap();
    let core = AppCore::start(
        AppPaths {
            data_dir: data,
            downloads_dir: root.path().join("Downloads"),
        },
        StartOptions {
            port: Some(0),
            save_debounce: Duration::from_millis(50),
            opener: Arc::new(NoOpener),
            ..StartOptions::default()
        },
    )
    .await
    .unwrap_or_else(|err| panic!("start: {err}"));
    Fixture { _root: root, core }
}

async fn server_with_zips() -> TestServer {
    let server = TestServer::start().await;
    for name in ["/files/a.zip", "/files/b.zip"] {
        server.set_file(
            name,
            FileSpec {
                content_type: Some("application/zip".into()),
                ..FileSpec::new(vec![7u8; 2000])
            },
        );
    }
    server
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copied_link_opens_the_confirmation_window_while_the_setting_is_on() {
    let server = server_with_zips().await;
    let f = start(json!({ "confirmBeforeDownload": false, "watchClipboard": true })).await;
    let clip = Arc::new(FakeClipboard::default());
    // the link was already there when watching began: not offered
    clip.set(&server.url("/files/a.zip"));
    let follower = follow_setting(f.core.clone(), clip.clone(), Duration::from_millis(20));
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(f.core.snapshot().pending.is_empty());
    let before = 0;

    clip.set(&server.url("/files/b.zip"));
    until("no confirmation window for the copied link", || {
        f.core.snapshot().pending.len() > before
    })
    .await;

    // switched off: the clipboard is not read, nothing is offered
    f.core
        .update_settings(json!({ "watchClipboard": false }))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let reads = clip.reads.load(Ordering::SeqCst);
    let pending = f.core.snapshot().pending.len();
    clip.set("https://example.invalid/never.zip");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(clip.reads.load(Ordering::SeqCst), reads);
    assert_eq!(f.core.snapshot().pending.len(), pending);

    follower.abort();
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn does_not_read_the_clipboard_when_it_starts_switched_off() {
    let f = start(json!({ "watchClipboard": false })).await;
    let clip = Arc::new(FakeClipboard::default());
    let follower = follow_setting(f.core.clone(), clip.clone(), Duration::from_millis(10));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(clip.reads.load(Ordering::SeqCst), 0);
    // and starts reading once it is switched on
    f.core
        .update_settings(json!({ "watchClipboard": true }))
        .await;
    until("never read", || clip.reads.load(Ordering::SeqCst) > 0).await;
    follower.abort();
    f.core.shutdown().await.unwrap();
}

#[derive(Default)]
struct FakeNotifier {
    shown: Mutex<Vec<(String, String)>>,
}

impl Notifier for FakeNotifier {
    fn notify(&self, title: &str, body: &str) {
        self.shown
            .lock()
            .unwrap()
            .push((title.to_string(), body.to_string()));
    }
}

async fn complete_a_download(f: &Fixture, server: &TestServer, name: &str) {
    let mut events = f.core.subscribe();
    let res = f
        .core
        .handle_download_request(turbodl_core::model::DownloadRequest {
            url: server.url(name),
            referrer: None,
            cookies: None,
            user_agent: None,
            filename: None,
            file_size: None,
            mime: None,
            source: turbodl_core::model::CaptureSource::Manual,
            cookie_jar: None,
        })
        .await;
    assert_eq!(res, turbodl_core::model::DownloadResponse::accepted());
    let id = f.core.snapshot().pending[0].clone();
    let pending = f.core.get_pending(&id).unwrap();
    f.core
        .confirm_download(
            &id,
            turbodl_app::pending::DownloadDecision {
                filename: pending.item.filename.clone(),
                dir: pending.item.dir.clone(),
                mode: Mode::Now,
            },
        )
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(CoreEvent::Completed(_))) => return,
            Ok(Some(_)) => {}
            _ => panic!("no Completed event"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_completed_download_notifies_with_its_file_name() {
    let server = server_with_zips().await;
    let f = start(json!({})).await;
    let notifier = Arc::new(FakeNotifier::default());
    let follower = follow_completions(f.core.clone(), notifier.clone());
    complete_a_download(&f, &server, "/files/a.zip").await;
    until("no notification", || {
        !notifier.shown.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        *notifier.shown.lock().unwrap(),
        [(TITLE.to_string(), "a.zip".to_string())]
    );
    follower.abort();
    f.core.shutdown().await.unwrap();
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn notifications_follow_the_notify_on_complete_setting() {
    let server = server_with_zips().await;
    let f = start(json!({ "notifyOnComplete": false })).await;
    let notifier = Arc::new(FakeNotifier::default());
    let follower = follow_completions(f.core.clone(), notifier.clone());
    complete_a_download(&f, &server, "/files/a.zip").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(notifier.shown.lock().unwrap().is_empty());

    f.core
        .update_settings(json!({ "notifyOnComplete": true }))
        .await;
    complete_a_download(&f, &server, "/files/b.zip").await;
    until("no notification once switched on", || {
        !notifier.shown.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        *notifier.shown.lock().unwrap(),
        [(TITLE.to_string(), "b.zip".to_string())]
    );
    follower.abort();
    f.core.shutdown().await.unwrap();
    server.close().await;
}

/// The toast identity is registered under a key of the test's own, never the real one.
#[cfg(windows)]
#[test]
fn registers_the_notification_identity_under_the_given_key() {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let key = format!(r"Software\TurboDLTest-{}", uuid::Uuid::new_v4());
    turbodl_app::notify::register_app_id(&key).unwrap();
    turbodl_app::notify::register_app_id(&key).unwrap();
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let name: String = hkcu
        .open_subkey(&key)
        .unwrap()
        .get_value("DisplayName")
        .unwrap();
    hkcu.delete_subkey_all(&key).unwrap();
    assert_eq!(name, turbodl_app::notify::APP_NAME);
    assert_eq!(turbodl_app::notify::APP_NAME, "TurboDL");
}

/// TS `notificationIdentity`: the installed app's AppUserModelId (the installer's Start Menu shortcut carries it),
/// debug builds their own, and test runs (`TURBODL_USER_DATA`) theirs with no notifications at all.
#[test]
fn the_notification_identity_is_the_apps_and_dev_and_test_runs_have_their_own() {
    use turbodl_app::notify::{APP_ID, NotificationIdentity, app_id_key, notification_identity};
    assert_eq!(APP_ID, "com.turbodl.app");
    assert_eq!(
        notification_identity(false, false),
        NotificationIdentity {
            app_user_model_id: "com.turbodl.app",
            enabled: true
        }
    );
    assert_eq!(
        notification_identity(true, false),
        NotificationIdentity {
            app_user_model_id: "com.turbodl.app.dev",
            enabled: true
        }
    );
    for debug in [false, true] {
        assert_eq!(
            notification_identity(debug, true),
            NotificationIdentity {
                app_user_model_id: "com.turbodl.app.test",
                enabled: false
            }
        );
    }
    assert_eq!(
        app_id_key("com.turbodl.app.dev"),
        r"Software\Classes\AppUserModelId\com.turbodl.app.dev"
    );
}

/// Every toast asks for the identity; the registry is written once per process.
#[test]
fn the_notification_identity_is_registered_once() {
    use std::sync::Once;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let once = Once::new();
    let writes = AtomicUsize::new(0);
    for _ in 0..3 {
        turbodl_app::notify::register_once(&once, || {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    }
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

/// TS `noticeOf` "makes the words before the colon the title".
#[test]
fn a_notices_words_before_the_colon_are_its_title() {
    let pair = |title: &str, body: &str| (title.to_string(), body.to_string());
    assert_eq!(
        notice_of("Profile list finished: 3 backed up, 0 skipped."),
        pair("Profile list finished", "3 backed up, 0 skipped.")
    );
    assert_eq!(
        notice_of("Profile list stopped: Instagram signed TurboDL out."),
        pair("Profile list stopped", "Instagram signed TurboDL out.")
    );
    assert_eq!(
        notice_of("Something happened."),
        pair("TurboDL", "Something happened.")
    );
    // a colon first is no title
    assert_eq!(notice_of(": odd"), pair("TurboDL", ": odd"));
}
