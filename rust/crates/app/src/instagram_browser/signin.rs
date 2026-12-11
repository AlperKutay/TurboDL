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
use chromiumoxide::cdp::browser_protocol::target::{EventTargetCreated, EventTargetDestroyed};
use futures_util::StreamExt;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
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
) -> Option<Vec<BrowserCookie>> {
    let site = shared.site.clone();
    let address = match at {
        Some(at) if site.allowed(at) => at.to_string(),
        _ => format!("{}/accounts/login/", site.base()),
    };
    let executable = shared.executable().ok()?;
    let mut chrome = launch(&Launch {
        executable: &executable,
        headless: shared.headless_sign_in,
        window: WINDOW,
        app: Some("about:blank"),
        cache: true,
        profiles: shared.profiles.as_deref(),
    })
    .await
    .ok()?;
    let page = window_page(&chrome).await?;
    let url = Arc::new(Mutex::new("about:blank".to_string()));
    let closed = CancellationToken::new();
    let main = page.target_id().as_ref().to_string();
    let _tasks = Tasks(vec![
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
        tokio::spawn({
            let mut destroyed = chrome
                .browser
                .event_listener::<EventTargetDestroyed>()
                .await
                .ok()?;
            let closed = closed.clone();
            async move {
                while let Some(e) = destroyed.next().await {
                    if e.target_id.as_ref() == main {
                        closed.cancel();
                    }
                }
            }
        }),
    ]);
    enable_guard(&page).await.ok()?;
    let seed: Vec<BrowserCookie> = seed
        .iter()
        .filter(|c| site.cookie_domain(&c.domain))
        .cloned()
        .collect();
    apply_cookies(&page, &seed, &site).await;
    let initial = session_value(&seed);
    let _ = page.execute(NavigateParams::new(address)).await;
    let gone = chrome.gone();
    loop {
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = closed.cancelled() => return None,
            () = gone.cancelled() => return None,
        }
        if chrome.exited() {
            return None;
        }
        let Some(cookies) = site_cookies(&chrome, &site).await else {
            continue;
        };
        let current = session_value(&cookies);
        let at = lock(&url).clone();
        if signed_in_now(initial.as_deref(), current.as_deref(), &at) {
            return Some(cookies);
        }
    }
}
