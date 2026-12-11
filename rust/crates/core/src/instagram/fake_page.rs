//! A scripted stand-in for the hidden Instagram page and what opens it, for the readers' and services' tests (like
//! the TS tests' `FakePage`/`FakeProfilePage`/`FakeTaggedPage`). Nothing here starts a browser.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::driver::{
    Answer, CANCELLED, PageDriver, PageFactory, PagingMatcher, ProfileDriver, SignInWindow,
    TaggedDriver,
};
use super::js_json::stringify;
use super::json::Json;
use super::saved::SavedError;
use crate::model::BrowserCookie;

/// What the fake page does.
#[derive(Clone, Default)]
pub struct FakeScript {
    /// The documents of each look in turn; the last stays.
    pub steps: Vec<Vec<String>>,
    /// The address it lands on; the first loaded address when unset.
    pub lands_on: Option<String>,
    /// What `load` fails with.
    pub load_error: Option<String>,
    /// `load` never finishes.
    pub load_hangs: bool,
    /// `load` waits until the page is looked at for the n-th time and finishes during that look (failing with
    /// `load_error` when set): a load that fails late.
    pub load_ends_at_look: Option<usize>,
    /// The documents follow the scrolls instead of the looks (a page that lists more as it is scrolled).
    pub steps_by_scroll: bool,
    /// `close` blocks its thread until `release_close` (a browser slow to go away).
    pub close_blocks: bool,
    /// The answers to `resend` in turn; the last stays (`Ok(None)` when empty).
    pub resends: Vec<Result<Option<Answer>, SavedError>>,
    /// The answers to `signed_out_query` in turn; the last stays (`Ok(None)` when empty).
    pub queries: Vec<Result<Option<Answer>, String>>,
    /// What `usertags_answers` gives while collecting.
    pub usertags: Vec<String>,
}

impl FakeScript {
    /// A page whose documents are always `documents`.
    pub fn documents(documents: Vec<String>) -> Self {
        Self {
            steps: vec![documents],
            ..Self::default()
        }
    }
}

/// What was asked of the fake page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FakeRecord {
    pub loads: Vec<String>,
    pub looks: usize,
    pub scrolls: usize,
    /// The cursors `resend` was called with.
    pub cursors: Vec<String>,
    /// The signed-out queries: name and variables as JSON text.
    pub queries: Vec<(String, String)>,
    pub rescans: usize,
    pub stopped: bool,
    pub closed: bool,
}

struct State {
    script: FakeScript,
    resends: VecDeque<Result<Option<Answer>, SavedError>>,
    queries: VecDeque<Result<Option<Answer>, String>>,
    record: FakeRecord,
}

/// In turn; the last stays.
fn next<T: Clone>(queue: &mut VecDeque<T>) -> Option<T> {
    if queue.len() > 1 {
        queue.pop_front()
    } else {
        queue.front().cloned()
    }
}

/// The fake page. Clones share it: a test keeps one and hands another to the code under test.
#[derive(Clone)]
pub struct FakePage {
    state: Arc<Mutex<State>>,
    /// Set once a blocking close may go on.
    released: Arc<(Mutex<bool>, Condvar)>,
    /// Woken at every look, for a load that ends at a given one.
    looked: Arc<tokio::sync::Notify>,
}

impl FakePage {
    pub fn new(script: FakeScript) -> Self {
        let resends = script.resends.iter().cloned().collect();
        let queries = script.queries.iter().cloned().collect();
        Self {
            state: Arc::new(Mutex::new(State {
                script,
                resends,
                queries,
                record: FakeRecord::default(),
            })),
            released: Arc::default(),
            looked: Arc::default(),
        }
    }

    /// A real-time guard for a test whose page close blocks: unless disarmed within `limit`, it lets the close go
    /// on, so a reader that wrongly waits for the close ends instead of hanging (a running blocking task keeps a
    /// paused clock from moving on).
    pub fn release_after(&self, limit: Duration) -> Watchdog {
        let (disarm, armed) = std::sync::mpsc::channel::<()>();
        let page = self.clone();
        let thread = std::thread::spawn(move || {
            let fired = armed.recv_timeout(limit).is_err();
            if fired {
                page.release_close();
            }
            fired
        });
        Watchdog { disarm, thread }
    }

    /// Lets a blocking `close` go on.
    pub fn release_close(&self) {
        let (released, wake) = &*self.released;
        *released.lock().unwrap_or_else(|e| e.into_inner()) = true;
        wake.notify_all();
    }

    /// Whether the page gets closed within 10 s of real time: readers close it on another thread without waiting.
    pub async fn wait_closed(&self) -> bool {
        let waited = std::time::Instant::now();
        while !self.record().closed {
            if waited.elapsed() > Duration::from_secs(10) {
                return false;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What was asked of it so far.
    pub fn record(&self) -> FakeRecord {
        self.state().record.clone()
    }
}

#[async_trait]
impl PageDriver for FakePage {
    async fn load(&self, url: &str) -> Result<(), String> {
        let (error, hangs, ends_at) = {
            let mut s = self.state();
            s.record.loads.push(url.to_string());
            (
                s.script.load_error.clone(),
                s.script.load_hangs,
                s.script.load_ends_at_look,
            )
        };
        if hangs {
            std::future::pending::<()>().await;
        }
        if let Some(look) = ends_at {
            loop {
                let looked = self.looked.notified();
                if self.state().record.looks >= look {
                    break;
                }
                looked.await;
            }
        }
        error.map_or(Ok(()), Err)
    }

    async fn documents(&self) -> Vec<String> {
        let (found, ends_here) = {
            let mut s = self.state();
            let step = if s.script.steps_by_scroll {
                s.record.scrolls
            } else {
                s.record.looks
            };
            s.record.looks += 1;
            let steps = &s.script.steps;
            let found = steps
                .get(step.min(steps.len().saturating_sub(1)))
                .cloned()
                .unwrap_or_default();
            (found, s.script.load_ends_at_look == Some(s.record.looks))
        };
        if ends_here {
            // the load ends while this look is under way
            self.looked.notify_waiters();
            tokio::task::yield_now().await;
        }
        found
    }

    fn final_url(&self) -> String {
        let s = self.state();
        if s.record.closed {
            return "about:blank".into();
        }
        s.script
            .lands_on
            .clone()
            .or_else(|| s.record.loads.first().cloned())
            .unwrap_or_else(|| "about:blank".into())
    }

    async fn scroll_to_end(&self) {
        self.state().record.scrolls += 1;
    }

    fn close(&self) {
        if self.state().script.close_blocks {
            let (released, wake) = &*self.released;
            let mut go = released.lock().unwrap_or_else(|e| e.into_inner());
            while !*go {
                go = wake.wait(go).unwrap_or_else(|e| e.into_inner());
            }
        }
        self.state().record.closed = true;
    }
}

#[async_trait]
impl TaggedDriver for FakePage {
    async fn resend(&self, cursor: &str) -> Result<Option<Answer>, SavedError> {
        let mut s = self.state();
        s.record.cursors.push(cursor.to_string());
        next(&mut s.resends).unwrap_or(Ok(None))
    }

    fn stop_collecting(&self) {
        self.state().record.stopped = true;
    }

    fn usertags_answers(&self) -> Vec<String> {
        let s = self.state();
        if s.record.stopped {
            Vec::new()
        } else {
            s.script.usertags.clone()
        }
    }
}

#[async_trait]
impl ProfileDriver for FakePage {
    async fn signed_out_query(
        &self,
        name: &str,
        variables: &Json,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Answer>, String> {
        let mut s = self.state();
        s.record
            .queries
            .push((name.to_string(), stringify(variables)));
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(CANCELLED.into());
        }
        next(&mut s.queries).unwrap_or(Ok(None))
    }

    async fn rescan_scripts(&self) {
        self.state().record.rescans += 1;
    }
}

/// See [`FakePage::release_after`].
pub struct Watchdog {
    disarm: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<bool>,
}

impl Watchdog {
    /// Stops it; whether it had fired (the limit passed first).
    pub fn disarm(self) -> bool {
        let _ = self.disarm.send(());
        self.thread.join().unwrap_or(true)
    }
}

/// One page the fake factory opened.
#[derive(Clone)]
pub struct FakeOpen {
    pub cookies: Vec<BrowserCookie>,
    pub paging: PagingMatcher,
    pub page: FakePage,
}

/// Hands out the pages it was given in turn, then pages with an empty script; keeps what each was opened with.
#[derive(Clone, Default)]
pub struct FakePages {
    pages: Arc<Mutex<(VecDeque<FakePage>, Vec<FakeOpen>)>>,
}

impl FakePages {
    pub fn new(pages: impl IntoIterator<Item = FakePage>) -> Self {
        Self {
            pages: Arc::new(Mutex::new((pages.into_iter().collect(), Vec::new()))),
        }
    }

    /// The pages opened so far, in order.
    pub fn opened(&self) -> Vec<FakeOpen> {
        self.pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }
}

impl PageFactory for FakePages {
    fn open(&self, cookies: &[BrowserCookie], paging: PagingMatcher) -> Box<dyn ProfileDriver> {
        let mut pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        let page = pages
            .0
            .pop_front()
            .unwrap_or_else(|| FakePage::new(FakeScript::default()));
        pages.1.push(FakeOpen {
            cookies: cookies.to_vec(),
            paging,
            page: page.clone(),
        });
        Box::new(page)
    }
}

/// What the fake sign-in window answers, in turn (the last stays; `Ok(None)`, closed, when empty).
pub type SignInAnswer = Result<Option<Vec<BrowserCookie>>, String>;

/// Where a sign-in window opened (`at`) and with which cookies.
pub type SignInOpen = (Option<String>, Vec<BrowserCookie>);

/// A sign-in window that answers as scripted and keeps what it was opened with (`at`, the cookies).
#[derive(Clone, Default)]
pub struct FakeSignIn {
    state: Arc<Mutex<(VecDeque<SignInAnswer>, Vec<SignInOpen>)>>,
}

impl FakeSignIn {
    pub fn new(answers: impl IntoIterator<Item = SignInAnswer>) -> Self {
        Self {
            state: Arc::new(Mutex::new((answers.into_iter().collect(), Vec::new()))),
        }
    }

    /// The windows opened so far: where, and with which cookies.
    pub fn opened(&self) -> Vec<SignInOpen> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }
}

#[async_trait]
impl SignInWindow for FakeSignIn {
    async fn sign_in(
        &self,
        at: Option<&str>,
        cookies: &[BrowserCookie],
    ) -> Result<Option<Vec<BrowserCookie>>, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.1.push((at.map(str::to_string), cookies.to_vec()));
        next(&mut state.0).unwrap_or(Ok(None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instagram::js_json::{object, string};
    use crate::instagram::posts_request::posts_request;
    use crate::instagram::saved::SavedErrorKind;

    fn answer(text: &str) -> Answer {
        Answer {
            status: 200,
            text: text.into(),
        }
    }

    #[tokio::test]
    async fn looks_step_through_the_documents_and_the_last_stays() {
        let page = FakePage::new(FakeScript {
            steps: vec![vec!["a".into()], vec!["a".into(), "b".into()]],
            ..FakeScript::default()
        });
        assert_eq!(page.documents().await, ["a"]);
        assert_eq!(page.documents().await, ["a", "b"]);
        assert_eq!(page.documents().await, ["a", "b"]);
        assert_eq!(page.record().looks, 3);
    }

    #[tokio::test]
    async fn a_load_may_end_during_a_given_look() {
        let page = FakePage::new(FakeScript {
            load_error: Some("late".into()),
            load_ends_at_look: Some(2),
            ..FakeScript::default()
        });
        let loading = tokio::spawn({
            let page = page.clone();
            async move { page.load("https://www.instagram.com/a/").await }
        });
        tokio::task::yield_now().await;
        page.documents().await;
        assert!(!loading.is_finished());
        page.documents().await;
        assert!(loading.is_finished());
        assert_eq!(loading.await.unwrap(), Err("late".to_string()));
    }

    #[tokio::test]
    async fn documents_may_follow_the_scrolls_instead() {
        let page = FakePage::new(FakeScript {
            steps: vec![vec!["a".into()], vec!["b".into()]],
            steps_by_scroll: true,
            ..FakeScript::default()
        });
        assert_eq!(page.documents().await, ["a"]);
        assert_eq!(page.documents().await, ["a"]);
        page.scroll_to_end().await;
        assert_eq!(page.documents().await, ["b"]);
        assert_eq!(page.record().looks, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hanging_load_never_finishes() {
        let page = FakePage::new(FakeScript {
            load_hangs: true,
            ..FakeScript::default()
        });
        let load = page.load("https://www.instagram.com/a/");
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(60), load)
                .await
                .is_err()
        );
        assert_eq!(page.record().loads, ["https://www.instagram.com/a/"]);
    }

    #[tokio::test]
    async fn a_blocking_close_waits_for_its_release() {
        let page = FakePage::new(FakeScript {
            close_blocks: true,
            ..FakeScript::default()
        });
        let closing = page.clone();
        let thread = std::thread::spawn(move || closing.close());
        std::thread::sleep(Duration::from_millis(20));
        assert!(!page.record().closed);
        page.release_close();
        thread.join().unwrap();
        assert!(page.wait_closed().await);
    }

    #[tokio::test]
    async fn lands_on_the_first_load_unless_told_and_closing_blanks_it() {
        let page = FakePage::new(FakeScript::default());
        assert_eq!(page.final_url(), "about:blank");
        page.load("https://www.instagram.com/a/").await.unwrap();
        assert_eq!(page.final_url(), "https://www.instagram.com/a/");
        let landed = FakePage::new(FakeScript {
            lands_on: Some("https://www.instagram.com/accounts/login/".into()),
            ..FakeScript::default()
        });
        landed.load("https://www.instagram.com/a/").await.unwrap();
        assert_eq!(
            landed.final_url(),
            "https://www.instagram.com/accounts/login/"
        );
        landed.close();
        assert_eq!(landed.final_url(), "about:blank");
        assert!(landed.record().closed);
    }

    #[tokio::test]
    async fn resends_and_queries_answer_in_turn_and_the_last_stays() {
        let page = FakePage::new(FakeScript {
            resends: vec![
                Ok(Some(answer("1"))),
                Err(SavedError::new(SavedErrorKind::BadAnswer)),
            ],
            queries: vec![Ok(Some(answer("q")))],
            ..FakeScript::default()
        });
        assert_eq!(page.resend("c1").await, Ok(Some(answer("1"))));
        assert!(page.resend("c2").await.is_err());
        assert!(page.resend("c3").await.is_err());
        assert_eq!(page.record().cursors, ["c1", "c2", "c3"]);
        let variables = object([("after", string("x"))]);
        assert_eq!(
            page.signed_out_query("Q", &variables, None).await,
            Ok(Some(answer("q")))
        );
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            page.signed_out_query("Q", &variables, Some(&cancel)).await,
            Err(CANCELLED.to_string())
        );
        assert_eq!(
            page.record().queries[0],
            ("Q".into(), r#"{"after":"x"}"#.into())
        );
    }

    #[tokio::test]
    async fn stopping_forgets_the_usertags_answers() {
        let page = FakePage::new(FakeScript {
            usertags: vec!["{\"items\":[]}".into()],
            ..FakeScript::default()
        });
        assert_eq!(page.usertags_answers().len(), 1);
        page.stop_collecting();
        assert!(page.usertags_answers().is_empty());
        assert!(page.record().stopped);
    }

    #[tokio::test]
    async fn the_factory_hands_out_its_pages_in_turn_and_keeps_what_they_were_opened_with() {
        let first = FakePage::new(FakeScript::documents(vec!["one".into()]));
        let pages = FakePages::new([first.clone()]);
        let cookie = BrowserCookie {
            domain: ".instagram.com".into(),
            host_only: false,
            path: "/".into(),
            secure: true,
            expires: 0.0,
            name: "sessionid".into(),
            value: "s".into(),
            http_only: Some(true),
            same_site: None,
        };
        let a = pages.open(std::slice::from_ref(&cookie), posts_request);
        let b = pages.open(&[], posts_request);
        assert_eq!(a.documents().await, ["one"]);
        assert!(b.documents().await.is_empty());
        let opened = pages.opened();
        assert_eq!(opened.len(), 2);
        assert_eq!(opened[0].cookies, [cookie]);
        assert!(opened[1].cookies.is_empty());
        assert_eq!(first.record().looks, 1);
    }

    #[tokio::test]
    async fn the_sign_in_window_answers_in_turn_and_keeps_where_it_opened() {
        let window = FakeSignIn::new([Err("no browser".to_string()), Ok(Some(Vec::new()))]);
        assert_eq!(window.sign_in(None, &[]).await, Err("no browser".into()));
        assert_eq!(
            window
                .sign_in(Some("https://www.instagram.com/challenge/x/"), &[])
                .await,
            Ok(Some(Vec::new()))
        );
        assert_eq!(window.sign_in(None, &[]).await, Ok(Some(Vec::new())));
        assert_eq!(
            window.opened()[1].0.as_deref(),
            Some("https://www.instagram.com/challenge/x/")
        );
        assert_eq!(FakeSignIn::default().sign_in(None, &[]).await, Ok(None));
    }
}
