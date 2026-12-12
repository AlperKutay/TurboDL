//! An Instagram page in a headless Chrome or Edge (TS `ElectronInstagramPage`): its JSON answers are read over the
//! DevTools protocol, so nothing is injected into the page. Without a session, while a signed-out query's id is
//! unknown, the scripts it loads from Instagram's CDN are read too, only for the ids.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::emulation::{UserAgentBrandVersion, UserAgentMetadata};
use chromiumoxide::cdp::browser_protocol::fetch::{
    self, ContinueRequestParams, EventRequestPaused, FailRequestParams, RequestPattern,
    RequestStage,
};
use chromiumoxide::cdp::browser_protocol::network::{
    ErrorReason, EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent,
    EventResponseReceived, GetRequestPostDataParams, GetResponseBodyParams, Headers, ResourceType,
    SetCookiesParams, SetUserAgentOverrideParams,
};
use chromiumoxide::cdp::browser_protocol::page::{
    EventFrameNavigated, EventFrameStoppedLoading, EventLoadEventFired,
    EventNavigatedWithinDocument, NavigateParams,
};
use chromiumoxide::cdp::browser_protocol::target::{
    CloseTargetParams, EventTargetCreated, GetTargetsParams, TargetInfo,
};
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use futures_util::StreamExt;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::agent::chrome_agent;
use turbodl_core::instagram::driver::{
    Answer, CANCELLED, PageDriver, PagingMatcher, ProfileDriver, TaggedDriver,
};
use turbodl_core::instagram::js_json::stringify;
use turbodl_core::instagram::json::Json;
use turbodl_core::instagram::partition::is_instagram_script_host;
use turbodl_core::instagram::posts_request::{
    Headers as RequestHeaders, PagingRequest, SentRequest, resend_script,
};
use turbodl_core::instagram::profile::page_lsd;
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind};
use turbodl_core::instagram::signed_out::{
    NO_ANSWER, NO_LSD, OperationIds, SignedOutQuery, signed_out_query_script,
};
use turbodl_core::model::BrowserCookie;
use url::Url;

use super::cookies::{cookie_param, session_value};
use super::launch::{Chrome, Launch, launch};
use super::{Shared, Site};

const MAX_DOCUMENT: usize = 4 * 1024 * 1024;
const MAX_PAGE: usize = 32 * 1024 * 1024;
/// How long a re-sent posts request (or a signed-out query) may take.
const RESEND_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a look into the page (its lsd, the scripts it lists, its documents) may take.
const LOOK_TIMEOUT: Duration = Duration::from_secs(3);
/// How long fetching the page's scripts again may take, all of them.
const RESCAN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a scroll may take.
const SCROLL_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a load waits for the page's load event.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// The hidden page's window (TS `BrowserWindow` 1280x900).
const WINDOW: (u32, u32) = (1280, 900);

const EMBEDDED: &str = r#"Array.from(document.querySelectorAll('script[type="application/json"]')).map((s) => s.textContent || "")"#;
const SCROLL: &str = "window.scrollTo(0, document.body.scrollHeight); true";
const LSD_SCRIPTS: &str = r#"Array.from(document.scripts, (s) => s.textContent || "").filter((t) => t.includes('"LSD"')).join("\n")"#;
const RESOURCES: &str = r#"performance.getEntriesByType("resource").map((e) => e.name)"#;

/// A request kept because it may be the page's own paging request.
struct Sent {
    request: SentRequest,
    has_post_data: bool,
}

/// What the page received, as the network events tell it.
#[derive(Default)]
struct Capture {
    answers: Vec<String>,
    /// the answers among them that came from the usertags address (a tagged page's REST feed)
    usertags: Vec<String>,
    /// JSON and script answers from Instagram on their way
    waiting: HashSet<String>,
    /// scripts from Instagram's CDN on their way, to scan for the signed-out queries' ids; never kept
    scripts: HashSet<String>,
    /// graphql POSTs and usertags GETs to Instagram in flight, one of which may be the page's own paging request
    sent: HashMap<String, Sent>,
    /// requests whose response has been seen and that haven't finished yet
    responded: HashSet<String>,
    /// requests that finished before their response was seen (the events come on separate streams)
    early: HashSet<String>,
    request: Option<PagingRequest>,
    stopped: bool,
    bytes: usize,
}

/// The running browser and its page.
struct Live {
    page: Page,
    tasks: Vec<JoinHandle<()>>,
    // dropped last: kills the browser and removes its profile
    chrome: Chrome,
}

impl Drop for Live {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

struct Inner {
    capture: Mutex<Capture>,
    url: Arc<Mutex<String>>,
    live: Mutex<Option<Live>>,
    closed: AtomicBool,
    /// the page's lsd token, once a signed-out query needed it
    lsd: Mutex<Option<String>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the event handlers need to know of the page.
#[derive(Clone)]
struct Ctx {
    inner: Arc<Inner>,
    site: Site,
    ids: &'static OperationIds,
    signed_out: bool,
    paging: PagingMatcher,
}

/// An Instagram page in a headless browser of its own, with a fresh profile; the kept cookies go in before it loads.
pub struct CdpPage {
    shared: Arc<Shared>,
    cookies: Vec<BrowserCookie>,
    ctx: Ctx,
}

impl CdpPage {
    pub(crate) fn new(
        shared: Arc<Shared>,
        cookies: Vec<BrowserCookie>,
        paging: PagingMatcher,
    ) -> Self {
        let ctx = Ctx {
            inner: Arc::new(Inner {
                capture: Mutex::new(Capture::default()),
                url: Arc::new(Mutex::new("about:blank".into())),
                live: Mutex::new(None),
                closed: AtomicBool::new(false),
                lsd: Mutex::new(None),
            }),
            site: shared.site.clone(),
            ids: shared.ids,
            // loaded without a session: only such a page reads scripts for query ids
            signed_out: session_value(&cookies).is_none(),
            paging,
        };
        Self {
            shared,
            cookies,
            ctx,
        }
    }

    fn inner(&self) -> &Inner {
        &self.ctx.inner
    }

    fn page(&self) -> Option<Page> {
        lock(&self.inner().live).as_ref().map(|l| l.page.clone())
    }

    /// `close`, with the blocking part (killing the browser, waiting for it, removing its profile: up to 15 s in the
    /// worst case) on a blocking thread; done once it is all done. The trait's `close` blocks the calling thread for
    /// that time: neither is ever called on the UI thread.
    pub async fn close_async(&self) {
        self.inner().closed.store(true, Ordering::SeqCst);
        let live = lock(&self.inner().live).take();
        if let Some(live) = live {
            let _ = tokio::task::spawn_blocking(move || drop(live)).await;
        }
    }

    /// The browser's process id and its temporary profile, while it runs (for tests).
    pub fn browser_process(&self) -> Option<(Option<u32>, PathBuf)> {
        lock(&self.inner().live)
            .as_ref()
            .map(|l| (l.chrome.pid(), l.chrome.profile().to_path_buf()))
    }

    async fn open(&self, url: &str) -> Result<(), String> {
        // passed on as it is: the profile service tells "no browser installed" (`NO_BROWSER`, which ends a backup, a
        // list or picks) from every other failure to open (a page that showed nothing) by this exact text
        let executable = self.shared.executable()?;
        // every early way out below drops the browser (kill, wait, remove its profile: up to 15 s) off this thread
        let chrome = OffThread::new(
            launch(&Launch {
                executable: &executable,
                headless: true,
                window: WINDOW,
                app: None,
                cache: false,
                profiles: &self.shared.profiles,
            })
            .await?,
        );
        // closed while the browser started: no page is made at all
        if self.inner().closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let failed = |e: chromiumoxide::error::CdpError| format!("Couldn't open the page: {e}");
        let page = chrome
            .browser
            .new_page("about:blank")
            .await
            .map_err(failed)?;
        let version = chrome.browser.version().await.map_err(failed)?;
        let agent = agent_override(&version.product, &version.user_agent);
        *lock(&self.shared.user_agent) = Some(agent.user_agent.clone());
        page.execute(agent).await.map_err(failed)?;
        let mut tasks = vec![
            tokio::spawn(guard(
                page.clone(),
                self.ctx.site.clone(),
                true,
                page.event_listener::<EventRequestPaused>()
                    .await
                    .map_err(failed)?,
            )),
            tokio::spawn(follow_url(
                self.inner().url.clone(),
                page.event_listener::<EventFrameNavigated>()
                    .await
                    .map_err(failed)?,
                page.event_listener::<EventNavigatedWithinDocument>()
                    .await
                    .map_err(failed)?,
            )),
            tokio::spawn(close_popups(
                page.clone(),
                chrome
                    .browser
                    .event_listener::<EventTargetCreated>()
                    .await
                    .map_err(failed)?,
            )),
        ];
        tasks.push(tokio::spawn(watch_network(
            page.clone(),
            self.ctx.clone(),
            NetworkEvents {
                sent: page
                    .event_listener::<EventRequestWillBeSent>()
                    .await
                    .map_err(failed)?,
                responses: page
                    .event_listener::<EventResponseReceived>()
                    .await
                    .map_err(failed)?,
                finished: page
                    .event_listener::<EventLoadingFinished>()
                    .await
                    .map_err(failed)?,
                failed: page
                    .event_listener::<EventLoadingFailed>()
                    .await
                    .map_err(failed)?,
            },
        )));
        let mut loaded = page
            .event_listener::<EventLoadEventFired>()
            .await
            .map_err(failed)?;
        let mut stopped = page
            .event_listener::<EventFrameStoppedLoading>()
            .await
            .map_err(failed)?;
        enable_guard(&page).await.map_err(failed)?;
        apply_cookies(&page, &self.cookies, &self.ctx.site).await;
        {
            let mut live = lock(&self.inner().live);
            if self.inner().closed.load(Ordering::SeqCst) {
                return Ok(());
            }
            *live = Some(Live {
                page: page.clone(),
                tasks,
                chrome: chrome.take(),
            });
        }
        // a redirect (to the sign-in page, say) or a blocked address fails the first navigation; the page that
        // follows is what counts
        let main = page.target_id().as_ref().to_string();
        let stopped = async {
            while let Some(e) = stopped.next().await {
                if AsRef::<str>::as_ref(&e.frame_id) == main {
                    return;
                }
            }
            std::future::pending().await
        };
        let navigate = page.execute(NavigateParams::new(url));
        // loaded, or stopped (a page that tried to leave the site may never fire its load event, and the browser
        // may never answer the navigation), or failed at once
        let _ = tokio::time::timeout(LOAD_TIMEOUT, async {
            tokio::pin!(navigate, stopped);
            let mut navigating = true;
            loop {
                tokio::select! {
                    navigated = &mut navigate, if navigating => {
                        navigating = false;
                        if !navigated.is_ok_and(|n| n.result.error_text.is_none()) {
                            return;
                        }
                    }
                    _ = loaded.next() => return,
                    () = &mut stopped => return,
                }
            }
        })
        .await;
        Ok(())
    }

    async fn read_lsd(&self, page: &Page) -> Option<String> {
        let found = evaluate(page, LSD_SCRIPTS, LOOK_TIMEOUT).await?;
        page_lsd(found.as_str()?)
    }
}

impl Drop for CdpPage {
    /// Never blocks a runtime's thread: inside a runtime the teardown (kill, wait, remove the profile) goes to a
    /// blocking thread; outside one it runs here. Code that needs it done calls `close`/`close_async` first.
    fn drop(&mut self) {
        self.inner().closed.store(true, Ordering::SeqCst);
        let live = lock(&self.inner().live).take();
        if let Some(live) = live {
            drop(OffThread::new(live));
        }
    }
}

/// Holds what is slow to drop (a browser to kill and wait for, its profile to remove) and drops it on a blocking
/// thread when a runtime is around, never on a runtime's worker; outside a runtime it drops where it is. `take`
/// hands it back to be kept.
struct OffThread<T: Send + 'static>(Option<T>);

impl<T: Send + 'static> OffThread<T> {
    fn new(value: T) -> Self {
        Self(Some(value))
    }

    fn take(mut self) -> T {
        self.0.take().expect("taken once")
    }
}

impl<T: Send + 'static> std::ops::Deref for OffThread<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect("not taken")
    }
}

impl<T: Send + 'static> Drop for OffThread<T> {
    fn drop(&mut self) {
        let Some(value) = self.0.take() else { return };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(move || drop(value));
            }
            Err(_) => drop(value),
        }
    }
}

/// The browser's user agent without what marks it as headless (or as an app).
pub(crate) fn headless_free(agent: &str) -> String {
    chrome_agent(&agent.replace("HeadlessChrome", "Chrome"))
}

/// The page's user agent and client hints as the same browser with a window gives them: the agent without
/// "HeadlessChrome", and brands (`navigator.userAgentData`, `Sec-CH-UA`) built from the browser's product
/// (`Chrome/<full version>` or `Edg/<full version>`). Without the hints an override leaves the brands empty.
pub(crate) fn agent_override(product: &str, agent: &str) -> SetUserAgentOverrideParams {
    let (name, full) = product.split_once('/').unwrap_or(("Chrome", "0.0.0.0"));
    let major = full.split('.').next().unwrap_or("0");
    let edge = name.contains("Edg");
    let brand = if edge {
        "Microsoft Edge"
    } else {
        "Google Chrome"
    };
    // Edge's product is its own version; Chromium's full version isn't told
    let chromium = if edge {
        format!("{major}.0.0.0")
    } else {
        full.to_string()
    };
    let brands = |chromium: &str, own: &str, grease: &str| {
        vec![
            UserAgentBrandVersion::new("Chromium", chromium),
            UserAgentBrandVersion::new(brand, own),
            // a fixed GREASE brand (Chrome picks one per version; any well-formed one is accepted)
            UserAgentBrandVersion::new("Not_A Brand", grease),
        ]
    };
    // a fixed platform version per system (the real one isn't read): Windows 10's, a recent macOS
    let (platform, platform_version) = if cfg!(windows) {
        ("Windows", "10.0.0")
    } else if cfg!(target_os = "macos") {
        ("macOS", "14.0.0")
    } else {
        ("Linux", "")
    };
    let architecture = if cfg!(target_arch = "aarch64") {
        "arm"
    } else {
        "x86"
    };
    let metadata = UserAgentMetadata {
        brands: Some(brands(major, major, "24")),
        full_version_list: Some(brands(&chromium, full, "24.0.0.0")),
        platform: platform.into(),
        platform_version: platform_version.into(),
        architecture: architecture.into(),
        model: String::new(),
        mobile: false,
        bitness: Some("64".into()),
        wow64: Some(false),
        form_factors: Some(vec!["Desktop".into()]),
    };
    let mut params = SetUserAgentOverrideParams::new(headless_free(agent));
    params.user_agent_metadata = Some(metadata);
    params
}

/// The user agent of a short-lived headless browser.
pub(crate) async fn browser_agent(shared: &Shared) -> Result<String, String> {
    let executable = shared.executable()?;
    let chrome = launch(&Launch {
        executable: &executable,
        headless: true,
        window: WINDOW,
        app: None,
        cache: false,
        profiles: &shared.profiles,
    })
    .await?;
    let version = chrome
        .browser
        .version()
        .await
        .map_err(|e| format!("Couldn't ask the browser: {e}"))?;
    let agent = headless_free(&version.user_agent);
    *lock(&shared.user_agent) = Some(agent.clone());
    Ok(agent)
}

/// `expression` evaluated in the page, promises awaited; `None` when it threw, failed or took longer than `wait`.
pub(crate) async fn evaluate(
    page: &Page,
    expression: &str,
    wait: Duration,
) -> Option<serde_json::Value> {
    let params = EvaluateParams::builder()
        .expression(expression)
        .await_promise(true)
        .return_by_value(true)
        .build()
        .ok()?;
    let answer = tokio::time::timeout(wait, page.execute(params))
        .await
        .ok()?
        .ok()?;
    if answer.result.exception_details.is_some() {
        return None;
    }
    answer.result.result.value.clone()
}

/// `{ status, text }` from a page-side fetch.
fn answer_of(value: Option<serde_json::Value>) -> Option<Answer> {
    let value = value?;
    let status = value.get("status")?.as_f64()?;
    let text = value.get("text")?.as_str()?;
    Some(Answer {
        status: status as u16,
        text: text.to_string(),
    })
}

/// Pages and frames are paused before they load, to keep them on Instagram (and the stand-in).
pub(crate) async fn enable_guard(page: &Page) -> chromiumoxide::Result<()> {
    let pattern = RequestPattern {
        url_pattern: Some("*".into()),
        resource_type: Some(ResourceType::Document),
        request_stage: Some(RequestStage::Request),
    };
    page.execute(fetch::EnableParams::builder().pattern(pattern).build())
        .await
        .map(|_| ())
}

/// Lets each paused page or frame through, or fails it when it leaves Instagram (redirects included).
/// `frames`: subframes are kept on Instagram too (the sign-in window may show frames from elsewhere, Instagram's
/// captcha). The page itself is stopped as if never asked to go (no error page; it stays where it was); a frame
/// gets the browser's blocked page, so the page around it still finishes loading.
pub(crate) async fn guard(
    page: Page,
    site: Site,
    frames: bool,
    mut paused: chromiumoxide::listeners::EventStream<EventRequestPaused>,
) {
    // a page's main frame has the page's id
    let main = page.target_id().as_ref().to_string();
    while let Some(event) = paused.next().await {
        let is_main = AsRef::<str>::as_ref(&event.frame_id) == main;
        if (is_main || frames) && !site.allowed(&event.request.url) {
            let reason = if is_main {
                ErrorReason::Aborted
            } else {
                ErrorReason::BlockedByClient
            };
            let _ = page
                .execute(FailRequestParams::new(event.request_id.clone(), reason))
                .await;
        } else {
            let _ = page
                .execute(ContinueRequestParams::new(event.request_id.clone()))
                .await;
        }
    }
}

/// Keeps the main frame's address (TS `webContents.getURL()`), also when the page changes it without loading.
pub(crate) async fn follow_url(
    url: Arc<Mutex<String>>,
    mut navigated: chromiumoxide::listeners::EventStream<EventFrameNavigated>,
    mut within: chromiumoxide::listeners::EventStream<EventNavigatedWithinDocument>,
) {
    let mut main: Option<String> = None;
    loop {
        tokio::select! {
            Some(e) = navigated.next() => {
                if e.frame.parent_id.is_none() {
                    main = Some(e.frame.id.as_ref().to_string());
                    let fragment = e.frame.url_fragment.clone().unwrap_or_default();
                    *lock(&url) = format!("{}{fragment}", e.frame.url);
                }
            }
            Some(e) = within.next() => {
                if main.as_deref() == Some(e.frame_id.as_ref()) {
                    *lock(&url) = e.url.clone();
                }
            }
            else => break,
        }
    }
}

/// No popups (TS `setWindowOpenHandler` deny): each browser has one page, so every other page in it is closed,
/// those there already (the browser's first tab) and those that come (opened with an opener or without one).
pub(crate) async fn close_popups(
    page: Page,
    mut created: chromiumoxide::listeners::EventStream<EventTargetCreated>,
) {
    let others = |infos: Vec<TargetInfo>| {
        infos
            .into_iter()
            .filter(|t| t.r#type == "page" && &t.target_id != page.target_id())
            .map(|t| t.target_id)
            .collect::<Vec<_>>()
    };
    let there = page
        .execute(GetTargetsParams::default())
        .await
        .map(|t| others(t.result.target_infos.clone()))
        .unwrap_or_default();
    for id in there {
        let _ = page.execute(CloseTargetParams::new(id)).await;
    }
    while let Some(e) = created.next().await {
        for id in others(vec![e.target_info.clone()]) {
            let _ = page.execute(CloseTargetParams::new(id)).await;
        }
    }
}

/// Puts kept cookies into the browser before a page loads; one bad cookie doesn't keep the others out.
pub(crate) async fn apply_cookies(page: &Page, cookies: &[BrowserCookie], site: &Site) {
    for c in cookies {
        let _ = page
            .execute(SetCookiesParams::new(vec![cookie_param(c, site)]))
            .await;
    }
}

struct NetworkEvents {
    sent: chromiumoxide::listeners::EventStream<EventRequestWillBeSent>,
    responses: chromiumoxide::listeners::EventStream<EventResponseReceived>,
    finished: chromiumoxide::listeners::EventStream<EventLoadingFinished>,
    failed: chromiumoxide::listeners::EventStream<EventLoadingFailed>,
}

/// Follows the page's requests: the earlier kind of event first, as the browser sent them.
async fn watch_network(page: Page, ctx: Ctx, mut events: NetworkEvents) {
    loop {
        tokio::select! {
            biased;
            Some(e) = events.sent.next() => on_sent(&ctx, &e),
            Some(e) = events.responses.next() => on_response(&page, &ctx, &e),
            Some(e) = events.finished.next() => on_finished(&page, &ctx, e.request_id.as_ref()),
            Some(e) = events.failed.next() => {
                let id: &str = e.request_id.as_ref();
                let mut c = lock(&ctx.inner.capture);
                c.waiting.remove(id);
                c.scripts.remove(id);
                c.sent.remove(id);
                c.responded.remove(id);
                c.early.remove(id);
            }
            else => break,
        }
    }
}

fn header_map(headers: &Headers) -> RequestHeaders {
    headers
        .inner()
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn decode(body: &str, base64_encoded: bool) -> String {
    if !base64_encoded {
        return body.to_string();
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(body)
        .unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn on_sent(ctx: &Ctx, e: &EventRequestWillBeSent) {
    let r = &e.request;
    // only Instagram's own addresses: a request kept here is sent again, the REST one to the very address it went to
    let pages = (r.method == "POST" && r.url.contains("graphql"))
        || (r.method == "GET" && r.url.contains("/api/v1/usertags/"));
    if !pages || !ctx.site.allowed(&r.url) {
        return;
    }
    let body = r.post_data_entries.as_ref().map(|entries| {
        entries
            .iter()
            .filter_map(|p| p.bytes.as_ref())
            .map(|b| decode(b.as_ref(), true))
            .collect::<String>()
    });
    let sent = Sent {
        request: SentRequest {
            url: r.url.clone(),
            method: r.method.clone(),
            headers: header_map(&r.headers),
            body: body.filter(|b| !b.is_empty()),
        },
        has_post_data: r.has_post_data == Some(true),
    };
    lock(&ctx.inner.capture)
        .sent
        .insert(e.request_id.as_ref().to_string(), sent);
}

fn on_response(page: &Page, ctx: &Ctx, e: &EventResponseReceived) {
    let id: &str = e.request_id.as_ref();
    let mime = e.response.mime_type.to_lowercase();
    let early = {
        let mut c = lock(&ctx.inner.capture);
        if ctx.site.allowed(&e.response.url)
            && (mime.contains("json") || mime.contains("javascript"))
        {
            c.waiting.insert(id.to_string());
        } else if ctx.signed_out && ctx.ids.wants(&e.response.url, &mime) {
            c.scripts.insert(id.to_string());
        }
        c.responded.insert(id.to_string());
        c.early.remove(id)
    };
    if early {
        on_finished(page, ctx, id);
    }
}

fn on_finished(page: &Page, ctx: &Ctx, id: &str) {
    let mut c = lock(&ctx.inner.capture);
    if !c.responded.remove(id) {
        c.early.insert(id.to_string());
        return;
    }
    if c.scripts.remove(id) {
        tokio::spawn(scan(page.clone(), ctx.ids, id.to_string()));
    } else if c.waiting.remove(id) {
        tokio::spawn(keep(page.clone(), ctx.clone(), id.to_string()));
    } else {
        c.sent.remove(id);
    }
}

async fn response_body(page: &Page, id: &str) -> Option<String> {
    let body = page
        .execute(GetResponseBodyParams::new(id.to_string()))
        .await
        .ok()?;
    Some(decode(&body.body, body.base64_encoded))
}

/// A GET of the usertags address (`/api/v1/usertags/<id>/feed/`): its answer is the tagged posts' REST feed.
fn is_usertags(sent: &SentRequest) -> bool {
    sent.method.eq_ignore_ascii_case("GET")
        && Url::parse(&sent.url).is_ok_and(|u| u.path().contains("/api/v1/usertags/"))
}

/// An answer from Instagram: kept while the first load is read, and looked at for the page's own paging request.
async fn keep(page: Page, ctx: Ctx, id: String) {
    let sent = lock(&ctx.inner.capture).sent.remove(&id);
    {
        let c = lock(&ctx.inner.capture);
        // after the first load only a kept request is still worth reading, while the paging request isn't known yet
        if c.stopped && (sent.is_none() || c.request.is_some()) {
            return;
        }
    }
    // the answer is gone (the page moved on)
    let Some(text) = response_body(&page, &id).await else {
        return;
    };
    // Instagram's own pages may send scripts too
    if ctx.signed_out && ctx.ids.missing() {
        ctx.ids.note(&text);
    }
    if let Some(sent) = &sent {
        let known = lock(&ctx.inner.capture).request.is_some();
        if !known {
            let mut request = sent.request.clone();
            if request.body.is_none() && sent.has_post_data {
                request.body = page
                    .execute(GetRequestPostDataParams::new(id.clone()))
                    .await
                    .ok()
                    .map(|r| r.post_data.clone());
            }
            if let Some(found) = (ctx.paging)(&request, &text) {
                lock(&ctx.inner.capture).request.get_or_insert(found);
            }
        }
    }
    let length = js_length(&text);
    let mut c = lock(&ctx.inner.capture);
    if c.stopped || length > MAX_DOCUMENT || c.bytes + length > MAX_PAGE {
        return;
    }
    c.bytes += length;
    if sent.as_ref().is_some_and(|s| is_usertags(&s.request)) {
        c.usertags.push(text.clone());
    }
    c.answers.push(text);
}

/// A text's length as JavaScript counts it (UTF-16 units), which the page's size limits are in (TS parity).
fn js_length(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.encode_utf16().count()
    }
}

/// A script from Instagram's CDN, read only for the signed-out queries' ids: whatever its size, and never kept.
async fn scan(page: Page, ids: &'static OperationIds, id: String) {
    // the ids may have come in another script while this one loaded
    if !ids.missing() {
        return;
    }
    if let Some(script) = response_body(&page, &id).await {
        ids.note(&script);
    }
}

/// A script the page loaded from Instagram's CDN (or the stand-in), worth fetching again for query ids.
fn script_address(site: &Site, address: &str) -> bool {
    (is_instagram_script_host(address) || site.allowed(address))
        && Url::parse(address).is_ok_and(|u| u.path().ends_with(".js"))
}

#[async_trait]
impl PageDriver for CdpPage {
    async fn load(&self, url: &str) -> Result<(), String> {
        if self.inner().closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        // its error unchanged: `NO_BROWSER` must reach the finder word for word (see `open`)
        self.open(url).await
    }

    async fn documents(&self) -> Vec<String> {
        let embedded = match self.page() {
            // the page is between loads, or gone
            Some(page) => match evaluate(&page, EMBEDDED, LOOK_TIMEOUT).await {
                Some(serde_json::Value::Array(found)) => found
                    .into_iter()
                    .filter_map(|t| match t {
                        serde_json::Value::String(t)
                            if !t.is_empty() && js_length(&t) <= MAX_DOCUMENT =>
                        {
                            Some(t)
                        }
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            },
            None => Vec::new(),
        };
        // in the order the page got them: what it came with, then what it fetched
        let answers = lock(&self.inner().capture).answers.clone();
        embedded.into_iter().chain(answers).collect()
    }

    fn final_url(&self) -> String {
        if self.page().is_none() {
            return "about:blank".into();
        }
        lock(&self.inner().url).clone()
    }

    async fn scroll_to_end(&self) {
        if let Some(page) = self.page() {
            evaluate(&page, SCROLL, SCROLL_TIMEOUT).await;
        }
    }

    /// Blocks while the browser is killed and its profile removed (see `close_async`).
    fn close(&self) {
        self.inner().closed.store(true, Ordering::SeqCst);
        let live = lock(&self.inner().live).take();
        drop(live);
    }
}

#[async_trait]
impl TaggedDriver for CdpPage {
    async fn resend(&self, cursor: &str) -> Result<Option<Answer>, SavedError> {
        let request = lock(&self.inner().capture).request.clone();
        let (Some(request), Some(page)) = (request, self.page()) else {
            return Ok(None);
        };
        let bad = || SavedError::new(SavedErrorKind::BadAnswer);
        let script = resend_script(&request, cursor).ok_or_else(bad)?;
        answer_of(evaluate(&page, &script, RESEND_TIMEOUT).await)
            .map(Some)
            .ok_or_else(bad)
    }

    fn stop_collecting(&self) {
        let mut c = lock(&self.inner().capture);
        c.stopped = true;
        c.answers.clear();
        c.usertags.clear();
        c.bytes = 0;
    }

    fn usertags_answers(&self) -> Vec<String> {
        lock(&self.inner().capture).usertags.clone()
    }
}

#[async_trait]
impl ProfileDriver for CdpPage {
    async fn signed_out_query(
        &self,
        name: &str,
        variables: &Json,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Answer>, String> {
        // read before anything is awaited: the feed forgets this very id if Instagram calls it stale
        let Some(doc_id) = self.ctx.ids.get(name) else {
            return Ok(None);
        };
        let Some(page) = self.page() else {
            return Err(NO_ANSWER.into());
        };
        let known = lock(&self.inner().lsd).clone();
        let lsd = match known {
            Some(lsd) => lsd,
            None => {
                let found = self
                    .read_lsd(&page)
                    .await
                    .ok_or_else(|| NO_LSD.to_string())?;
                lock(&self.inner().lsd).get_or_insert(found).clone()
            }
        };
        let script = signed_out_query_script(&SignedOutQuery {
            doc_id: &doc_id,
            lsd: &lsd,
            name,
            variables,
        });
        let never = CancellationToken::new();
        let cancel = cancel.unwrap_or(&never);
        let answer = tokio::select! {
            answer = evaluate(&page, &script, RESEND_TIMEOUT) => answer,
            () = cancel.cancelled() => None,
        };
        if cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        answer_of(answer)
            .map(Some)
            .ok_or_else(|| NO_ANSWER.to_string())
    }

    async fn rescan_scripts(&self) {
        let Some(page) = self.page() else { return };
        if self.shared.rescanned.swap(true, Ordering::SeqCst) {
            return;
        }
        let listed = evaluate(&page, RESOURCES, LOOK_TIMEOUT).await;
        let mut addresses: Vec<String> = Vec::new();
        for a in listed
            .as_ref()
            .and_then(|l| l.as_array())
            .into_iter()
            .flatten()
        {
            if let Some(a) = a.as_str().filter(|a| script_address(&self.ctx.site, a))
                && !addresses.iter().any(|seen| seen == a)
            {
                addresses.push(a.to_string());
            }
        }
        let deadline = tokio::time::Instant::now() + RESCAN_TIMEOUT;
        for address in addresses {
            if tokio::time::Instant::now() >= deadline || !self.ctx.ids.missing() {
                break;
            }
            // fetched again with the page's session and credentials (from the network: the hidden pages run with the
            // cache disabled)
            let fetch = format!(
                r#"fetch({}).then(async (r) => (r.ok && /javascript/i.test(r.headers.get("content-type") || "") ? await r.text() : ""))"#,
                stringify(&Json::String(address))
            );
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let Some(script) = evaluate(&page, &fetch, left).await
                && let Some(script) = script.as_str().filter(|s| !s.is_empty())
            {
                self.ctx.ids.note(script);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Says on which thread it was dropped.
    struct Probe(std::sync::mpsc::Sender<std::thread::ThreadId>);

    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = self.0.send(std::thread::current().id());
        }
    }

    #[test]
    fn a_slow_drop_leaves_the_runtimes_threads_alone() {
        let (tx, rx) = std::sync::mpsc::channel();
        // outside a runtime: dropped where it is
        drop(OffThread::new(Probe(tx.clone())));
        assert_eq!(rx.recv().unwrap(), std::thread::current().id());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let worker = runtime.block_on(async {
            drop(OffThread::new(Probe(tx.clone())));
            std::thread::current().id()
        });
        let dropped_on = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_ne!(dropped_on, worker);
        // taken out, it is the caller's to drop
        let kept = runtime.block_on(async {
            let probe = OffThread::new(Probe(tx)).take();
            drop(probe);
            std::thread::current().id()
        });
        assert_eq!(rx.recv().unwrap(), kept);
    }

    #[test]
    fn lengths_count_as_javascript_counts_them() {
        assert_eq!(js_length("abc"), 3);
        assert_eq!(js_length("é"), 1);
        assert_eq!(js_length("😀"), 2);
        // 3 million "é" are 6 MB of UTF-8 but 3 million units: under the 4 MB (units) document limit, as in TS
        assert!(js_length(&"é".repeat(3_000_000)) <= MAX_DOCUMENT);
    }

    #[test]
    fn client_hints_name_chrome_or_edge_and_never_a_headless_browser() {
        let agent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/158.0.0.0 Safari/537.36";
        let chrome = agent_override("Chrome/158.0.8127.108", agent);
        assert!(!chrome.user_agent.contains("Headless"));
        let hints = chrome.user_agent_metadata.unwrap();
        let brands = |list: &Option<Vec<UserAgentBrandVersion>>| {
            list.as_ref()
                .unwrap()
                .iter()
                .map(|b| format!("{} {}", b.brand, b.version))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            brands(&hints.brands),
            ["Chromium 158", "Google Chrome 158", "Not_A Brand 24"]
        );
        assert_eq!(
            brands(&hints.full_version_list),
            [
                "Chromium 158.0.8127.108",
                "Google Chrome 158.0.8127.108",
                "Not_A Brand 24.0.0.0"
            ]
        );
        assert!(!hints.mobile);
        let edge = agent_override("Edg/158.0.4370.61", &format!("{agent} Edg/158.0.0.0"));
        assert!(
            edge.user_agent
                .ends_with("Chrome/158.0.0.0 Safari/537.36 Edg/158.0.0.0")
        );
        let hints = edge.user_agent_metadata.unwrap();
        assert_eq!(
            brands(&hints.brands),
            ["Chromium 158", "Microsoft Edge 158", "Not_A Brand 24"]
        );
        assert_eq!(
            brands(&hints.full_version_list),
            [
                "Chromium 158.0.0.0",
                "Microsoft Edge 158.0.4370.61",
                "Not_A Brand 24.0.0.0"
            ]
        );
    }

    #[test]
    fn the_headless_mark_is_taken_out_of_the_user_agent() {
        assert_eq!(
            headless_free(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0"
            ),
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0"
        );
    }

    #[test]
    fn scripts_worth_fetching_again_are_instagram_s_or_the_stand_in_s() {
        let site = Site::with_test_site(Some("http://127.0.0.1:5000"));
        assert!(script_address(
            &site,
            "https://static.cdninstagram.com/rsrc.php/v4/a.js"
        ));
        assert!(script_address(&site, "http://127.0.0.1:5000/static/app.js"));
        assert!(!script_address(
            &site,
            "http://127.0.0.1:5000/static/app.css"
        ));
        assert!(!script_address(&site, "https://example.com/a.js"));
    }

    #[test]
    fn a_page_side_answer_is_a_status_and_a_text() {
        assert_eq!(
            answer_of(Some(serde_json::json!({"status": 200, "text": "{}"}))),
            Some(Answer {
                status: 200,
                text: "{}".into()
            })
        );
        assert_eq!(
            answer_of(Some(serde_json::json!({"status": "200", "text": "{}"}))),
            None
        );
        assert_eq!(answer_of(Some(serde_json::json!({"status": 200}))), None);
        assert_eq!(answer_of(None), None);
    }
}
