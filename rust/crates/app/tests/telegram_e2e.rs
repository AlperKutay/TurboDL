//! The Telegram bot from outside (port of `apps/desktop/e2e/telegram.spec.ts`): the built `turbodl-app --headless
//! --port 0` with a temp `TURBODL_USER_DATA`, `TURBODL_TELEGRAM_API` naming the testkit's fake Telegram (a test run
//! honours it and keeps the token in a plain file; nothing reaches Telegram), the demo Instagram served by the test
//! server, and the built `turbodl`. The owner's chat is 42; never the owner's app, data folder or port 47123.
//!
//! - "shows the Telegram section in Settings" is `tests/window_flows.rs` (the window against the fake Telegram).
//! - "a saved token survives an app restart": a test run has no keyring, so the token is in `telegram-token` (the
//!   TS checked the sealed `.bin` of its own test runs); `settings.json`, `api.json` and `telegram-state.json` are
//!   checked to hold no token, as the TS checks them. The app is
//!   stopped by killing it (the TS closed it): first the token file (written at once) and the settings (saved a
//!   moment after a change) are waited for on disk.
//!
//! The TS spec ran on Windows only (Playwright drove the Electron window); this runs wherever the binaries build.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use turbodl_core::settings::Settings;
use turbodl_testkit::fake_telegram::{FAKE_BOT_NAME, FAKE_TOKEN, FakeTelegram, SentMessage};
use turbodl_testkit::{FileSpec, TestServer};

const OWNER: i64 = 42;
const STRANGER: i64 = 99;
const HELP_START: &str = "Send TurboDL one of these:";
const PROMPT: &str = "@demo.person — what should TurboDL save?";
const SAVE_BUTTONS: [&str; 5] = [
    "✓ Posts",
    "✓ Highlights",
    "✓ Tagged",
    "✓ Photos",
    "✓ Videos",
];

#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn random_bytes(n: usize) -> Vec<u8> {
    (0..n).map(|_| fastrand::u8(..)).collect()
}

/// A temp profile: the data folder (`user`, with `settings.json`) and the download folder (`dl`).
struct Profile {
    root: tempfile::TempDir,
}

impl Profile {
    /// `extra` is merged into the settings (the bot's, the list's wait).
    fn new(extra: Value) -> Profile {
        let profile = Profile {
            root: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(profile.data()).unwrap();
        // a port of its own, never 47123 (the bridge listens on `--port 0` anyway)
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bridge_port = free.local_addr().unwrap().port();
        drop(free);
        let mut settings = serde_json::to_value(Settings {
            base_dir: profile.base_dir().to_string_lossy().into_owned(),
            bridge_port,
            confirm_before_download: false,
            ..Settings::defaults(&profile.root.path().join("Downloads"))
        })
        .unwrap();
        for (key, value) in extra.as_object().unwrap() {
            settings[key] = value.clone();
        }
        std::fs::write(profile.data().join("settings.json"), settings.to_string()).unwrap();
        profile
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("user")
    }

    fn base_dir(&self) -> PathBuf {
        self.root.path().join("dl")
    }

    fn api_port(&self) -> Option<u64> {
        let text = std::fs::read_to_string(self.data().join("api.json")).ok()?;
        serde_json::from_str::<Value>(&text).ok()?["port"].as_u64()
    }
}

/// What every child gets: the profile, the demo Instagram (signed in), and the fake Telegram.
struct World {
    profile: Profile,
    server: TestServer,
    fake: FakeTelegram,
}

impl World {
    async fn new(settings: Value) -> World {
        let server = TestServer::start().await;
        for n in 0..3 {
            server.set_file(
                &format!("/ig/{n}.png"),
                FileSpec {
                    content_type: Some("image/png".to_string()),
                    ..FileSpec::new(random_bytes(3000))
                },
            );
        }
        World {
            profile: Profile::new(settings),
            server,
            fake: FakeTelegram::start().await,
        }
    }

    fn env(&self, command: &mut Command) {
        command
            .env("TURBODL_USER_DATA", self.profile.data())
            .env(
                "TURBODL_INSTAGRAM_DEMO_BASE",
                self.server.url("").trim_end_matches('/'),
            )
            .env_remove("TURBODL_INSTAGRAM_DEMO_SIGNED_OUT")
            .env("TURBODL_TELEGRAM_API", self.fake.url());
    }

    /// The app, `--headless --port 0`, once it said its port (and api.json names it).
    fn app(&self) -> App {
        let mut command = Command::new(env!("CARGO_BIN_EXE_turbodl-app"));
        command
            .args(["--headless", "--port", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        self.env(&mut command);
        // killed on drop from here on, whatever fails below
        let mut app = App {
            child: command.spawn().expect("spawn turbodl-app"),
        };
        let stdout = app.child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let port: u64 = loop {
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(line) => {
                    if let Some(port) = line.strip_prefix("listening on 127.0.0.1:") {
                        break port.trim().parse().unwrap();
                    }
                }
                Err(err) => panic!("the app never said its port: {err}"),
            }
        };
        assert_eq!(self.profile.api_port(), Some(port));
        app
    }

    fn turbodl_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_turbodl"));
        command.args(args);
        self.env(&mut command);
        command
    }

    /// `turbodl <args>` with `input` piped on stdin, on a blocking thread (the fakes run on this test's runtime).
    async fn turbodl(&self, args: &[&str], input: &str) -> Ran {
        let command = self.turbodl_command(args);
        let input = input.to_string();
        tokio::task::spawn_blocking(move || run_to_end(command, &input, Duration::from_secs(90)))
            .await
            .unwrap()
    }

    async fn status(&self) -> Value {
        let r = self.turbodl(&["telegram", "status", "--json"], "").await;
        assert_eq!(r.code, Some(0), "{r:?}");
        serde_json::from_str(&r.stdout).unwrap_or_else(|_| panic!("{r:?}"))
    }

    /// The bot already on and bound: saving the token starts it, and the command waits until it is connected.
    async fn save_token(&self) {
        let r = self
            .turbodl(&["telegram", "token"], &format!("{FAKE_TOKEN}\n"))
            .await;
        assert_eq!(r.code, Some(0), "{r:?}");
        assert!(
            r.stdout.contains(&format!("Bot: @{FAKE_BOT_NAME}")),
            "{r:?}"
        );
        assert!(r.stdout.contains("State: connected"), "{r:?}");
        assert!(!format!("{}{}", r.stdout, r.stderr).contains(FAKE_TOKEN));
    }

    /// The bot's message to the owner that matches, once it is there.
    async fn message(
        &self,
        what: &str,
        matches: impl Fn(&SentMessage) -> bool,
        limit: Duration,
    ) -> SentMessage {
        let end = Instant::now() + limit;
        loop {
            if let Some(m) = self.fake.sent(Some(OWNER)).into_iter().find(&matches) {
                return m;
            }
            assert!(
                Instant::now() < end,
                "no message: {what}; sent {:?}",
                texts(&self.fake)
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The owner's message `id` as it reads now.
    fn owners(&self, id: i64) -> Option<SentMessage> {
        self.fake
            .sent(Some(OWNER))
            .into_iter()
            .find(|m| m.message_id == id)
    }

    async fn close(self) {
        self.fake.close().await;
        self.server.close().await;
    }
}

/// The app, killed when dropped.
struct App {
    child: Child,
}

impl App {
    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Reads a pipe to its end on a thread of its own.
fn read_all(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
    });
    rx
}

/// Runs a program to its end with `input` on stdin (at most `limit`, then it is killed and the test fails).
fn run_to_end(mut command: Command, input: &str, limit: Duration) -> Ran {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn turbodl");
    {
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(input.as_bytes());
        // dropped: the command reads to the end
    }
    let stdout = read_all(child.stdout.take().unwrap());
    let stderr = read_all(child.stderr.take().unwrap());
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = |rx: mpsc::Receiver<String>| {
        rx.recv_timeout(Duration::from_secs(10))
            .expect("the output closes with the command")
    };
    Ran {
        code: status.code(),
        stdout: text(stdout),
        stderr: text(stderr),
    }
}

fn texts(fake: &FakeTelegram) -> Vec<String> {
    fake.sent(Some(OWNER)).into_iter().map(|m| m.text).collect()
}

/// The labels of a message's buttons, in order.
fn buttons(message: &SentMessage) -> Vec<String> {
    message
        .keyboard
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .filter_map(|b| b["text"].as_str().map(str::to_string))
        .collect()
}

/// The callback data of the button with this label.
fn data(message: &SentMessage, label: &str) -> String {
    message
        .keyboard
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .find(|b| b["text"] == label)
        .and_then(|b| b["callback_data"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("no {label} button on {:?}", message.text))
}

/// The calls of `method` for `chat`.
fn calls_to(fake: &FakeTelegram, method: &str, chat: i64) -> usize {
    fake.calls()
        .iter()
        .filter(|c| c.method == method && c.body["chat_id"].as_i64() == Some(chat))
        .count()
}

fn read_dir_sorted(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("{}: {err}", dir.display()))
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

async fn until(what: &str, limit: Duration, done: impl Fn() -> bool) {
    let end = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn bound() -> Value {
    json!({ "telegram": { "enabled": true, "chatId": OWNER } })
}

/// `turbodl telegram pair`, its output read as it comes.
struct Pairing {
    child: Child,
    stdout: Arc<Mutex<String>>,
    stderr: mpsc::Receiver<String>,
}

impl Pairing {
    fn start(world: &World) -> Pairing {
        let mut command = world.turbodl_command(&["telegram", "pair"]);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn turbodl");
        let stdout = Arc::new(Mutex::new(String::new()));
        let mut pipe = child.stdout.take().unwrap();
        std::thread::spawn({
            let stdout = stdout.clone();
            move || {
                let mut buf = [0u8; 256];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    stdout
                        .lock()
                        .unwrap()
                        .push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            }
        });
        let stderr = read_all(child.stderr.take().unwrap());
        Pairing {
            child,
            stdout,
            stderr,
        }
    }

    fn stdout(&self) -> String {
        self.stdout.lock().unwrap().clone()
    }

    /// The six digits after "/start ", once printed.
    fn code(&self) -> Option<String> {
        let out = self.stdout();
        let at = out.find("/start ")? + "/start ".len();
        let code: String = out[at..].chars().take(6).collect();
        (code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())).then_some(code)
    }

    /// Its exit code and stderr, once it ended (within 30 s).
    async fn end(mut self) -> (Option<i32>, String) {
        let end = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < end, "pair never ended: {}", self.stdout());
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let stderr = self
            .stderr
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_default();
        (status.code(), stderr)
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pairs_from_the_command_line_and_backs_up_a_profile_from_telegram() {
    let world = World::new(json!({})).await;
    let _app = world.app();
    // a fresh profile: the bot is off, so the token is only saved, and pairing comes next
    let saved = world
        .turbodl(&["telegram", "token"], &format!("{FAKE_TOKEN}\n"))
        .await;
    assert_eq!(saved.code, Some(1), "{saved:?}");
    assert!(saved.stdout.contains("State: off"), "{saved:?}");
    assert!(
        saved
            .stderr
            .contains("Token saved. Pair your chat with: turbodl telegram pair"),
        "{saved:?}"
    );
    assert!(!format!("{}{}", saved.stdout, saved.stderr).contains(FAKE_TOKEN));
    let status = world.status().await;
    assert_eq!(
        (
            &status["state"],
            &status["tokenSet"],
            &status["chatId"],
            &status["enabled"]
        ),
        (&json!("off"), &json!(true), &Value::Null, &json!(false))
    );

    // pairing runs the bot until the code comes back from a private chat
    let pairing = Pairing::start(&world);
    until("the code", Duration::from_secs(15), || {
        pairing.code().is_some()
    })
    .await;
    let code = pairing.code().unwrap();
    // the bot was off, so the code usually comes before the bot's name, and the name and the link follow once it is
    // connected; a bot quick enough to know its name before the pairing answers gives both at once
    let link = format!("https://t.me/{FAKE_BOT_NAME}?start={code}");
    until("the link", Duration::from_secs(15), || {
        pairing.stdout().contains(&link)
    })
    .await;
    let named = format!("Send this to @{FAKE_BOT_NAME} in Telegram: /start {code}\n{link}\n");
    let out = pairing.stdout();
    assert!(
        out == named || out == format!("Send this to your bot in Telegram: /start {code}\n{named}"),
        "{out}"
    );
    assert_eq!(out.matches(&link).count(), 1, "{out}");
    world.fake.text(OWNER, &format!("/start {code}"));
    let (exit, stderr) = pairing.end().await;
    assert_eq!(exit, Some(0), "{stderr}");
    assert!(
        stderr.contains(&format!("Paired with chat {OWNER}.")),
        "{stderr}"
    );
    let welcome = world
        .message(
            "the welcome",
            |m| m.text.starts_with("This chat now controls TurboDL."),
            Duration::from_secs(15),
        )
        .await;
    assert!(welcome.text.contains(HELP_START), "{}", welcome.text);
    // pairing turned the bot on
    let status = world.status().await;
    assert_eq!(status["state"], "ok", "{status}");
    assert_eq!(status["bot"], FAKE_BOT_NAME);
    assert_eq!(status["tokenSet"], true);
    assert_eq!(status["chatId"], OWNER);
    assert_eq!(status["enabled"], true);

    world.fake.text(OWNER, "demo.person");
    let prompt = world
        .message(
            "the prompt",
            |m| m.text.starts_with(PROMPT),
            Duration::from_secs(15),
        )
        .await;
    // the app's defaults, signed in: everything on
    let mut expected: Vec<&str> = SAVE_BUTTONS.to_vec();
    expected.extend(["Start", "Cancel"]);
    assert_eq!(buttons(&prompt), expected);
    world
        .fake
        .press(OWNER, prompt.message_id, &data(&prompt, "Start"));

    // a summary as a reply to the prompt, which became the job's message
    let summary = world
        .message(
            "the summary",
            |m| m.reply_to == Some(prompt.message_id) && m.text.starts_with("Done"),
            Duration::from_secs(90),
        )
        .await;
    let root = world
        .profile
        .base_dir()
        .join("Instagram")
        .join("demo.person");
    assert!(
        summary
            .text
            .starts_with("Done: @demo.person profile backup — 12 files saved.\nFolder: "),
        "{}",
        summary.text
    );
    assert!(
        summary.text.contains(&*root.to_string_lossy()),
        "{}",
        summary.text
    );
    // the prompt was edited in place (no message of its own for the job) to the job's final words, without buttons
    assert!(calls_to(&world.fake, "editMessageText", OWNER) > 0);
    let last = world.owners(prompt.message_id).unwrap();
    assert_eq!(last.text, "@demo.person profile backup\n12 files saved");
    assert_eq!(last.keyboard, None);
    assert_eq!(
        texts(&world.fake)
            .iter()
            .filter(|t| t.starts_with("@demo.person profile backup"))
            .count(),
        1
    );
    assert_eq!(
        read_dir_sorted(&root),
        [
            "Highlights",
            "Tagged",
            "p1.png",
            "p2.png",
            "p3.png",
            "p4.png",
            "p5.png",
            "p6.png"
        ]
    );
    assert_eq!(read_dir_sorted(&root.join("Highlights")).len(), 4);
    assert_eq!(read_dir_sorted(&root.join("Tagged")), ["p1.png", "p2.png"]);
    world.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ignores_other_chats() {
    let world = World::new(bound()).await;
    let _app = world.app();
    world.save_token().await;
    world.fake.text(OWNER, "demo.person");
    let prompt = world
        .message(
            "the prompt",
            |m| m.text.starts_with(PROMPT),
            Duration::from_secs(15),
        )
        .await;
    let start = data(&prompt, "Start");

    world.fake.text(STRANGER, "demo.person");
    world.fake.text(STRANGER, "/help");
    world.fake.text(STRANGER, "/start 123456");
    // a button from the stranger's own chat, and the stranger pressing the owner's prompt (as if it was forwarded)
    world.fake.press(STRANGER, prompt.message_id, &start);
    world
        .fake
        .press_from(OWNER, prompt.message_id, &start, STRANGER);
    // updates are handled in turn: once the owner's /help is answered, the stranger's have been read
    let before = world.fake.sent(Some(OWNER)).len();
    world.fake.text(OWNER, "/help");
    until("the owner's help", Duration::from_secs(15), || {
        world.fake.sent(Some(OWNER))[before..]
            .iter()
            .any(|m| m.text.starts_with(HELP_START))
    })
    .await;

    let calls = world.fake.calls();
    assert!(
        calls
            .iter()
            .all(|c| c.body["chat_id"].as_i64() != Some(STRANGER)),
        "{calls:?}"
    );
    assert!(calls.iter().all(|c| c.method != "answerCallbackQuery"));
    // nothing started: the owner's prompt is as it was, and nothing was saved
    assert_eq!(calls_to(&world.fake, "editMessageText", OWNER), 0);
    assert_eq!(world.owners(prompt.message_id), Some(prompt));
    assert!(!world.profile.base_dir().join("Instagram").exists());
    world.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn backs_up_a_txt_list() {
    let mut settings = bound();
    settings["listWait"] = json!({ "min": 0, "max": 0 });
    let world = World::new(settings).await;
    let _app = world.app();
    world.save_token().await;
    world.fake.document(
        OWNER,
        "list.txt",
        b"# two demo profiles\ndemo.person\nnot a name!\nhttps://www.instagram.com/demo.plain/\n",
    );
    let prompt = world
        .message(
            "the list's prompt",
            |m| m.text.starts_with("List: 2 profiles"),
            Duration::from_secs(15),
        )
        .await;
    assert!(
        prompt.text.contains("1 line wasn't a profile: not a name!"),
        "{}",
        prompt.text
    );
    assert!(
        prompt.text.contains("Wait between profiles: 0–0 min"),
        "{}",
        prompt.text
    );
    let mut expected: Vec<&str> = SAVE_BUTTONS.to_vec();
    expected.extend(["Wait 0–0 min", "Start", "Cancel"]);
    assert_eq!(buttons(&prompt), expected);
    world
        .fake
        .press(OWNER, prompt.message_id, &data(&prompt, "Start"));

    // the prompt becomes the list message, which follows the list
    until("the list message", Duration::from_secs(15), || {
        world
            .owners(prompt.message_id)
            .is_some_and(|m| m.text.starts_with("List: list - "))
    })
    .await;
    // the app's own notice when it finishes, as a message of its own
    let notice = world
        .message(
            "the list's notice",
            |m| m.text == "Profile list finished: 2 backed up, 0 skipped.",
            Duration::from_secs(180),
        )
        .await;
    assert!(notice.message_id > prompt.message_id);
    assert_eq!(notice.reply_to, None);
    until("the list finished", Duration::from_secs(15), || {
        world
            .owners(prompt.message_id)
            .is_some_and(|m| m.text.lines().next() == Some("List: list - finished"))
    })
    .await;
    let list = world.owners(prompt.message_id).unwrap();
    assert!(list.text.contains("2/2 profiles"), "{}", list.text);
    assert!(list.text.contains("@demo.person - done"), "{}", list.text);
    assert!(list.text.contains("@demo.plain - done"), "{}", list.text);
    assert_eq!(buttons(&list), ["Close"]);
    let instagram = world.profile.base_dir().join("Instagram");
    assert!(!read_dir_sorted(&instagram.join("demo.person")).is_empty());
    assert!(!read_dir_sorted(&instagram.join("demo.plain")).is_empty());
    world.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_the_bot_off_stops_it_answering() {
    let world = World::new(bound()).await;
    let _app = world.app();
    world.save_token().await;
    world.fake.text(OWNER, "/help");
    world
        .message(
            "the help",
            |m| m.text.starts_with(HELP_START),
            Duration::from_secs(15),
        )
        .await;

    let off = world.turbodl(&["telegram", "off"], "").await;
    assert_eq!(off.code, Some(0), "{off:?}");
    assert!(off.stdout.contains("State: off"), "{off:?}");
    // the command returns once the bot has stopped: it no longer asks Telegram for anything
    let calls = world.fake.calls().len();
    let sent = world.fake.sent(Some(OWNER)).len();
    world.fake.text(OWNER, "demo.person");
    world.fake.text(OWNER, "/help");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(world.fake.sent(Some(OWNER)).len(), sent);
    assert_eq!(
        world.fake.calls().len(),
        calls,
        "{:?}",
        &world.fake.calls()[calls..]
    );
    let status = world.status().await;
    assert_eq!(
        (
            &status["state"],
            &status["enabled"],
            &status["chatId"],
            &status["tokenSet"]
        ),
        (&json!("off"), &json!(false), &json!(OWNER), &json!(true))
    );
    world.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_token_survives_an_app_restart() {
    let world = World::new(json!({})).await;
    let mut app = world.app();
    world
        .turbodl(&["telegram", "token"], &format!("{FAKE_TOKEN}\n"))
        .await;
    let on = world.turbodl(&["telegram", "on"], "").await;
    assert_eq!(on.code, Some(0), "{on:?}");
    let ok = async {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let status = world.status().await;
            if status["state"] == "ok" {
                return status;
            }
            assert!(Instant::now() < end, "never connected: {status}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    ok.await;
    // a test run has no keyring: the token is in the plain file, and only there
    let data = world.profile.data();
    assert_eq!(
        std::fs::read_to_string(data.join("telegram-token")).unwrap(),
        FAKE_TOKEN
    );
    assert!(!data.join("telegram-token.bin").exists());
    for file in ["settings.json", "api.json", "telegram-state.json"] {
        if let Ok(text) = std::fs::read_to_string(data.join(file)) {
            assert!(!text.contains(FAKE_TOKEN), "{file}");
        }
    }

    // the settings are saved a moment after a change: a kill before that would lose "on"
    let settings = data.join("settings.json");
    until("the bot saved as on", Duration::from_secs(10), || {
        std::fs::read_to_string(&settings)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|s| s["telegram"]["enabled"] == true)
    })
    .await;
    app.stop();
    let asked = world
        .fake
        .calls()
        .iter()
        .filter(|c| c.method == "getMe")
        .count();
    let _again = world.app();
    // the token read back reaches the bot: Telegram accepts only that token
    let end = Instant::now() + Duration::from_secs(20);
    let status = loop {
        let status = world.status().await;
        if status["state"] == "ok" {
            break status;
        }
        assert!(Instant::now() < end, "never connected again: {status}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(
        (&status["tokenSet"], &status["enabled"], &status["bot"]),
        (&json!(true), &json!(true), &json!(FAKE_BOT_NAME))
    );
    assert!(
        world
            .fake
            .calls()
            .iter()
            .filter(|c| c.method == "getMe")
            .count()
            > asked
    );
    assert!(!status.to_string().contains(FAKE_TOKEN));
    world.close().await;
}
