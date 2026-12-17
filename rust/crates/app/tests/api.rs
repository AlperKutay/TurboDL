//! The local jobs API as the app serves it: `api.json` at every bind of the bridge, the token, and the handlers
//! behind the routes (TS `controller.ts` `startBridge`, `apiHandlers`, `runJob`), over HTTP with the token from
//! `api.json`, as a client sees them.
//!
//! `controller.test.ts` has one bridge case ("reports a busy bridge port and recovers when the port changes",
//! `tests/core.rs`); its `api.json` half is here, with the cases the TS checks through its e2e and route tests: the
//! token in the file opens the API, the file follows every bind (a new port, a taken one), the jobs run as TS
//! `runJob` sends them (a file link as a download; a post list of a link that isn't Instagram's, and Instagram's
//! pages TurboDL doesn't read, refused before anything is fetched), an API list leaves the settings as they are, and
//! login, logout and info go through the app's session. The posts-only case is the TS `posts-job.test.ts` "a
//! posts-only file link fails unsupported and downloads nothing" (Task 4 carried it here: `runJob` owns that rule).
//! Web jobs that need yt-dlp are in `crates/testkit/tests/app_api.rs`.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use turbodl_app::core::{AppCore, AppPaths, CoreEvent, Events, NoOpener, StartOptions};
use turbodl_app::instagram::demo::DemoPlatform;
use turbodl_app::instagram::platform::{InstagramPlatform, NoInstagram};
use turbodl_core::api::{ApiLaunch, api_features};
use turbodl_core::categories::categorize;
use turbodl_core::jobs::posts_job::POSTS_UNSUPPORTED;
use turbodl_testkit::{FileSpec, TestServer};

const NOT_INSTAGRAM: &str =
    "TurboDL opens Instagram posts, reels, stories, highlights, profiles and Saved.";

struct App {
    root: tempfile::TempDir,
    core: Arc<AppCore>,
    events: Events,
}

struct Start {
    settings: Value,
    port: Option<u16>,
    launch: Option<ApiLaunch>,
    platform: Arc<dyn InstagramPlatform>,
    root: Option<tempfile::TempDir>,
}

impl Start {
    fn new() -> Self {
        Self {
            settings: json!({}),
            port: Some(0),
            launch: Some(ApiLaunch {
                file: "turbodl-app".into(),
                args: vec!["--hidden".into()],
            }),
            platform: Arc::new(NoInstagram),
            root: None,
        }
    }

    async fn run(self) -> App {
        let root = self.root.unwrap_or_else(|| tempfile::tempdir().unwrap());
        let data = root.path().join("user");
        std::fs::create_dir_all(&data).unwrap();
        let mut settings = json!({ "baseDir": root.path().join("dl").to_string_lossy() });
        for (k, v) in self.settings.as_object().unwrap() {
            settings[k] = v.clone();
        }
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        let core = AppCore::start(
            AppPaths {
                data_dir: data,
                downloads_dir: root.path().join("Downloads"),
            },
            StartOptions {
                port: self.port,
                version: "0.0.1".into(),
                opener: Arc::new(NoOpener),
                save_debounce: Duration::from_millis(10),
                launch: self.launch,
                instagram: self.platform,
                documents_dir: Some(root.path().join("Documents")),
                extension_dir: Some(root.path().join("extension-src")),
                ..StartOptions::default()
            },
        )
        .await
        .unwrap_or_else(|err| panic!("start: {err}"));
        let events = core.subscribe();
        App { root, core, events }
    }
}

async fn start() -> App {
    Start::new().run().await
}

impl App {
    fn data(&self) -> PathBuf {
        self.root.path().join("user")
    }

    fn api_file(&self) -> Value {
        api_file(&self.data())
    }

    fn token(&self) -> String {
        self.api_file()["token"].as_str().unwrap().to_string()
    }

    fn port(&self) -> u16 {
        self.core.snapshot().bridge.port
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        call(self.port(), &self.token(), method, path, body).await
    }

    async fn quit(self) -> tempfile::TempDir {
        self.core.shutdown().await.unwrap();
        drop(self.core);
        self.root
    }

    /// The events so far.
    fn drain(&mut self) -> Vec<CoreEvent> {
        std::iter::from_fn(|| self.events.try_recv()).collect()
    }
}

fn api_file(data: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(data.join("api.json")).unwrap()).unwrap()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn call(
    port: u16,
    token: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = client()
        .request(method, format!("http://127.0.0.1:{port}{path}"))
        .header("Authorization", format!("Bearer {token}"));
    if let Some(body) = body {
        req = req
            .header("Content-Type", "application/json")
            .body(body.to_string());
    }
    let res = req.send().await.unwrap();
    let status = res.status();
    let text = res.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The job's events until its end, as the stream sends them.
async fn events_of(app: &App, id: &str) -> Vec<Value> {
    let res = client()
        .get(format!(
            "http://127.0.0.1:{}/v1/jobs/{id}/events",
            app.port()
        ))
        .header("Authorization", format!("Bearer {}", app.token()))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let text = tokio::time::timeout(Duration::from_secs(20), res.text())
        .await
        .expect("the stream ends with the job")
        .unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn is_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// ---- api.json ----

#[tokio::test(flavor = "multi_thread")]
async fn writes_api_json_when_the_bridge_listens_and_its_token_opens_the_api() {
    let app = start().await;
    let file = app.api_file();
    let port = app.port();
    assert_ne!(port, 0, "the port the bridge got, not the 0 asked for");
    assert!(is_token(file["token"].as_str().unwrap()), "{file}");
    assert_eq!(
        file,
        json!({
            "api": 1,
            "version": "0.0.1",
            "port": port,
            "token": file["token"],
            "launch": { "file": "turbodl-app", "args": ["--hidden"] },
        })
    );
    let (status, info) = app.call(Method::GET, "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        info,
        json!({
            "app": "turbodl",
            "version": "0.0.1",
            "api": 1,
            "instagram": { "signedIn": false },
            "features": api_features(false),
        })
    );
    // without the token, or with another one, nothing
    let (status, body) = call(port, "", Method::GET, "/v1/info", None).await;
    assert_eq!(
        (status, body),
        (StatusCode::FORBIDDEN, json!({ "error": "token" }))
    );
    let other = "0".repeat(64);
    let (status, _) = call(port, &other, Method::GET, "/v1/jobs", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn starts_others_through_this_executable_in_the_tray_unless_told_otherwise() {
    let app = Start {
        launch: None,
        ..Start::new()
    }
    .run()
    .await;
    let exe = std::env::current_exe().unwrap();
    assert_eq!(
        app.api_file()["launch"],
        json!({ "file": exe.to_string_lossy(), "args": ["--hidden"] })
    );
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_the_token_of_an_earlier_run_and_replaces_one_that_isnt_a_token() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    let kept = "0123456789abcdef".repeat(4);
    std::fs::write(
        data.join("api.json"),
        json!({ "api": 1, "token": kept, "port": 1 }).to_string(),
    )
    .unwrap();
    let app = Start {
        root: Some(root),
        ..Start::new()
    }
    .run()
    .await;
    assert_eq!(app.token(), kept);
    let (status, _) = app.call(Method::GET, "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK);
    let root = app.quit().await;
    std::fs::write(data.join("api.json"), json!({ "token": "abc" }).to_string()).unwrap();
    let app = Start {
        root: Some(root),
        ..Start::new()
    }
    .run()
    .await;
    let token = app.token();
    assert!(is_token(&token) && token != "abc", "{token}");
    let (status, _) = app.call(Method::GET, "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK);
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rewrites_api_json_with_the_new_port_after_a_port_change_keeping_the_token() {
    let first = free_port();
    let mut app = Start {
        port: None,
        settings: json!({ "bridgePort": first }),
        ..Start::new()
    }
    .run()
    .await;
    let token = app.token();
    assert_eq!(app.api_file()["port"], first);
    let next = free_port();
    app.core
        .update_settings(json!({ "bridgePort": next }))
        .await;
    // written before the window hears of the bind
    assert!(
        app.drain()
            .iter()
            .any(|e| matches!(e, CoreEvent::Bridge(status) if status.ok && status.port == next))
    );
    let file = app.api_file();
    assert_eq!(file["port"], next);
    assert_eq!(file["token"], token.as_str());
    assert!(!file.as_object().unwrap().contains_key("error"));
    let (status, _) = call(next, &token, Method::GET, "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK);
    // a change that keeps the port writes nothing new
    std::fs::remove_file(app.data().join("api.json")).unwrap();
    app.core
        .update_settings(json!({ "notifyOnComplete": false }))
        .await;
    assert!(!app.data().join("api.json").exists());
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_port_null_with_the_banners_text_on_a_taken_port_and_the_port_once_it_recovers() {
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = blocker.local_addr().unwrap().port();
    let app = Start {
        port: None,
        settings: json!({ "bridgePort": busy }),
        ..Start::new()
    }
    .run()
    .await;
    let taken = format!("Port {busy} is used by another program. Choose another port in Settings.");
    let file = app.api_file();
    assert!(is_token(file["token"].as_str().unwrap()));
    assert_eq!(
        file,
        json!({
            "api": 1,
            "version": "0.0.1",
            "port": null,
            "error": taken,
            "token": file["token"],
            "launch": { "file": "turbodl-app", "args": ["--hidden"] },
        })
    );
    assert_eq!(
        app.core.snapshot().bridge.error.as_deref(),
        Some(taken.as_str())
    );
    let next = free_port();
    app.core
        .update_settings(json!({ "bridgePort": next }))
        .await;
    let file = app.api_file();
    assert_eq!(file["port"], next);
    assert!(!file.as_object().unwrap().contains_key("error"));
    drop(blocker);
    app.quit().await;
}

// ---- jobs (TS `runJob`) ----

#[tokio::test(flavor = "multi_thread")]
async fn runs_a_file_link_as_one_download_into_its_categorys_folder() {
    let server = TestServer::start().await;
    server.set_file("/files/a.zip", FileSpec::new(vec![7u8; 5000]));
    let app = start().await;
    let (status, body) = app
        .call(
            Method::POST,
            "/v1/jobs",
            Some(json!({ "url": server.url("/files/a.zip") })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["job"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["job"]["kind"], "file");
    let events = events_of(&app, &id).await;
    let end = events.last().unwrap();
    assert_eq!(end["type"], "end", "{events:?}");
    assert_eq!(end["job"]["state"], "done", "{end}");
    let dir = root_dir(&app).join(categorize("a.zip", None).label());
    let file = dir.join("a.zip");
    assert_eq!(std::fs::read(&file).unwrap(), vec![7u8; 5000]);
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "file" && e["path"] == file.to_string_lossy().as_ref()),
        "{events:?}"
    );
    // listed, and the same through its own route
    let (_, jobs) = app.call(Method::GET, "/v1/jobs", None).await;
    assert_eq!(jobs["jobs"][0]["id"], id.as_str());
    assert_eq!(app.core.jobs()[0].id, id);
    let (status, job) = app.call(Method::GET, &format!("/v1/jobs/{id}"), None).await;
    assert_eq!(
        (status, &job["job"]["state"]),
        (StatusCode::OK, &json!("done"))
    );
    app.quit().await;
    server.close().await;
}

fn root_dir(app: &App) -> PathBuf {
    app.root.path().join("dl")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_posts_only_file_link_fails_unsupported_and_downloads_nothing() {
    let server = TestServer::start().await;
    server.set_file("/a.zip", FileSpec::new(vec![1u8; 100]));
    let app = start().await;
    let (status, body) = app
        .call(
            Method::POST,
            "/v1/jobs",
            Some(json!({ "url": server.url("/a.zip"), "options": { "postsOnly": true } })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["job"]["id"].as_str().unwrap();
    let end = events_of(&app, id).await.pop().unwrap();
    assert_eq!(
        (
            &end["job"]["state"],
            &end["job"]["reason"],
            &end["job"]["error"]
        ),
        (
            &json!("failed"),
            &json!("unsupported"),
            &json!(POSTS_UNSUPPORTED)
        )
    );
    assert!(app.core.snapshot().downloads.is_empty());
    assert!(server.requests().is_empty(), "nothing fetched");
    app.quit().await;
    server.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_instagram_pages_it_doesnt_read_without_fetching_them() {
    let app = start().await;
    for url in [
        "https://www.instagram.com/explore/",
        "https://instagram.com/accounts/edit/",
    ] {
        let (_, body) = app
            .call(Method::POST, "/v1/jobs", Some(json!({ "url": url })))
            .await;
        let id = body["job"]["id"].as_str().unwrap();
        let end = events_of(&app, id).await.pop().unwrap();
        assert_eq!(
            (
                &end["job"]["state"],
                &end["job"]["reason"],
                &end["job"]["error"]
            ),
            (
                &json!("failed"),
                &json!("unsupported"),
                &json!(NOT_INSTAGRAM)
            ),
            "{url}"
        );
    }
    assert!(app.core.snapshot().downloads.is_empty());
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_an_instagram_link_as_an_instagram_job_and_cancels_it() {
    let app = Start {
        platform: Arc::new(DemoPlatform::new("http://127.0.0.1:9", false)),
        ..Start::new()
    }
    .run()
    .await;
    let (_, body) = app
        .call(
            Method::POST,
            "/v1/jobs",
            Some(json!({ "url": "https://www.instagram.com/demo.user/", "options": { "postsOnly": true } })),
        )
        .await;
    assert_eq!(body["job"]["kind"], "instagramProfile", "{body}");
    let id = body["job"]["id"].as_str().unwrap().to_string();
    // a post list waits for someone to follow it: the app attaches no follower of its own, so it reads nothing
    // (nothing to await for what must not happen)
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, job) = app.call(Method::GET, &format!("/v1/jobs/{id}"), None).await;
    assert_eq!(job["job"]["state"], "running", "{job}");
    assert_eq!(job["job"]["progress"]["done"], 0, "{job}");
    let (status, cancelled) = app
        .call(Method::POST, &format!("/v1/jobs/{id}/cancel"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["job"]["id"], id.as_str());
    let end = events_of(&app, &id).await.pop().unwrap();
    assert_eq!(end["job"]["state"], "cancelled", "{end}");
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_post_list_starts_once_a_client_follows_it_and_streams_its_posts() {
    let app = Start {
        platform: Arc::new(DemoPlatform::new("http://127.0.0.1:9", false)),
        ..Start::new()
    }
    .run()
    .await;
    let (_, body) = app
        .call(
            Method::POST,
            "/v1/jobs",
            // the demo's post pages carry no times, and a list ends after 3 such pages in a row (as in the TS): 2
            Some(json!({ "url": "https://www.instagram.com/demo.open/", "options": { "postsOnly": true, "limit": 2 } })),
        )
        .await;
    let id = body["job"]["id"].as_str().unwrap().to_string();
    let events = events_of(&app, &id).await;
    let posts: Vec<&str> = events
        .iter()
        .filter(|e| e["type"] == "post")
        .map(|e| e["post"]["code"].as_str().unwrap())
        .collect();
    assert_eq!(posts, ["DO1", "DO2"], "{events:?}");
    let end = events.last().unwrap();
    assert_eq!(
        (
            &end["type"],
            &end["job"]["state"],
            &end["job"]["progress"]["done"]
        ),
        (&json!("end"), &json!("done"), &json!(2)),
        "{end}"
    );
    assert!(
        app.core.snapshot().downloads.is_empty(),
        "a post list downloads nothing"
    );
    app.quit().await;
}

/// The web jobs share 3 places for probing (TS `webSlots`): 5 file links whose probes each take a while reach the
/// server 3 at a time, and all end.
#[tokio::test(flavor = "multi_thread")]
async fn lets_at_most_3_web_jobs_probe_at_once_across_the_apps_jobs() {
    let server = TestServer::start().await;
    for i in 0..5 {
        server.set_file(
            &format!("/slow/{i}.zip"),
            FileSpec {
                status: Some(404),
                delay: Some(Duration::from_millis(1500)),
                ..FileSpec::new(Vec::new())
            },
        );
    }
    let app = start().await;
    let mut ids = Vec::new();
    for i in 0..5 {
        let (_, body) = app
            .call(
                Method::POST,
                "/v1/jobs",
                Some(json!({ "url": server.url(&format!("/slow/{i}.zip")) })),
            )
            .await;
        ids.push(body["job"]["id"].as_str().unwrap().to_string());
    }
    for _ in 0..500 {
        if server.requests().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // a while for a 4th to come in, were each job given its own places (nothing to await for what must not happen)
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(server.requests().len(), 3);
    for id in &ids {
        let end = events_of(&app, id).await.pop().unwrap();
        assert_eq!(
            (&end["job"]["state"], &end["job"]["reason"]),
            (&json!("failed"), &json!("notFound")),
            "{end}"
        );
    }
    assert_eq!(server.requests().len(), 5);
    app.quit().await;
    server.close().await;
}

// ---- lists ----

#[tokio::test(flavor = "multi_thread")]
async fn starts_an_api_list_with_its_own_options_and_leaves_the_settings_as_they_are() {
    let app = start().await;
    let settings = app.data().join("settings.json");
    let before = std::fs::read_to_string(&settings).unwrap();
    let (status, body) = app
        .call(
            Method::POST,
            "/v1/lists",
            Some(json!({ "profiles": ["one.user", "@two.user"], "wait": { "min": 7, "max": 9 }, "options": { "highlights": false } })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let list = &body["list"];
    assert_eq!(list["name"], "API list");
    assert_eq!(list["wait"], json!({ "min": 7, "max": 9 }));
    assert_eq!(list["options"]["highlights"], false);
    assert_eq!(list["options"]["posts"], true);
    let (_, current) = app.call(Method::GET, "/v1/lists/current", None).await;
    assert_eq!(current["list"]["name"], "API list");
    // a second one while it hasn't finished: 409
    let (status, _) = app
        .call(
            Method::POST,
            "/v1/lists",
            Some(json!({ "profiles": ["x"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, stopped) = app.call(Method::POST, "/v1/lists/current/stop", None).await;
    assert_eq!(
        (status, &stopped["list"]["state"]),
        (StatusCode::OK, &json!("stopped"))
    );
    // past the settings' 10 ms save delay: a write would be on disk by now (nothing to await for what must not happen)
    tokio::time::sleep(Duration::from_millis(100)).await;
    // nothing of it was remembered for the screen's next list (D12)
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), before);
    let s = app.core.snapshot().settings;
    assert_ne!((s.list_wait.min, s.list_wait.max), (7, 9));
    let (status, closed) = app.call(Method::DELETE, "/v1/lists/current", None).await;
    assert_eq!((status, closed), (StatusCode::OK, json!({ "list": null })));
    assert!(app.core.snapshot().profile_list.is_none());
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_an_api_list_that_would_save_tagged_posts_alone_signed_out() {
    let app = start().await;
    let (status, body) = app
        .call(
            Method::POST,
            "/v1/lists",
            Some(json!({ "profiles": ["one.user"], "options": { "posts": false, "highlights": false, "tagged": true } })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(app.core.snapshot().profile_list.is_none());
    app.quit().await;
}

// ---- Instagram ----

#[tokio::test(flavor = "multi_thread")]
async fn signs_in_through_the_apps_window_and_out_through_the_apps_sign_out() {
    let mut app = Start {
        platform: Arc::new(DemoPlatform::new("http://127.0.0.1:9", true)),
        ..Start::new()
    }
    .run()
    .await;
    let (_, info) = app.call(Method::GET, "/v1/info", None).await;
    assert_eq!(info["instagram"], json!({ "signedIn": false }));
    let (status, login) = app.call(Method::POST, "/v1/instagram/login", None).await;
    assert_eq!(
        (status, login),
        (
            StatusCode::OK,
            json!({ "signedIn": true, "username": "demo.user" })
        )
    );
    assert!(app.core.snapshot().instagram.signed_in);
    // the name the app already knows, nothing asked of Instagram for it
    let (_, info) = app.call(Method::GET, "/v1/info", None).await;
    assert_eq!(
        info["instagram"],
        json!({ "signedIn": true, "username": "demo.user" })
    );
    app.drain();
    let (status, out) = app.call(Method::POST, "/v1/instagram/logout", None).await;
    assert_eq!(
        (status, out),
        (StatusCode::OK, json!({ "signedIn": false }))
    );
    assert!(!app.core.snapshot().instagram.signed_in);
    assert!(
        app.drain()
            .iter()
            .any(|e| matches!(e, CoreEvent::Instagram(state) if !state.signed_in)),
        "the windows hear of it"
    );
    let (_, info) = app.call(Method::GET, "/v1/info", None).await;
    assert_eq!(info["instagram"], json!({ "signedIn": false }));
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_signed_out_when_the_sign_in_window_is_closed_first() {
    let app = start().await;
    let (status, login) = app.call(Method::POST, "/v1/instagram/login", None).await;
    assert_eq!(
        (status, login),
        (StatusCode::OK, json!({ "signedIn": false }))
    );
    app.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn info_names_the_account_only_when_signed_in() {
    let app = Start {
        platform: Arc::new(DemoPlatform::new("http://127.0.0.1:9", false)),
        ..Start::new()
    }
    .run()
    .await;
    // signed in from the start, the name not learned yet: none, and nothing is asked of Instagram for it
    let (_, info) = app.call(Method::GET, "/v1/info", None).await;
    assert_eq!(info["instagram"], json!({ "signedIn": true }));
    app.core.instagram_account().await;
    let (_, info) = app.call(Method::GET, "/v1/info", None).await;
    assert_eq!(
        info["instagram"],
        json!({ "signedIn": true, "username": "demo.user" })
    );
    app.quit().await;
}
