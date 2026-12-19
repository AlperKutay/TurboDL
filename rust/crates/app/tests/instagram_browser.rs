//! The Chrome/Edge page driver and sign-in window against a stand-in for Instagram served on 127.0.0.1 (like the e2e
//! tests' `TURBODL_INSTAGRAM_SITE`), driving the real installed browser headless. Nothing here talks to Instagram,
//! except the one signed-out check behind `TURBODL_LIVE=1`. Each test makes its browser profiles in a temp folder of
//! its own and checks it is empty (and no browser runs from it) afterwards. Without Chrome or Edge the tests skip.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;
use turbodl_app::instagram_browser::locate::find_browser;
use turbodl_app::instagram_browser::{BrowserOptions, CdpBrowser, CdpPage, sweep_profiles};
use turbodl_core::instagram::driver::{
    Answer, CANCELLED, PageDriver, PageFactory, ProfileDriver, SignInWindow, TaggedDriver,
};
use turbodl_core::instagram::js_json::{object, string};
use turbodl_core::instagram::posts_request::{posts_request, tagged_request};
use turbodl_core::instagram::profile::{SIGNED_OUT_POSTS_QUERY, SIGNED_OUT_TRAY_QUERY};
use turbodl_core::instagram::signed_out::{NO_LSD, OperationIds};
use turbodl_core::model::{BrowserCookie, SameSite};
use turbodl_testkit::process::process_alive;
use turbodl_testkit::{FileSpec, HandlerAnswer, TestServer};

/// How long a browser may take to start here: every test starts its own at once, and a slow runner (the macOS Intel
/// one) took longer than the app's 10 s for the first of them.
const START_LIMIT: Duration = Duration::from_secs(60);

/// The installed browser, or a note that the test is skipped.
/// `TURBODL_TEST_BROWSER`: the browser the tests run (Edge, say, where Chrome is found first).
fn test_browser() -> Option<PathBuf> {
    std::env::var_os("TURBODL_TEST_BROWSER").map(PathBuf::from)
}

fn browser_found() -> bool {
    let found = test_browser().is_some() || find_browser().is_some();
    if !found {
        eprintln!("skipped: neither Chrome nor Edge is installed");
    }
    found
}

fn html(body: &str) -> FileSpec {
    FileSpec {
        content_type: Some("text/html; charset=utf-8".into()),
        ..FileSpec::new(format!(
            "<!doctype html><html><head><title>Stand-in</title></head><body>{body}</body></html>"
        ))
    }
}

fn typed(data: &str, content_type: &str) -> FileSpec {
    FileSpec {
        content_type: Some(content_type.into()),
        ..FileSpec::new(data.to_string())
    }
}

fn json_answer(data: String, content_type: &str) -> HandlerAnswer {
    HandlerAnswer {
        status: None,
        data: data.into_bytes(),
        content_type: Some(content_type.into()),
    }
}

/// A browser for one test: its own query-id store and profiles folder, the stand-in allowed.
struct Rig {
    server: TestServer,
    base: String,
    profiles: tempfile::TempDir,
    ids: &'static OperationIds,
    browser: CdpBrowser,
}

async fn rig() -> Rig {
    rig_on(TestServer::start().await)
}

fn rig_on(server: TestServer) -> Rig {
    let base = server.url("");
    let base = base.trim_end_matches('/').to_string();
    let profiles = tempfile::tempdir().unwrap();
    let ids: &'static OperationIds = Box::leak(Box::new(OperationIds::new()));
    let browser = CdpBrowser::new(BrowserOptions {
        executable: test_browser(),
        test_site: Some(base.clone()),
        ids,
        profiles: profiles.path().to_path_buf(),
        headless_sign_in: true,
        start_limit: START_LIMIT,
    });
    Rig {
        server,
        base,
        profiles,
        ids,
        browser,
    }
}

impl Rig {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests_to(&self, path: &str) -> Vec<turbodl_testkit::RequestLog> {
        self.server
            .requests()
            .into_iter()
            .filter(|r| r.path == path)
            .collect()
    }

    /// Every browser of this test is gone, and its profile with it.
    async fn assert_clean(&self) {
        let dir = self.profiles.path();
        assert!(
            wait_for(Duration::from_secs(20), || std::fs::read_dir(dir)
                .unwrap()
                .next()
                .is_none())
            .await,
            "a browser profile was left in {}",
            dir.display()
        );
        // and none of the rig's browsers is counted as running (what the app's quit waits for)
        let running = self.browser.running();
        assert!(
            wait_for(Duration::from_secs(20), || running.now() == 0).await,
            "{} browsers still counted as running",
            running.now()
        );
        // the job's processes end a moment after the kill
        let browsers = || {
            processes_running_from(dir)
                .into_iter()
                .filter(|l| !l.to_lowercase().contains("identity_helper.exe"))
                .collect::<Vec<_>>()
        };
        assert!(
            wait_for(Duration::from_secs(10), || browsers().is_empty()).await,
            "a browser still runs from {}: {:?}",
            dir.display(),
            browsers()
        );
        // Edge's identity_helper.exe (started by Windows outside the browser's process tree, so outside its job) ends
        // on its own once the browser is gone, sometimes after more than 10 s
        assert!(
            wait_for(Duration::from_secs(40), || processes_running_from(dir)
                .is_empty())
            .await,
            "a helper still runs from {}: {:?}",
            dir.display(),
            processes_running_from(dir)
        );
    }
}

async fn wait_for(limit: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    ready()
}

async fn wait_for_async<F: std::future::Future<Output = bool>>(
    limit: Duration,
    mut ready: impl FnMut() -> F,
) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if ready().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ready().await
}

async fn documents_with(page: &CdpPage, needle: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let documents = page.documents().await;
        if documents.iter().any(|d| d.contains(needle)) || Instant::now() >= deadline {
            return documents;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// How many processes have `dir` on their command line (a browser started with a profile in it).
fn processes_running_from(dir: &Path) -> Vec<String> {
    let needle = dir.to_string_lossy().to_string();
    #[cfg(windows)]
    let listed = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_Process | ForEach-Object { $_.CommandLine }",
        ])
        .output();
    #[cfg(unix)]
    let listed = std::process::Command::new("ps")
        .args(["-ww", "-eo", "args"])
        .output();
    let listed = String::from_utf8_lossy(&listed.expect("process list").stdout).to_string();
    listed
        .lines()
        .filter(|l| l.contains(&needle))
        .map(str::to_string)
        .collect()
}

/// A month from now, in whole seconds (browsers cap a cookie's life at 400 days).
fn in_a_month() -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    (now.as_secs() + 30 * 24 * 3600) as f64
}

fn cookie(domain: &str, name: &str, value: &str) -> BrowserCookie {
    BrowserCookie {
        domain: domain.into(),
        host_only: true,
        path: "/".into(),
        secure: false,
        expires: in_a_month(),
        name: name.into(),
        value: value.into(),
        http_only: Some(true),
        same_site: Some(SameSite::Lax),
    }
}

const POSTS: &str = "xdt_api__v1__feed__user_timeline_graphql_connection";

fn connection(ks: &[u32], cursor: Option<&str>) -> String {
    let edges: Vec<String> = ks
        .iter()
        .map(|k| format!(r#"{{"node":{{"pk":"38000000000000000{k}","code":"C000{k}"}}}}"#))
        .collect();
    format!(
        r#"{{"data":{{"{POSTS}":{{"edges":[{}],"page_info":{{"end_cursor":{},"has_next_page":{}}}}}}}}}"#,
        edges.join(","),
        cursor.map_or("null".to_string(), |c| format!("\"{c}\"")),
        cursor.is_some()
    )
}

/// The fake CDN script defining the signed-out posts query's id, as Instagram's scripts define it.
fn relay_script(id: &str) -> String {
    format!(
        r#"__d("{SIGNED_OUT_POSTS_QUERY}_instagramRelayOperation",[],(function(a,b,c,d,e,f){{e.exports="{id}"}}),null);"#
    )
}

/// A profile page as Instagram sends it: the profile in the page, its lsd, a script from the "CDN", an answer it
/// fetches, and its own paging request (graphql POST with a cursor) at once.
fn profile_site(rig: &Rig) -> Arc<Mutex<Vec<String>>> {
    let user = r#"{"data":{"user":{"pk":"5100000000000000001","username":"sample.user"}}}"#;
    let variables = r#"{"after":"cursor-1","first":12,"username":"sample.user"}"#;
    let page = format!(
        r#"<script type="application/json">{user}</script>
<script>window.__lsd = ["LSD",[],{{"token":"lsd-1"}}];</script>
<script src="/static/app.js"></script>
<script>
fetch("/api/v1/feed/first/").then((r) => r.text());
fetch("/report?webdriver=" + navigator.webdriver);
const xhr = new XMLHttpRequest();
xhr.open("POST", "/api/graphql");
xhr.setRequestHeader("Content-Type", "application/x-www-form-urlencoded");
xhr.setRequestHeader("X-FB-Friendly-Name", "PolarisProfilePostsTabContentQuery_connection");
xhr.send("variables=" + encodeURIComponent({variables:?}) + "&doc_id=1");
</script>"#
    );
    rig.server.set_file("/sample.user/", html(&page));
    rig.server.set_file(
        "/static/app.js",
        typed(&relay_script("9876"), "text/javascript"),
    );
    rig.server.set_file(
        "/api/v1/feed/first/",
        typed(r#"{"first":true}"#, "application/json"),
    );
    rig.server.set_file("/report", typed("ok", "text/plain"));
    let answered = Arc::new(Mutex::new(Vec::new()));
    let seen = answered.clone();
    rig.server.set_handler("/api/graphql", move |body| {
        let form: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let field = |name: &str| form.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        if let Some(doc_id) = field("doc_id").filter(|d| d != "1") {
            // a signed-out query
            seen.lock().unwrap().push(format!(
                "query {doc_id} {}",
                field("lsd").unwrap_or_default()
            ));
            return json_answer(connection(&[7], None), "application/json");
        }
        let variables: serde_json::Value =
            serde_json::from_str(&field("variables").unwrap_or_default()).unwrap();
        let after = variables["after"].as_str().unwrap_or_default().to_string();
        seen.lock().unwrap().push(after.clone());
        let answer = if after == "cursor-1" {
            connection(&[3, 4], Some("cursor-2"))
        } else {
            connection(&[5, 6], None)
        };
        json_answer(answer, "text/javascript")
    });
    answered
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_the_embedded_json_and_the_answers_the_page_fetched_as_plain_chrome() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    profile_site(&rig);
    let page = rig.browser.page(&[], posts_request);
    assert_eq!(page.final_url(), "about:blank");
    page.load(&rig.url("/sample.user/")).await.unwrap();
    // both answers the page fetched (each is kept as it arrives, in any order)
    documents_with(&page, POSTS).await;
    let documents = documents_with(&page, r#"{"first":true}"#).await;
    // what the page came with first, then what it fetched
    assert!(documents[0].contains("sample.user"), "{documents:?}");
    assert!(documents.iter().any(|d| d == r#"{"first":true}"#));
    assert!(documents.iter().any(|d| d.contains(POSTS)));
    assert_eq!(page.final_url(), rig.url("/sample.user/"));
    // the page and its requests see plain Chrome, not a headless or automated one
    let reports = rig.requests_to("/report");
    assert_eq!(reports[0].url, "/report?webdriver=false");
    for r in rig.requests_to("/sample.user/").iter().chain(&reports) {
        let agent = r.header("user-agent").unwrap();
        assert!(
            agent.contains("Chrome/") && !agent.contains("Headless"),
            "{agent}"
        );
        // the client hints name the browser's brands, none of them headless
        let hints = r.header("sec-ch-ua").unwrap_or_default();
        assert!(
            hints.contains("\"Chromium\"")
                && (hints.contains("\"Google Chrome\"") || hints.contains("\"Microsoft Edge\""))
                && !hints.contains("Headless"),
            "{hints:?}"
        );
    }
    let agent = rig.browser.user_agent().await.unwrap();
    assert_eq!(Some(agent.as_str()), reports[0].header("user-agent"));
    page.close();
    assert_eq!(page.final_url(), "about:blank");
    // a closed page has nothing embedded any more; what it received stays (as TS)
    assert!(
        !page
            .documents()
            .await
            .iter()
            .any(|d| d.contains("sample.user"))
    );
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_on_by_resending_the_page_s_own_request_after_the_first_load_is_read() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    let answered = profile_site(&rig);
    let page = rig
        .browser
        .page(&[cookie("127.0.0.1", "sessionid", "s1")], posts_request);
    page.load(&rig.url("/sample.user/")).await.unwrap();
    let documents = documents_with(&page, "cursor-2").await;
    assert!(documents.iter().any(|d| d.contains("cursor-2")));
    page.stop_collecting();
    assert!(!page.documents().await.iter().any(|d| d.contains(POSTS)));
    let next = page
        .resend("cursor-2")
        .await
        .unwrap()
        .expect("the page's request");
    assert_eq!(next.status, 200);
    assert!(
        next.text.contains("C0005") && next.text.contains("C0006"),
        "{}",
        next.text
    );
    // the page's own request (cursor-1), then TurboDL's re-send of it (cursor-2), with the page's own headers
    assert_eq!(*answered.lock().unwrap(), ["cursor-1", "cursor-2"]);
    let resent = rig.requests_to("/api/graphql");
    assert_eq!(
        resent[1].header("x-fb-friendly-name"),
        Some("PolarisProfilePostsTabContentQuery_connection")
    );
    // nothing new is kept once the first load is read
    assert!(!page.documents().await.iter().any(|d| d.contains(POSTS)));
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_made_no_paging_request_has_nothing_to_resend() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file(
        "/quiet/",
        html(r#"<script type="application/json">{"a":1}</script>"#),
    );
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/quiet/")).await.unwrap();
    assert_eq!(page.documents().await, [r#"{"a":1}"#]);
    assert_eq!(page.resend("c").await, Ok(None));
    page.close();
    assert_eq!(page.resend("c").await, Ok(None));
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tagged_page_keeps_its_usertags_answers_and_resends_the_rest_feed_with_the_next_max_id() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file(
        "/sample.user/tagged/",
        html(r#"<script>fetch("/api/v1/usertags/51/feed/?count=12", { headers: { "X-IG-App-ID": "936619743392459" } }).then((r) => r.text()); fetch("/api/v1/other/").then((r) => r.text());</script>"#),
    );
    rig.server.set_file(
        "/api/v1/usertags/51/feed/",
        typed(
            r#"{"items":[],"more_available":true,"next_max_id":"m1"}"#,
            "application/json",
        ),
    );
    rig.server.set_file(
        "/api/v1/other/",
        typed(r#"{"other":true}"#, "application/json"),
    );
    let page = rig
        .browser
        .page(&[cookie("127.0.0.1", "sessionid", "s1")], tagged_request);
    page.load(&rig.url("/sample.user/tagged/")).await.unwrap();
    documents_with(&page, "other").await;
    assert!(
        wait_for(Duration::from_secs(10), || page.usertags_answers().len()
            == 1)
        .await
    );
    assert!(page.usertags_answers()[0].contains("next_max_id"));
    page.stop_collecting();
    assert!(page.usertags_answers().is_empty());
    let next = page
        .resend("m1")
        .await
        .unwrap()
        .expect("the usertags request");
    assert!(next.text.contains("more_available"));
    let feeds = rig.requests_to("/api/v1/usertags/51/feed/");
    assert_eq!(feeds.len(), 2);
    assert_eq!(feeds[1].url, "/api/v1/usertags/51/feed/?count=12&max_id=m1");
    assert_eq!(feeds[1].header("x-ig-app-id"), Some("936619743392459"));
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_answer_of_a_burst_of_requests_is_kept() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    for n in 0..50 {
        rig.server.set_file(
            &format!("/api/v1/n/{n}/"),
            typed(&format!(r#"{{"n":{n}}}"#), "application/json"),
        );
    }
    rig.server.set_file(
        "/burst/",
        html(r#"<script>for (let n = 0; n < 50; n++) fetch(`/api/v1/n/${n}/`).then((r) => r.text());</script>"#),
    );
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/burst/")).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut kept = 0;
    while Instant::now() < deadline {
        kept = page.documents().await.len();
        if kept == 50 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(kept, 50);
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_out_query_goes_out_with_the_id_scanned_from_the_scripts_and_the_page_s_lsd() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    let answered = profile_site(&rig);
    let page = rig.browser.page(&[], posts_request);
    let variables = object([("after", string("cursor-1")), ("first", string("12"))]);
    // the id isn't known yet
    assert_eq!(
        page.signed_out_query(SIGNED_OUT_POSTS_QUERY, &variables, None)
            .await,
        Ok(None)
    );
    page.load(&rig.url("/sample.user/")).await.unwrap();
    assert!(
        wait_for(Duration::from_secs(20), || rig
            .ids
            .get(SIGNED_OUT_POSTS_QUERY)
            .is_some())
        .await
    );
    assert_eq!(rig.ids.get(SIGNED_OUT_POSTS_QUERY).as_deref(), Some("9876"));
    let answer = page
        .signed_out_query(SIGNED_OUT_POSTS_QUERY, &variables, None)
        .await
        .unwrap()
        .expect("an answer");
    assert_eq!(
        answer,
        Answer {
            status: 200,
            text: connection(&[7], None)
        }
    );
    assert!(
        answered
            .lock()
            .unwrap()
            .contains(&"query 9876 lsd-1".to_string())
    );
    let query = rig.requests_to("/api/graphql").into_iter().last().unwrap();
    assert_eq!(query.header("x-fb-lsd"), Some("lsd-1"));
    assert_eq!(
        query.header("x-fb-friendly-name"),
        Some(SIGNED_OUT_POSTS_QUERY)
    );
    assert_eq!(query.header("x-ig-app-id"), Some("936619743392459"));
    // a query whose id no script defined
    assert_eq!(
        page.signed_out_query(SIGNED_OUT_TRAY_QUERY, &variables, None)
            .await,
        Ok(None)
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        page.signed_out_query(SIGNED_OUT_POSTS_QUERY, &variables, Some(&cancel))
            .await,
        Err(CANCELLED.to_string())
    );
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_without_an_lsd_says_so() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file(
        "/no.lsd/",
        html(r#"<script src="/static/app.js"></script>"#),
    );
    rig.server.set_file(
        "/static/app.js",
        typed(&relay_script("5555"), "application/javascript"),
    );
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/no.lsd/")).await.unwrap();
    assert!(
        wait_for(Duration::from_secs(20), || rig
            .ids
            .get(SIGNED_OUT_POSTS_QUERY)
            .is_some())
        .await
    );
    let variables = object([("after", string("c"))]);
    assert_eq!(
        page.signed_out_query(SIGNED_OUT_POSTS_QUERY, &variables, None)
            .await,
        Err(NO_LSD.to_string())
    );
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_scripts_the_page_listed_are_scanned_again_once_per_run() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    profile_site(&rig);
    // signed in: scripts aren't read for ids as they arrive
    let page = rig
        .browser
        .page(&[cookie("127.0.0.1", "sessionid", "s1")], posts_request);
    page.load(&rig.url("/sample.user/")).await.unwrap();
    documents_with(&page, POSTS).await;
    assert!(rig.ids.missing());
    assert_eq!(rig.ids.get(SIGNED_OUT_POSTS_QUERY), None);
    page.rescan_scripts().await;
    assert_eq!(rig.ids.get(SIGNED_OUT_POSTS_QUERY).as_deref(), Some("9876"));
    assert_eq!(rig.requests_to("/static/app.js").len(), 2);
    // once per run, even on another page
    rig.ids.forget(SIGNED_OUT_POSTS_QUERY, None);
    page.rescan_scripts().await;
    let other = rig
        .browser
        .page(&[cookie("127.0.0.1", "sessionid", "s1")], posts_request);
    other.load(&rig.url("/sample.user/")).await.unwrap();
    other.rescan_scripts().await;
    assert_eq!(rig.ids.get(SIGNED_OUT_POSTS_QUERY), None);
    page.close();
    other.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn kept_cookies_go_in_before_the_page_loads() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file("/p/X/", html("post"));
    let cookies = [
        cookie("127.0.0.1", "sessionid", "s1"),
        cookie("127.0.0.1", "csrftoken", "t1"),
    ];
    let page = rig.browser.open(&cookies, posts_request);
    page.load(&rig.url("/p/X/")).await.unwrap();
    let sent = rig.requests_to("/p/X/");
    let header = sent[0].header("cookie").unwrap_or_default();
    assert!(
        header.contains("sessionid=s1") && header.contains("csrftoken=t1"),
        "{header}"
    );
    drop(page);
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_and_frames_never_leave_the_site() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    let outside = TestServer::start().await;
    outside.set_file("/elsewhere/", html("elsewhere"));
    // "localhost" is another origin than the stand-in's 127.0.0.1
    let away = outside.url("/elsewhere/").replace("127.0.0.1", "localhost");
    rig.server.set_file(
        "/redirect/",
        FileSpec {
            redirect_to: Some(away.clone()),
            ..FileSpec::new(Vec::new())
        },
    );
    rig.server.set_file("/framed/", html(&format!(r#"<iframe src="{away}"></iframe><script type="application/json">{{"framed":1}}</script>"#)));
    rig.server.set_file(
        "/leaves/",
        html(&format!(r#"<script>location.href = "{away}";</script>"#)),
    );
    for path in ["/redirect/", "/framed/", "/leaves/"] {
        let page = rig.browser.page(&[], posts_request);
        page.load(&rig.url(path)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !page.final_url().contains("localhost"),
            "{path}: {}",
            page.final_url()
        );
        page.close();
    }
    assert!(
        outside.requests().is_empty(),
        "{:?}",
        outside
            .requests()
            .iter()
            .map(|r| &r.url)
            .collect::<Vec<_>>()
    );
    outside.close().await;
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_final_address_follows_a_redirect_and_a_page_that_changes_it_itself() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file(
        "/p/X/",
        FileSpec {
            redirect_to: Some("/accounts/login/?next=/p/X/".into()),
            ..FileSpec::new(Vec::new())
        },
    );
    rig.server.set_file("/accounts/login/", html("sign in"));
    rig.server.set_file(
        "/p/Y/",
        html(r#"<script>setTimeout(() => history.pushState({}, "", "/challenge/abc/"), 200);</script>"#),
    );
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/p/X/")).await.unwrap();
    let login = rig.url("/accounts/login/?next=/p/X/");
    assert!(
        wait_for(Duration::from_secs(10), || page.final_url() == login).await,
        "{}",
        page.final_url()
    );
    page.close();
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/p/Y/")).await.unwrap();
    let challenge = rig.url("/challenge/abc/");
    assert!(
        wait_for(Duration::from_secs(10), || page.final_url() == challenge).await,
        "{}",
        page.final_url()
    );
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_of_the_page_sends_the_same_user_agent() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file("/report", typed("ok", "text/plain"));
    rig.server.set_file(
        "/worker.js",
        typed(r#"fetch("/report?from=worker");"#, "text/javascript"),
    );
    rig.server.set_file(
        "/working/",
        html(r#"<script>new Worker("/worker.js");</script>"#),
    );
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/working/")).await.unwrap();
    assert!(
        wait_for(Duration::from_secs(10), || !rig
            .requests_to("/report")
            .is_empty())
        .await
    );
    let page_agent = rig.requests_to("/working/")[0]
        .header("user-agent")
        .unwrap()
        .to_string();
    for r in rig
        .requests_to("/worker.js")
        .iter()
        .chain(&rig.requests_to("/report"))
    {
        assert_eq!(
            r.header("user-agent"),
            Some(page_agent.as_str()),
            "{}",
            r.url
        );
    }
    assert!(!page_agent.contains("Headless"));
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_site_with_a_certificate_nobody_trusts_never_loads() {
    if !browser_found() {
        return;
    }
    let rig = rig_on(TestServer::start_tls().await);
    assert!(rig.base.starts_with("https://"));
    rig.server.set_file(
        "/p/X/",
        html(r#"<script type="application/json">{"loaded":1}</script>"#),
    );
    rig.server.set_file(
        "/accounts/login/",
        html(r#"<script>document.cookie = "sessionid=bad; path=/";</script>"#),
    );
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/p/X/")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!page.documents().await.iter().any(|d| d.contains("loaded")));
    page.close();
    // the sign-in window doesn't show it either: no page, no session
    let signed_in =
        tokio::time::timeout(Duration::from_secs(4), rig.browser.sign_in(None, &[])).await;
    assert!(signed_in.is_err(), "{signed_in:?}");
    assert!(
        rig.server.requests().is_empty(),
        "{:?}",
        rig.server
            .requests()
            .iter()
            .map(|r| &r.url)
            .collect::<Vec<_>>()
    );
    rig.assert_clean().await;
}

/// The port and path a browser wrote to its `DevToolsActivePort` file, once it has written both.
async fn devtools_port(file: &Path) -> (String, String) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let mut lines = text.lines();
        if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
            return (port.to_string(), path.to_string());
        }
        assert!(
            Instant::now() < deadline,
            "no DevTools port in {}",
            file.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Attaches to a running browser over its DevTools port (read from its profile), as another client would.
async fn outside_browser(profile: &Path) -> (chromiumoxide::Browser, tokio::task::JoinHandle<()>) {
    let (port, path) = devtools_port(&profile.join("DevToolsActivePort")).await;
    let (browser, mut handler) =
        chromiumoxide::Browser::connect(format!("ws://127.0.0.1:{port}{path}"))
            .await
            .unwrap();
    let handling = tokio::spawn(async move { while handler.next().await.is_some() {} });
    (browser, handling)
}

async fn page_targets(browser: &chromiumoxide::Browser) -> Vec<String> {
    browser
        .execute(chromiumoxide::cdp::browser_protocol::target::GetTargetsParams::default())
        .await
        .unwrap()
        .result
        .target_infos
        .iter()
        .filter(|t| t.r#type == "page")
        .map(|t| t.url.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn windows_the_page_opens_are_closed_with_or_without_an_opener() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file("/opens/", html("opens"));
    rig.server.set_file("/popup1/", html("popup"));
    rig.server.set_file("/popup2/", html("popup"));
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/opens/")).await.unwrap();
    let (_, profile) = page.browser_process().unwrap();
    let (outside, handling) = outside_browser(&profile).await;
    // the page's own tab, as the outside client sees it
    let deadline = Instant::now() + Duration::from_secs(10);
    let tab = loop {
        let pages = outside.pages().await.unwrap();
        let mut found = None;
        for p in pages {
            if p.url()
                .await
                .ok()
                .flatten()
                .is_some_and(|u| u.ends_with("/opens/"))
            {
                found = Some(p);
            }
        }
        if let Some(found) = found {
            break found;
        }
        assert!(Instant::now() < deadline, "the page's tab");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // as if the user clicked: the popup blocker lets both through
    let open = chromiumoxide::cdp::js_protocol::runtime::EvaluateParams::builder()
        .expression(r#"window.open("/popup1/"); window.open("/popup2/", "_blank", "noopener"); 1"#)
        .user_gesture(true)
        .build()
        .unwrap();
    tab.execute(open).await.unwrap();
    // and a window with no opener at all
    let _ = outside
        .execute(
            chromiumoxide::cdp::browser_protocol::target::CreateTargetParams::new(
                rig.url("/popup2/"),
            ),
        )
        .await;
    let only_ours = wait_for_async(Duration::from_secs(10), || async {
        let pages = page_targets(&outside).await;
        pages.len() == 1 && pages[0].ends_with("/opens/")
    })
    .await;
    assert!(only_ours, "{:?}", page_targets(&outside).await);
    handling.abort();
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_prompts_are_denied() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file("/report", typed("ok", "text/plain"));
    rig.server.set_file(
        "/asks/",
        html(r#"<script>navigator.geolocation.getCurrentPosition(() => fetch("/report?location=granted"), (e) => fetch("/report?location=" + e.code));</script>"#),
    );
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/asks/")).await.unwrap();
    assert!(
        wait_for(Duration::from_secs(10), || !rig
            .requests_to("/report")
            .is_empty())
        .await
    );
    // 1: PERMISSION_DENIED
    assert_eq!(rig.requests_to("/report")[0].url, "/report?location=1");
    page.close();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_kills_the_browser_and_removes_its_profile() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file("/p/X/", html("post"));
    let page = rig.browser.page(&[], posts_request);
    page.load(&rig.url("/p/X/")).await.unwrap();
    let (pid, profile) = page.browser_process().expect("a running browser");
    let pid = pid.unwrap();
    assert!(process_alive(pid));
    assert!(profile.starts_with(rig.profiles.path()) && profile.is_dir());
    assert!(!processes_running_from(rig.profiles.path()).is_empty());
    page.close_async().await;
    page.close();
    assert!(!process_alive(pid));
    assert!(!profile.exists());
    assert!(page.browser_process().is_none());
    // loading a closed page opens nothing
    page.load(&rig.url("/p/X/")).await.unwrap();
    assert!(page.browser_process().is_none());
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_closed_while_it_loads_leaves_nothing_behind() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file("/p/X/", html("post"));
    for wait in [0, 150, 400] {
        let page = Arc::new(rig.browser.page(&[], posts_request));
        let loading = tokio::spawn({
            let page = page.clone();
            let url = rig.url("/p/X/");
            async move { page.load(&url).await }
        });
        tokio::time::sleep(Duration::from_millis(wait)).await;
        page.close();
        loading.await.unwrap().unwrap();
        assert!(page.browser_process().is_none());
    }
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_browser_is_a_clear_message() {
    let profiles = tempfile::tempdir().unwrap();
    let browser = CdpBrowser::new(BrowserOptions {
        executable: Some(profiles.path().join("no-such-browser.exe")),
        ..BrowserOptions::new(profiles.path().to_path_buf())
    });
    let page = browser.page(&[], posts_request);
    let error = page
        .load("https://www.instagram.com/p/X/")
        .await
        .unwrap_err();
    assert!(error.starts_with("Couldn't start the browser"), "{error}");
    // the sign-in window says so too, instead of looking closed
    let error = browser.sign_in(None, &[]).await.unwrap_err();
    assert!(error.starts_with("Couldn't start the browser"), "{error}");
    // the profiles made for them are removed off the runtime's threads, a moment later
    let running = browser.running();
    tokio::time::timeout(Duration::from_secs(20), running.none_left())
        .await
        .expect("still counted as running");
    assert!(std::fs::read_dir(profiles.path()).unwrap().next().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_start_sweep_keeps_a_running_browser_s_profile_and_removes_left_ones() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file(
        "/p/X/",
        html(r#"<script type="application/json">{"still":1}</script>"#),
    );
    // a profiles folder with a space and non-ASCII letters in its path, as under a user's own folder
    let root = rig.profiles.path().join("Ünïcødé ü");
    let browser = CdpBrowser::new(BrowserOptions {
        executable: test_browser(),
        test_site: Some(rig.base.clone()),
        ids: rig.ids,
        profiles: root.clone(),
        headless_sign_in: true,
        start_limit: START_LIMIT,
    });
    // what a killed TurboDL left: a profile with a cookie database, and one whose name only starts like the live one
    let page = browser.page(&[], posts_request);
    page.load(&rig.url("/p/X/")).await.unwrap();
    let (pid, profile) = page.browser_process().unwrap();
    let near = PathBuf::from(format!("{}x", profile.display()));
    for left in [root.join("turbodl-browser-left1"), near.clone()] {
        std::fs::create_dir_all(left.join("Default")).unwrap();
        std::fs::write(left.join("Default").join("Cookies"), b"sessionid").unwrap();
    }
    assert_eq!(sweep_profiles(&root), 2);
    assert!(!root.join("turbodl-browser-left1").exists());
    assert!(!near.exists());
    // the running browser and every file of its profile are untouched (a half-deleted live profile fails here)
    assert!(process_alive(pid.unwrap()));
    assert!(profile.join("DevToolsActivePort").is_file());
    assert!(profile.join("Default").is_dir());
    assert!(page.documents().await.iter().any(|d| d.contains("still")));
    page.close();
    assert!(
        wait_for(Duration::from_secs(20), || std::fs::read_dir(&root)
            .unwrap()
            .next()
            .is_none())
        .await
    );
    std::fs::remove_dir(&root).unwrap();
    rig.assert_clean().await;
}

// ---- the sign-in window, headless against the stand-in's fake sign-in pages

#[tokio::test(flavor = "multi_thread")]
async fn signing_in_resolves_with_the_site_s_cookies_once_a_session_appears() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file(
        "/accounts/login/",
        FileSpec {
            headers: vec![("Set-Cookie".into(), "csrftoken=t1; Path=/; HttpOnly; SameSite=Lax".into())],
            ..html(r#"<form>password</form><script>setTimeout(() => { document.cookie = "sessionid=new1; path=/"; }, 300);</script>"#)
        },
    );
    let cookies = tokio::time::timeout(Duration::from_secs(30), rig.browser.sign_in(None, &[]))
        .await
        .unwrap()
        .unwrap()
        .expect("signed in");
    let session = cookies.iter().find(|c| c.name == "sessionid").unwrap();
    assert_eq!(session.value, "new1");
    assert!(session.host_only);
    assert_eq!(session.domain, "127.0.0.1");
    assert_eq!(session.http_only, Some(false));
    assert_eq!(session.expires, 0.0);
    let csrf = cookies.iter().find(|c| c.name == "csrftoken").unwrap();
    assert_eq!(csrf.http_only, Some(true));
    assert_eq!(csrf.same_site, Some(SameSite::Lax));
    assert_eq!(rig.requests_to("/accounts/login/").len(), 1);
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_page_keeps_the_session_and_is_done_once_the_page_leaves_it() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file(
        "/challenge/abc/",
        html(r#"<p>Confirm it's you</p><script>setTimeout(() => { location.href = "/"; }, 300);</script>"#),
    );
    rig.server.set_file("/", html("home"));
    let kept = cookie("127.0.0.1", "sessionid", "old1");
    let at = rig.url("/challenge/abc/");
    let cookies = tokio::time::timeout(
        Duration::from_secs(30),
        rig.browser.sign_in(Some(&at), std::slice::from_ref(&kept)),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("signed in");
    // the kept session went in with the check page and comes back as it was
    let session = cookies.iter().find(|c| c.name == "sessionid").unwrap();
    assert_eq!(session, &kept);
    let check = rig.requests_to("/challenge/abc/");
    assert!(
        check[0]
            .header("cookie")
            .unwrap_or_default()
            .contains("sessionid=old1")
    );
    assert!(!rig.requests_to("/").is_empty());
    rig.assert_clean().await;
}

/// What the user does to the sign-in window, done from outside over the browser's own DevTools port (read from the
/// profile it runs with): closes the window, or quits the browser.
async fn from_outside(profiles: PathBuf, after: Duration, quit: bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let port_file = loop {
        let found = std::fs::read_dir(&profiles)
            .unwrap()
            .flatten()
            .map(|e| e.path().join("DevToolsActivePort"))
            .find(|f| f.is_file());
        if let Some(found) = found {
            break found;
        }
        assert!(Instant::now() < deadline, "no browser started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    tokio::time::sleep(after).await;
    let (port, path) = devtools_port(&port_file).await;
    let (browser, mut handler) =
        chromiumoxide::Browser::connect(format!("ws://127.0.0.1:{port}{path}"))
            .await
            .unwrap();
    let handling = tokio::spawn(async move { while handler.next().await.is_some() {} });
    if quit {
        let _ = browser
            .execute(chromiumoxide::cdp::browser_protocol::browser::CloseParams::default())
            .await;
    } else {
        let targets = browser
            .execute(chromiumoxide::cdp::browser_protocol::target::GetTargetsParams::default())
            .await
            .unwrap();
        for t in targets
            .result
            .target_infos
            .iter()
            .filter(|t| t.r#type == "page")
        {
            let _ = browser
                .execute(
                    chromiumoxide::cdp::browser_protocol::target::CloseTargetParams::new(
                        t.target_id.clone(),
                    ),
                )
                .await;
        }
    }
    handling.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_session_on_the_sign_in_page_is_not_a_sign_in() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    // the session is there but the page stays on the sign-in page, then the window closes
    rig.server.set_file("/accounts/login/", html("password"));
    let kept = cookie("127.0.0.1", "sessionid", "old1");
    let closing = tokio::spawn(from_outside(
        rig.profiles.path().to_path_buf(),
        Duration::from_millis(1500),
        false,
    ));
    let started = Instant::now();
    let signed_in =
        tokio::time::timeout(Duration::from_secs(30), rig.browser.sign_in(None, &[kept])).await;
    assert_eq!(signed_in, Ok(Ok(None)));
    assert!(started.elapsed() >= Duration::from_millis(1500));
    closing.await.unwrap();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kept_session_is_no_sign_in_before_the_check_page_shows() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    // a check page that takes a while to come: the window shows nothing of Instagram's meanwhile
    rig.server.set_file(
        "/challenge/slow/",
        FileSpec {
            delay: Some(Duration::from_millis(1500)),
            ..html("<p>Confirm it's you</p>")
        },
    );
    let kept = cookie("127.0.0.1", "sessionid", "old1");
    let at = rig.url("/challenge/slow/");
    let closing = tokio::spawn(from_outside(
        rig.profiles.path().to_path_buf(),
        Duration::from_millis(2500),
        false,
    ));
    let signed_in = tokio::time::timeout(
        Duration::from_secs(30),
        rig.browser.sign_in(Some(&at), &[kept]),
    )
    .await;
    assert_eq!(signed_in, Ok(Ok(None)));
    closing.await.unwrap();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_window_is_a_cancel() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file("/accounts/login/", html("password"));
    let closing = tokio::spawn(from_outside(
        rig.profiles.path().to_path_buf(),
        Duration::from_millis(300),
        false,
    ));
    let signed_in =
        tokio::time::timeout(Duration::from_secs(30), rig.browser.sign_in(None, &[])).await;
    assert_eq!(signed_in, Ok(Ok(None)));
    closing.await.unwrap();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_the_browser_is_a_cancel() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server.set_file("/accounts/login/", html("password"));
    let quitting = tokio::spawn(from_outside(
        rig.profiles.path().to_path_buf(),
        Duration::from_millis(300),
        true,
    ));
    let signed_in =
        tokio::time::timeout(Duration::from_secs(30), rig.browser.sign_in(None, &[])).await;
    assert_eq!(signed_in, Ok(Ok(None)));
    quitting.await.unwrap();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_sign_in_leaves_nothing_behind() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    rig.server
        .set_file("/accounts/login/", html("waiting for a password"));
    // dropped while the browser starts, while it loads, and while it waits for a password
    for wait in [30, 400, 3000] {
        let waited =
            tokio::time::timeout(Duration::from_millis(wait), rig.browser.sign_in(None, &[])).await;
        assert!(waited.is_err());
    }
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn visible_the_sign_in_window_opens_and_closes() {
    if std::env::var("TURBODL_VISIBLE").as_deref() != Ok("1") {
        eprintln!("skipped: set TURBODL_VISIBLE=1 to open the sign-in window on screen");
        return;
    }
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    let browser = CdpBrowser::new(BrowserOptions {
        executable: test_browser(),
        test_site: Some(rig.base.clone()),
        ..BrowserOptions::new(rig.profiles.path().to_path_buf())
    });
    rig.server.set_file(
        "/accounts/login/",
        html(r#"<h1>Sign in</h1><script>fetch("/report?webdriver=" + navigator.webdriver); setTimeout(() => { document.cookie = "sessionid=v1; path=/"; }, 3000);</script>"#),
    );
    let cookies = tokio::time::timeout(Duration::from_secs(30), browser.sign_in(None, &[]))
        .await
        .unwrap()
        .unwrap()
        .expect("signed in");
    assert!(cookies.iter().any(|c| c.value == "v1"));
    assert_eq!(rig.requests_to("/report")[0].url, "/report?webdriver=false");
    rig.server
        .set_file("/accounts/login/", html("<h1>Close me</h1>"));
    let closing = tokio::spawn(from_outside(
        rig.profiles.path().to_path_buf(),
        Duration::from_secs(2),
        false,
    ));
    let signed_in = tokio::time::timeout(Duration::from_secs(30), browser.sign_in(None, &[])).await;
    assert_eq!(signed_in, Ok(Ok(None)));
    closing.await.unwrap();
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sign_in_page_may_show_frames_from_elsewhere() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    let outside = TestServer::start().await;
    outside.set_file("/captcha/", html("captcha"));
    let captcha = outside.url("/captcha/").replace("127.0.0.1", "localhost");
    rig.server.set_file(
        "/accounts/login/",
        html(&format!(
            r#"<iframe src="{captcha}"></iframe><script>setTimeout(() => {{ document.cookie = "sessionid=n3; path=/"; }}, 1500);</script>"#
        )),
    );
    let cookies = tokio::time::timeout(Duration::from_secs(30), rig.browser.sign_in(None, &[]))
        .await
        .unwrap()
        .unwrap()
        .expect("signed in");
    assert!(cookies.iter().any(|c| c.value == "n3"));
    assert_eq!(
        outside
            .requests()
            .iter()
            .filter(|r| r.path == "/captcha/")
            .count(),
        1
    );
    outside.close().await;
    rig.assert_clean().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sign_in_page_stays_on_the_site() {
    if !browser_found() {
        return;
    }
    let rig = rig().await;
    let outside = TestServer::start().await;
    outside.set_file("/elsewhere/", html("elsewhere"));
    let away = outside.url("/elsewhere/").replace("127.0.0.1", "localhost");
    rig.server.set_file(
        "/accounts/login/",
        html(&format!(
            r#"<script>setTimeout(() => {{ location.href = "{away}"; }}, 100); setTimeout(() => {{ document.cookie = "sessionid=n2; path=/"; }}, 1000);</script>"#
        )),
    );
    let cookies = tokio::time::timeout(
        Duration::from_secs(30),
        rig.browser.sign_in(Some(&away), &[]),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("signed in");
    assert!(cookies.iter().any(|c| c.value == "n2"));
    assert!(outside.requests().is_empty());
    outside.close().await;
    rig.assert_clean().await;
}

// ---- live, signed out, behind TURBODL_LIVE=1

#[tokio::test(flavor = "multi_thread")]
async fn live_a_public_profile_loads_signed_out_and_its_posts_are_read() {
    if std::env::var("TURBODL_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: set TURBODL_LIVE=1 to load a public Instagram profile signed out");
        return;
    }
    if !browser_found() {
        return;
    }
    let profiles = tempfile::tempdir().unwrap();
    let ids: &'static OperationIds = Box::leak(Box::new(OperationIds::new()));
    let browser = CdpBrowser::new(BrowserOptions {
        executable: test_browser(),
        ids,
        ..BrowserOptions::new(profiles.path().to_path_buf())
    });
    let username = "instagram";
    let page = browser.page(&[], posts_request);
    page.load(&format!("https://www.instagram.com/{username}/"))
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut profile = None;
    while profile.is_none() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        profile =
            turbodl_core::instagram::profile::signed_out_profile(&page.documents().await, username);
    }
    eprintln!("final url: {}", page.final_url());
    let profile = profile.expect("the signed-out profile");
    eprintln!(
        "profile {} ({} posts listed), {} posts read, next: {}, posts query id known: {}",
        profile.profile.username,
        profile
            .profile
            .post_count
            .map_or("?".into(), |c| c.to_string()),
        profile.posts.len(),
        profile.has_next,
        ids.get(SIGNED_OUT_POSTS_QUERY).is_some()
    );
    assert!(!profile.posts.is_empty());
    if let (true, Some(cursor)) = (profile.has_next, profile.cursor.clone()) {
        let variables = object([
            ("after", string(&cursor)),
            ("first", turbodl_core::instagram::json::Json::Number(12.0)),
            ("username", string(username)),
            (
                "__relay_internal__pv__PolarisSEOIsCrawlerrelayprovider",
                turbodl_core::instagram::json::Json::Bool(false),
            ),
        ]);
        if ids.get(SIGNED_OUT_POSTS_QUERY).is_none() {
            page.rescan_scripts().await;
        }
        let next = page
            .signed_out_query(SIGNED_OUT_POSTS_QUERY, &variables, None)
            .await;
        match &next {
            Ok(Some(answer)) => {
                let posts = turbodl_core::instagram::profile::signed_out_posts_answer(
                    &answer.text,
                    answer.status,
                );
                eprintln!(
                    "next page: status {}, {:?} posts",
                    answer.status,
                    posts.map(|p| p.posts.len())
                );
            }
            other => eprintln!("next page: {other:?}"),
        }
    }
    page.close();
    assert!(std::fs::read_dir(profiles.path()).unwrap().next().is_none());
}
