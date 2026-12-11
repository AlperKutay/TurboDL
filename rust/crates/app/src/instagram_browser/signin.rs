//! Instagram's own sign-in page in a window the user sees (TS `signin.ts`): the same browser as the hidden pages,
//! with a fresh temporary profile of its own, in an app window (no tabs, no address bar). Resolves with Instagram's
//! cookies once signed in, or `None` when the window is closed first. The password is typed into Instagram's page
//! and never read.
//!
//! The window's title is the page's own (Instagram's), as a browser shows it: Chrome gives an app window no title of
//! its own, and nothing is put into Instagram's page to change it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::fetch::EventRequestPaused;
use chromiumoxide::cdp::browser_protocol::page::{
    EventFrameNavigated, EventNavigatedWithinDocument, NavigateParams,
};
use chromiumoxide::cdp::browser_protocol::target::{EventTargetCreated, GetTargetsParams};
use chromiumoxide::error::CdpError;
use tokio::task::JoinHandle;
use turbodl_core::instagram::partition::signed_in_now;
use turbodl_core::model::BrowserCookie;

use super::cookies::{from_browser, session_value};
use super::launch::{Chrome, Launch, launch};
use super::page::{apply_cookies, close_popups, enable_guard, follow_url, guard, lock};
use super::{Shared, Site};

/// The sign-in window (TS `BrowserWindow` 480x760).
const WINDOW: (u32, u32) = (480, 760);
/// How often the cookies are looked at.
const POLL: Duration = Duration::from_millis(500);
/// The browser started but showed no sign-in window.
pub const NO_WINDOW: &str = "The browser didn't open the sign-in window.";
/// How long the browser may take to show its window.
const WINDOW_WAIT: Duration = Duration::from_secs(10);

/// Aborts the watchers when the sign-in ends, however it ends.
struct Tasks(Vec<JoinHandle<()>>);

impl Drop for Tasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// The page the browser opened its window with.
async fn window_page(chrome: &Chrome) -> Option<Page> {
    let deadline = tokio::time::Instant::now() + WINDOW_WAIT;
    while tokio::time::Instant::now() < deadline {
        // the browser's own window is found (and attached to) as the connection discovers it
        if let Some(page) = chrome.browser.pages().await.ok()?.into_iter().next() {
            return Some(page);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// The window's page is still there. Asked of the browser each time: a headless browser left without pages
/// keeps running, and the connection then no longer reports the page's end.
async fn window_open(chrome: &Chrome, page: &Page) -> bool {
    match chrome.browser.execute(GetTargetsParams::default()).await {
        Ok(targets) => targets
            .result
            .target_infos
            .iter()
            .any(|t| &t.target_id == page.target_id()),
        // no answer in time: looked at again next time
        Err(CdpError::Timeout) => true,
        // the connection is gone
        Err(_) => false,
    }
}

/// Done once the window is closed (or the browser quits, or crashes).
async fn closed(chrome: &Chrome, page: &Page) {
    let gone = chrome.gone();
    loop {
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = gone.cancelled() => return,
        }
        if !window_open(chrome, page).await {
            return;
        }
    }
}

/// Instagram's cookies (and the stand-in's) among the browser's.
async fn site_cookies(chrome: &Chrome, site: &Site) -> Option<Vec<BrowserCookie>> {
    let all = chrome.browser.get_cookies().await.ok()?;
    Some(
        all.iter()
            .filter(|c| site.cookie_domain(&c.domain))
            .map(from_browser)
            .collect(),
    )
}

pub(crate) async fn sign_in(
    shared: &Shared,
    at: Option<&str>,
    seed: &[BrowserCookie],
) -> Result<Option<Vec<BrowserCookie>>, String> {
    let site = shared.site.clone();
    let address = match at {
        Some(at) if site.allowed(at) => at.to_string(),
        _ => format!("{}/accounts/login/", site.base()),
    };
    let executable = shared.executable()?;
    let chrome = launch(&Launch {
        executable: &executable,
        headless: shared.headless_sign_in,
        window: WINDOW,
        app: Some("about:blank"),
        cache: true,
        profiles: &shared.profiles,
    })
    .await?;
    let Some(page) = window_page(&chrome).await else {
        // closed before it could be found (the browser gone, or left without pages), or a window that couldn't be
        // reached
        let pages = match chrome.browser.execute(GetTargetsParams::default()).await {
            Ok(targets) => targets
                .result
                .target_infos
                .iter()
                .any(|t| t.r#type == "page"),
            Err(_) => false,
        };
        return if pages {
            Err(NO_WINDOW.to_string())
        } else {
            Ok(None)
        };
    };
    // the window may be closed at any time, also while it is being set up (the browser then never answers what was
    // asked of the page)
    Ok(tokio::select! {
        signed_in = watch(&chrome, &page, &site, address, seed) => signed_in,
        () = closed(&chrome, &page) => None,
    })
}

/// Sets the window up and waits for a session in it.
async fn watch(
    chrome: &Chrome,
    page: &Page,
    site: &Site,
    address: String,
    seed: &[BrowserCookie],
) -> Option<Vec<BrowserCookie>> {
    let url = Arc::new(Mutex::new("about:blank".to_string()));
    let mut tasks = Tasks(vec![
        tokio::spawn(guard(
            page.clone(),
            site.clone(),
            false,
            page.event_listener::<EventRequestPaused>().await.ok()?,
        )),
        tokio::spawn(follow_url(
            url.clone(),
            page.event_listener::<EventFrameNavigated>().await.ok()?,
            page.event_listener::<EventNavigatedWithinDocument>()
                .await
                .ok()?,
        )),
        tokio::spawn(close_popups(
            page.clone(),
            chrome
                .browser
                .event_listener::<EventTargetCreated>()
                .await
                .ok()?,
        )),
    ]);
    enable_guard(page).await.ok()?;
    let seed: Vec<BrowserCookie> = seed
        .iter()
        .filter(|c| site.cookie_domain(&c.domain))
        .cloned()
        .collect();
    apply_cookies(page, &seed, site).await;
    let initial = session_value(&seed);
    // not waited for: the browser may never answer a navigation that ends elsewhere
    tasks.0.push(tokio::spawn({
        let page = page.clone();
        async move {
            let _ = page.execute(NavigateParams::new(address)).await;
        }
    }));
    loop {
        tokio::time::sleep(POLL).await;
        let Some(cookies) = site_cookies(chrome, site).await else {
            continue;
        };
        let current = session_value(&cookies);
        let at = lock(&url).clone();
        // looked at only once the window shows Instagram: before its first page the kept session would count as
        // one that has left the check page (TS looked on its page loads and cookie changes only)
        if site.allowed(&at) && signed_in_now(initial.as_deref(), current.as_deref(), &at) {
            return Some(cookies);
        }
    }
}
