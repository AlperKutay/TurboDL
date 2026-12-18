//! The Telegram bot at the app's quit, with a link the quit itself ends (yt-dlp still reading a page is called off by
//! the quit, `app_api.rs`): the bot stops before that, so it never hears the job end. Its entry in
//! `telegram-state.json` stays open (after the restart the chat is told), and no "Stopped" goes out. Here because the
//! fake yt-dlp only exists for this crate's tests; the other app cases are `crates/app/tests/telegram.rs`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use turbodl_app::core::{AppCore, AppPaths, NoOpener, StartOptions, TelegramOptions};
use turbodl_app::instagram::platform::MemoryCrypt;
use turbodl_core::jobs::model::JobState;
use turbodl_core::media::tools::ToolPaths;
use turbodl_core::media::ytdlp_process::{ToolCommand, YtdlpCommand};
use turbodl_core::telegram::types::TelegramState;
use turbodl_testkit::fake_telegram::{FAKE_TOKEN, FakeTelegram};
use turbodl_testkit::{FileSpec, TestServer};

const YTDLP: &str = env!("CARGO_BIN_EXE_fake-ytdlp");
const OWNER: i64 = 7;

async fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn read_json(file: &std::path::Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_quit_stops_the_bot_before_it_ends_a_link_the_bot_follows() {
    let fake = FakeTelegram::start().await;
    let server = TestServer::start().await;
    server.set_file(
        "/sleep",
        FileSpec {
            content_type: Some("text/html; charset=utf-8".into()),
            ..FileSpec::new(b"<html></html>".to_vec())
        },
    );
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    let settings = json!({
        "baseDir": root.path().join("dl").to_string_lossy(),
        "telegram": { "enabled": true, "chatId": OWNER },
    });
    std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
    // the token as a test run keeps it: a plain file
    std::fs::write(data.join("telegram-token"), FAKE_TOKEN).unwrap();
    // tools already there (unusable placeholders, fresh so no update runs): nothing is downloaded from GitHub
    let exe = if cfg!(windows) { ".exe" } else { "" };
    let tools = data.join("tools");
    std::fs::create_dir_all(tools.join("deno")).unwrap();
    std::fs::write(tools.join(format!("yt-dlp{exe}")), b"").unwrap();
    std::fs::write(tools.join("deno").join(format!("deno{exe}")), b"").unwrap();
    let log = root.path().join("ytdlp-runs.log");
    let command: YtdlpCommand = Arc::new({
        let log = log.clone();
        move |_paths: &ToolPaths| ToolCommand {
            file: PathBuf::from(YTDLP),
            args: vec![format!("--fake-log={}", log.display())],
        }
    });
    let core = AppCore::start(
        AppPaths {
            data_dir: data.clone(),
            downloads_dir: root.path().join("Downloads"),
        },
        StartOptions {
            port: Some(0),
            opener: Arc::new(NoOpener),
            save_debounce: Duration::from_millis(50),
            ytdlp_command: Some(command),
            documents_dir: Some(root.path().join("Documents")),
            extension_dir: Some(root.path().join("extension-src")),
            telegram: Some(TelegramOptions {
                crypt: Arc::new(MemoryCrypt),
                api_base: fake.url().to_string(),
            }),
            ..StartOptions::default()
        },
    )
    .await
    .unwrap();
    until("ok", || core.snapshot().telegram.state == TelegramState::Ok).await;
    // a page link: yt-dlp reads it (and sleeps), and the bot follows the job from its message
    fake.text(OWNER, &server.url("/sleep"));
    until("yt-dlp runs", || {
        std::fs::read_to_string(&log).is_ok_and(|runs| runs.lines().count() == 1)
    })
    .await;
    let state_file = data.join("telegram-state.json");
    until("the bot's entry", || {
        read_json(&state_file)
            .is_some_and(|state| state["jobs"].as_array().is_some_and(|jobs| jobs.len() == 1))
    })
    .await;
    let job_id = read_json(&state_file).unwrap()["jobs"][0]["jobId"]
        .as_str()
        .unwrap()
        .to_string();
    let sent = fake.sent(Some(OWNER));
    core.shutdown().await.unwrap();
    // the quit ended the job (called off with yt-dlp)…
    until("the job's end", || {
        core.job(&job_id)
            .is_some_and(|job| job.state == JobState::Cancelled)
    })
    .await;
    // …but the bot had stopped: its entry is left open, and the chat heard nothing of it
    tokio::time::sleep(Duration::from_millis(300)).await;
    let state = read_json(&state_file).unwrap();
    assert_eq!(state["jobs"].as_array().unwrap().len(), 1, "{state}");
    assert_eq!(state["jobs"][0]["ended"], Value::Null, "{state}");
    assert_eq!(fake.sent(Some(OWNER)), sent);
    assert!(
        fake.sent(Some(OWNER))
            .iter()
            .all(|m| !m.text.contains("Stopped")),
        "{:?}",
        fake.sent(Some(OWNER))
    );
    fake.close().await;
    server.close().await;
}
