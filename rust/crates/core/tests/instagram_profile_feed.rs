//! A profile's posts and highlights, page by page, signed in and signed out (TS
//! `apps/desktop/test/instagram/profile-feed.test.ts`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::backup::SourceError;
use turbodl_core::instagram::driver::{Answer, PageDriver, ProfileDriver, TaggedDriver};
use turbodl_core::instagram::fake_page::{FakePage, FakeScript};
use turbodl_core::instagram::js_json::stringify;
use turbodl_core::instagram::json::Json;
use turbodl_core::instagram::profile::{SIGNED_OUT_POSTS_QUERY, SIGNED_OUT_TRAY_QUERY};
use turbodl_core::instagram::profile_feed::{ProfileFeed, ProfileFeedOptions, SignedOutState};
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind, SavedPage};
use turbodl_core::instagram::signed_out::{
    NO_ANSWER, OperationIds, STALE_SIGNED_OUT, STALE_SIGNED_OUT_TRAY,
};

const NEXT_ANSWER: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-next.json");
const PROFILE_PAGE: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-page.json");
const LOGGED_OUT_PAGE: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-profile-loggedout.json"
);

use SavedErrorKind::{BadAnswer, RateLimited, SignedOut};

fn documents() -> Vec<String> {
    serde_json::from_str(PROFILE_PAGE).unwrap()
}

fn without_tray() -> Vec<String> {
    documents()
        .into_iter()
        .filter(|d| !d.contains("\"highlights\""))
        .collect()
}

fn logged_out() -> Vec<String> {
    serde_json::from_str(LOGGED_OUT_PAGE).unwrap()
}

/// The signed-out page with a highlights tray that has more after `t1`.
fn long_tray() -> Vec<String> {
    logged_out()
        .into_iter()
        .map(|d| {
            d.replace(
                r#""page_info": {"has_next_page": false}"#,
                r#""page_info": {"has_next_page": true, "end_cursor": "t1"}"#,
            )
        })
        .collect()
}

/// The signed-out page whose first posts are all it has.
fn one_page() -> Vec<String> {
    logged_out()
        .into_iter()
        .map(|d| {
            d.replace(
                r#""has_next_page": true, "end_cursor": "c1""#,
                r#""has_next_page": false, "end_cursor": null"#,
            )
        })
        .collect()
}

/// Ids of its own and a rescan slot of its own: tests run side by side in one process, so none uses the app's.
fn state() -> &'static SignedOutState {
    let ids: &'static OperationIds = Box::leak(Box::new(OperationIds::new()));
    Box::leak(Box::new(SignedOutState::new(ids)))
}

fn answer(status: u16, text: &str) -> Answer {
    Answer {
        status,
        text: text.into(),
    }
}

/// A profile page whose documents come in steps, one per look (the last stays), and whose re-sends answer in turn.
fn profile_page(
    steps: Vec<Vec<String>>,
    resends: Vec<Option<Answer>>,
    lands_on: Option<&str>,
) -> FakePage {
    FakePage::new(FakeScript {
        steps,
        resends: resends.into_iter().map(Ok).collect(),
        lands_on: lands_on.map(String::from),
        ..FakeScript::default()
    })
}

#[derive(Clone, Copy)]
struct Waits {
    first_load: u64,
    tray_wait: u64,
    request_wait: u64,
    op_wait: u64,
    signed_in: bool,
}

const WAITS: Waits = Waits {
    first_load: 2000,
    tray_wait: 200,
    request_wait: 200,
    op_wait: 50,
    signed_in: false,
};

fn feed_on(driver: Arc<dyn ProfileDriver>, s: &'static SignedOutState, w: Waits) -> ProfileFeed {
    ProfileFeed::new(
        driver,
        "sample.user",
        ProfileFeedOptions {
            poll: 5,
            first_load: w.first_load,
            tray_wait: w.tray_wait,
            request_wait: w.request_wait,
            op_wait: w.op_wait,
            signed_in: w.signed_in,
            signed_out: s,
            ..ProfileFeedOptions::default()
        },
    )
}

fn feed(page: &FakePage, w: Waits) -> ProfileFeed {
    feed_on(Arc::new(page.clone()), state(), w)
}

/// The push-back a page's error is, if it is one.
fn kind_of<T>(result: Result<T, SourceError>) -> Option<SavedErrorKind> {
    result
        .err()
        .and_then(|e| e.downcast_ref::<SavedError>().map(|s| s.kind))
}

fn message_of<T>(result: Result<T, SourceError>) -> String {
    match result {
        Ok(_) => panic!("no error"),
        Err(e) => {
            assert!(
                e.downcast_ref::<SavedError>().is_none(),
                "a SavedError: {e}"
            );
            e.to_string()
        }
    }
}

fn codes(page: &SavedPage) -> Vec<&str> {
    page.posts
        .iter()
        .map(|p| p.code.as_deref().unwrap_or(""))
        .collect()
}

fn titles(feed: &ProfileFeed) -> Vec<String> {
    feed.highlights().into_iter().map(|h| h.title).collect()
}

#[tokio::test(start_paused = true)]
async fn reads_the_profile_and_the_posts_its_page_loaded_then_keeps_no_more_of_the_pages_answers() {
    let page = profile_page(vec![documents()], vec![], None);
    let f = feed(&page, WAITS);
    assert_eq!(f.profile().await.unwrap().id, "5100000000000000001");
    let first = f.page(None, None).await.unwrap();
    assert_eq!(codes(&first), ["C0001", "C0002", "C0003", "C0004"]);
    assert_eq!(first.next.as_deref(), Some("cursor-2"));
    assert_eq!(
        page.record().loads,
        ["https://www.instagram.com/sample.user/"]
    );
    assert!(page.record().stopped);
}

#[tokio::test(start_paused = true)]
async fn waits_a_little_for_the_highlights_tray_once_the_profile_and_posts_are_in() {
    let f = feed(
        &profile_page(vec![without_tray(), documents()], vec![], None),
        WAITS,
    );
    f.profile().await.unwrap();
    assert_eq!(titles(&f), ["Summer", "Winter"]);
}

#[tokio::test(start_paused = true)]
async fn goes_on_without_the_tray_when_it_doesnt_come() {
    let f = feed(
        &profile_page(vec![without_tray()], vec![], None),
        Waits {
            tray_wait: 50,
            ..WAITS
        },
    );
    assert_eq!(f.profile().await.unwrap().username, "sample.user");
    assert!(f.highlights().is_empty());
}

#[tokio::test(start_paused = true)]
async fn answers_signed_out_for_instagrams_sign_in_page_and_for_the_page_everyone_sees() {
    let login = profile_page(
        vec![vec![]],
        vec![],
        Some("https://www.instagram.com/accounts/login/?next=x"),
    );
    assert_eq!(
        kind_of(feed(&login, WAITS).profile().await),
        Some(SignedOut)
    );
    let everyone =
        serde_json::json!({ "data": { "xig_user_by_igid_v2": { "username": "sample.user" } } })
            .to_string();
    let page = profile_page(vec![vec![everyone]], vec![], None);
    assert_eq!(kind_of(feed(&page, WAITS).profile().await), Some(SignedOut));
}

#[tokio::test(start_paused = true)]
async fn gives_up_when_the_page_never_shows_the_profile() {
    let f = feed(
        &profile_page(vec![vec![]], vec![], None),
        Waits {
            first_load: 100,
            ..WAITS
        },
    );
    assert_eq!(kind_of(f.profile().await), Some(BadAnswer));
}

#[tokio::test(start_paused = true)]
async fn says_why_at_once_when_the_page_cant_be_opened() {
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        load_error: Some("No Chrome or Edge was found.".into()),
        ..FakeScript::default()
    });
    let f = feed(&page, WAITS);
    let started = Instant::now();
    assert_eq!(
        message_of(f.profile().await),
        "No Chrome or Edge was found."
    );
    assert!(started.elapsed() < Duration::from_millis(100));
    // a failed load may be tried again, and says why again
    assert_eq!(
        message_of(f.profile().await),
        "No Chrome or Edge was found."
    );
    assert_eq!(page.record().loads.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn reads_the_next_posts_by_sending_the_pages_own_request_again() {
    let f = feed(
        &profile_page(
            vec![documents()],
            vec![Some(answer(200, NEXT_ANSWER))],
            None,
        ),
        WAITS,
    );
    f.profile().await.unwrap();
    let next = f.page(Some("cursor-2"), None).await.unwrap();
    assert_eq!(codes(&next), ["C0005", "C0006"]);
    assert_eq!(next.next, None);
}

#[tokio::test(start_paused = true)]
async fn scrolls_once_and_waits_for_the_page_to_make_its_own_request_first() {
    let page = profile_page(
        vec![documents()],
        vec![None, None, Some(answer(200, NEXT_ANSWER))],
        None,
    );
    let f = feed(&page, WAITS);
    f.profile().await.unwrap();
    assert_eq!(f.page(Some("cursor-2"), None).await.unwrap().posts.len(), 2);
    assert_eq!(page.record().scrolls, 1);
}

#[tokio::test(start_paused = true)]
async fn says_it_cant_read_on_when_the_page_never_makes_a_request_of_its_own() {
    let f = feed(
        &profile_page(vec![documents()], vec![None], None),
        Waits {
            request_wait: 100,
            ..WAITS
        },
    );
    f.profile().await.unwrap();
    assert_eq!(
        kind_of(f.page(Some("cursor-2"), None).await),
        Some(BadAnswer)
    );
}

#[tokio::test(start_paused = true)]
async fn passes_instagrams_push_back_on_a_re_sent_request_on() {
    let f = feed(
        &profile_page(vec![documents()], vec![Some(answer(429, ""))], None),
        WAITS,
    );
    f.profile().await.unwrap();
    assert_eq!(
        kind_of(f.page(Some("cursor-2"), None).await),
        Some(RateLimited)
    );
}

#[tokio::test(start_paused = true)]
async fn has_no_page_before_it_has_loaded() {
    let f = feed(&profile_page(vec![documents()], vec![], None), WAITS);
    assert_eq!(kind_of(f.page(None, None).await), Some(BadAnswer));
}

#[tokio::test(start_paused = true)]
async fn shows_a_public_profile_as_signed_out_visitors_see_it_the_first_posts_covers_and_where_they_end()
 {
    let f = feed(&profile_page(vec![logged_out()], vec![], None), WAITS);
    assert_eq!(f.profile().await.unwrap().username, "sample.user");
    assert!(f.limited());
    let first = f.page(None, None).await.unwrap();
    assert_eq!(codes(&first), ["C0001", "C0002", "C0003"]);
    assert_eq!(first.next.as_deref(), Some("c1"));
    assert_eq!(titles(&f), ["Summer", "Winter"]);
}

#[tokio::test(start_paused = true)]
async fn with_a_session_takes_the_signed_out_view_only_when_the_signed_in_one_never_comes() {
    let f = feed(
        &profile_page(vec![logged_out()], vec![], None),
        Waits {
            signed_in: true,
            first_load: 100,
            ..WAITS
        },
    );
    let started = Instant::now();
    f.profile().await.unwrap();
    assert!(f.limited());
    assert!(started.elapsed() >= Duration::from_millis(90));
}

#[tokio::test(start_paused = true)]
async fn loads_the_page_once_however_often_the_profile_is_asked_for() {
    let page = profile_page(vec![documents()], vec![], None);
    let f = feed(&page, WAITS);
    let (a, b) = tokio::join!(f.profile(), f.profile());
    a.unwrap();
    b.unwrap();
    f.profile().await.unwrap();
    assert_eq!(page.record().loads.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn closes_its_page() {
    let page = profile_page(vec![documents()], vec![], None);
    feed(&page, WAITS).close();
    assert!(page.record().closed);
}

// ---------------------------------------------------------------------------------------------------------------
// seen signed out

/// A script that defines `name`'s operation id the way Instagram's bundles do.
fn defines(name: &str, id: &str) -> String {
    format!(
        "__d(\"{name}_instagramRelayOperation\",[],(function(t,n,r,o,a,i){{a.exports=\"{id}\"}}),null);"
    )
}

/// An answer to the signed-out posts query: covers `codes`, more after `cursor` when it is given.
fn posts_answer(codes: &[&str], cursor: Option<&str>) -> Answer {
    let edges: Vec<serde_json::Value> = codes
        .iter()
        .enumerate()
        .map(|(i, code)| {
            serde_json::json!({ "node": {
                "pk": format!("39000000000000{code}"),
                "code": code,
                "display_uri": format!("https://cdn.example/{code}.jpg"),
                "media_type": 1 + (i % 2),
                "user": { "username": "sample.user" },
            } })
        })
        .collect();
    let page_info = match cursor {
        Some(c) => serde_json::json!({ "end_cursor": c, "has_next_page": true }),
        None => serde_json::json!({ "end_cursor": null, "has_next_page": false }),
    };
    answer(
        200,
        &serde_json::json!({ "data": { "xig_user_by_username": {
            "polaris_ordered_timeline_connection": { "edges": edges, "page_info": page_info }
        } } })
        .to_string(),
    )
}

/// An answer to the signed-out tray query: highlights `ids`, more after `cursor` when it is given.
fn tray_answer(ids: &[&str], cursor: Option<&str>) -> Answer {
    let edges: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| serde_json::json!({ "node": { "id": format!("highlight:{id}"), "title": format!("H{id}") } }))
        .collect();
    let page_info = match cursor {
        Some(c) => serde_json::json!({ "end_cursor": c, "has_next_page": true }),
        None => serde_json::json!({ "has_next_page": false }),
    };
    answer(
        200,
        &serde_json::json!({ "data": { "xig_user_by_username": {
            "lox_highlights_connection": { "edges": edges, "page_info": page_info }
        } } })
        .to_string(),
    )
}

/// What Instagram answers a query sent with an id it no longer knows.
fn stale() -> Answer {
    answer(
        200,
        r#"{"errors":[{"message":"A server error missing_required_variable_value occured."}],"data":null}"#,
    )
}

/// One signed-out query the page sent.
#[derive(Debug, Clone)]
struct Query {
    name: String,
    doc_id: String,
    variables: Json,
}

impl Query {
    fn after(&self) -> String {
        match &self.variables {
            Json::Object(o) => match o.get("after") {
                Some(Json::String(after)) => after.clone(),
                _ => String::new(),
            },
            _ => String::new(),
        }
    }
}

type AnswerFn = Arc<dyn Fn(&Query) -> Result<Option<Answer>, String> + Send + Sync>;
type RescanFn = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Default)]
struct SignedOutRecord {
    queries: Vec<Query>,
    /// The token each query was sent with.
    cancels: Vec<Option<CancellationToken>>,
    rescans: usize,
    /// The posts query's id when the page was told to stop collecting.
    id_at_stop: Option<String>,
    /// The tray query's id then.
    tray_id_at_stop: Option<String>,
}

/// The profile as signed-out visitors see it; its signed-out queries go out only with a known id (as the real
/// page's do) and answer through `answer` (which fails as the page does when nothing comes back); `rescan` is what
/// fetching the page's scripts again finds.
#[derive(Clone)]
struct SignedOutPage {
    base: FakePage,
    ids: &'static OperationIds,
    answer: AnswerFn,
    rescan: RescanFn,
    record: Arc<Mutex<SignedOutRecord>>,
}

impl SignedOutPage {
    fn new(
        steps: Vec<Vec<String>>,
        s: &'static SignedOutState,
        answer: impl Fn(&Query) -> Result<Option<Answer>, String> + Send + Sync + 'static,
        rescan: RescanFn,
    ) -> Self {
        Self {
            base: profile_page(steps, vec![], None),
            ids: s.ids,
            answer: Arc::new(answer),
            rescan,
            record: Arc::default(),
        }
    }

    fn rec(&self) -> std::sync::MutexGuard<'_, SignedOutRecord> {
        self.record.lock().unwrap()
    }

    fn doc_ids(&self) -> Vec<String> {
        self.rec()
            .queries
            .iter()
            .map(|q| q.doc_id.clone())
            .collect()
    }
}

fn no_rescan() -> RescanFn {
    Arc::new(|| async {}.boxed())
}

/// A rescan that notes `script` as the page's scripts define it.
fn rescan_noting(ids: &'static OperationIds, script: String) -> RescanFn {
    Arc::new(move || {
        ids.note(&script);
        async {}.boxed()
    })
}

#[async_trait]
impl PageDriver for SignedOutPage {
    async fn load(&self, url: &str) -> Result<(), String> {
        self.base.load(url).await
    }
    async fn documents(&self) -> Vec<String> {
        self.base.documents().await
    }
    fn final_url(&self) -> String {
        self.base.final_url()
    }
    async fn scroll_to_end(&self) {
        self.base.scroll_to_end().await;
    }
    fn close(&self) {
        self.base.close();
    }
}

#[async_trait]
impl TaggedDriver for SignedOutPage {
    async fn resend(&self, cursor: &str) -> Result<Option<Answer>, SavedError> {
        self.base.resend(cursor).await
    }
    fn stop_collecting(&self) {
        {
            let mut r = self.rec();
            r.id_at_stop = self.ids.get(SIGNED_OUT_POSTS_QUERY);
            r.tray_id_at_stop = self.ids.get(SIGNED_OUT_TRAY_QUERY);
        }
        self.base.stop_collecting();
    }
    fn usertags_answers(&self) -> Vec<String> {
        self.base.usertags_answers()
    }
}

#[async_trait]
impl ProfileDriver for SignedOutPage {
    async fn signed_out_query(
        &self,
        name: &str,
        variables: &Json,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<Answer>, String> {
        let Some(doc_id) = self.ids.get(name) else {
            return Ok(None);
        };
        let query = Query {
            name: name.into(),
            doc_id,
            variables: variables.clone(),
        };
        {
            let mut r = self.rec();
            r.queries.push(query.clone());
            r.cancels.push(cancel.cloned());
        }
        (self.answer)(&query)
    }

    async fn rescan_scripts(&self) {
        self.rec().rescans += 1;
        (self.rescan)().await;
    }
}

/// Posts after each cursor: c1 → c2 → c3 → the end.
fn by_cursor(q: &Query) -> Result<Option<Answer>, String> {
    Ok(match q.after().as_str() {
        "c1" => Some(posts_answer(&["D01", "D02", "D03"], Some("c2"))),
        "c2" => Some(posts_answer(&["D04", "D05", "D06"], Some("c3"))),
        "c3" => Some(posts_answer(&["D07"], None)),
        _ => None,
    })
}

fn on(page: &SignedOutPage, s: &'static SignedOutState, w: Waits) -> ProfileFeed {
    feed_on(Arc::new(page.clone()), s, w)
}

async fn until(done: impl Fn() -> bool) {
    while !done() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn signed_out_pages_to_the_profiles_end_with_instagrams_own_signed_out_query() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let page = SignedOutPage::new(vec![logged_out()], s, by_cursor, no_rescan());
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    assert!(f.limited());
    let mut seen: Vec<Vec<String>> = Vec::new();
    let mut cursor = f.page(None, None).await.unwrap().next;
    while let Some(at) = cursor {
        let next = f.page(Some(&at), None).await.unwrap();
        seen.push(codes(&next).into_iter().map(String::from).collect());
        assert!(
            next.posts
                .iter()
                .all(|p| p.unread == Some(true) && p.items.is_empty())
        );
        cursor = next.next;
    }
    assert_eq!(
        seen,
        [
            vec!["D01", "D02", "D03"],
            vec!["D04", "D05", "D06"],
            vec!["D07"]
        ]
    );
    let r = page.rec();
    assert_eq!(
        r.queries
            .iter()
            .map(|q| (q.name.as_str(), q.doc_id.as_str()))
            .collect::<Vec<_>>(),
        [(SIGNED_OUT_POSTS_QUERY, "111"); 3]
    );
    assert_eq!(
        stringify(&r.queries[0].variables),
        r#"{"after":"c1","first":12,"username":"sample.user","__relay_internal__pv__PolarisSEOIsCrawlerrelayprovider":false}"#
    );
    assert_eq!(
        r.queries.iter().map(Query::after).collect::<Vec<_>>(),
        ["c1", "c2", "c3"]
    );
    assert_eq!(r.rescans, 0);
    // signed out, the page's own posts request isn't used
    assert_eq!(page.base.record().scrolls, 0);
    assert!(page.base.record().cursors.is_empty());
}

#[tokio::test(start_paused = true)]
async fn signed_out_waits_for_the_profiles_timeline_when_the_page_holds_the_profile_before_its_posts()
 {
    let s = state();
    let page = SignedOutPage::new(
        vec![logged_out()[..2].to_vec(), logged_out()],
        s,
        by_cursor,
        no_rescan(),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    let first = f.page(None, None).await.unwrap();
    assert_eq!(codes(&first), ["C0001", "C0002", "C0003"]);
    assert_eq!(first.next.as_deref(), Some("c1"));
}

#[tokio::test(start_paused = true)]
async fn signed_out_waits_a_little_for_the_posts_querys_id_before_it_stops_reading_the_pages_scripts()
 {
    let s = state();
    let page = SignedOutPage::new(vec![logged_out()], s, by_cursor, no_rescan());
    let f = on(
        &page,
        s,
        Waits {
            op_wait: 2000,
            ..WAITS
        },
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    });
    f.profile().await.unwrap();
    assert_eq!(page.rec().id_at_stop.as_deref(), Some("111"));
    assert_eq!(
        f.page(Some("c1"), None).await.unwrap().next.as_deref(),
        Some("c2")
    );
}

#[tokio::test(start_paused = true)]
async fn signed_out_goes_on_without_the_id_when_it_doesnt_come_and_doesnt_wait_for_it_when_there_are_no_more_posts()
 {
    let s = state();
    let slow = SignedOutPage::new(vec![logged_out()], s, by_cursor, no_rescan());
    let started = Instant::now();
    on(
        &slow,
        s,
        Waits {
            op_wait: 100,
            ..WAITS
        },
    )
    .profile()
    .await
    .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(90));
    assert!(slow.base.record().stopped);
    assert_eq!(slow.rec().id_at_stop, None);

    let done = SignedOutPage::new(vec![one_page()], s, by_cursor, no_rescan());
    let started = Instant::now();
    let f = on(
        &done,
        s,
        Waits {
            op_wait: 5000,
            ..WAITS
        },
    );
    f.profile().await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(2000));
    assert_eq!(f.page(None, None).await.unwrap().next, None);
}

#[tokio::test(start_paused = true)]
async fn signed_out_learns_a_stale_id_again_once_from_the_pages_scripts_and_tries_once_more() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let page = SignedOutPage::new(
        vec![logged_out()],
        s,
        |q| {
            if q.doc_id == "222" {
                by_cursor(q)
            } else {
                Ok(Some(stale()))
            }
        },
        rescan_noting(s.ids, defines(SIGNED_OUT_POSTS_QUERY, "222")),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(
        codes(&f.page(Some("c1"), None).await.unwrap()),
        ["D01", "D02", "D03"]
    );
    assert_eq!(page.rec().rescans, 1);
    assert_eq!(page.doc_ids(), ["111", "222"]);
}

#[tokio::test(start_paused = true)]
async fn signed_out_finds_an_id_it_never_saw_in_the_pages_scripts() {
    let s = state();
    let page = SignedOutPage::new(
        vec![logged_out()],
        s,
        by_cursor,
        rescan_noting(s.ids, defines(SIGNED_OUT_POSTS_QUERY, "222")),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(
        f.page(Some("c1"), None).await.unwrap().next.as_deref(),
        Some("c2")
    );
    assert_eq!(page.rec().rescans, 1);
}

#[tokio::test(start_paused = true)]
async fn signed_out_says_instagram_changed_its_page_when_the_id_stays_stale_and_rescans_only_once()
{
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let page = SignedOutPage::new(
        vec![logged_out()],
        s,
        |_| Ok(Some(stale())),
        rescan_noting(s.ids, defines(SIGNED_OUT_POSTS_QUERY, "111")),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(message_of(f.page(Some("c1"), None).await), STALE_SIGNED_OUT);
    assert_eq!(page.rec().rescans, 1);
    assert_eq!(page.rec().queries.len(), 2);
    assert_eq!(message_of(f.page(Some("c1"), None).await), STALE_SIGNED_OUT);
    assert_eq!(page.rec().rescans, 1);
    assert_eq!(s.ids.get(SIGNED_OUT_POSTS_QUERY), None);
}

#[tokio::test(start_paused = true)]
async fn signed_out_passes_instagrams_push_back_on_a_signed_out_query_on_keeping_the_id() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let page = SignedOutPage::new(
        vec![logged_out()],
        s,
        |_| Ok(Some(answer(429, ""))),
        no_rescan(),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(kind_of(f.page(Some("c1"), None).await), Some(RateLimited));
    assert_eq!(page.rec().rescans, 0);
    assert_eq!(s.ids.get(SIGNED_OUT_POSTS_QUERY).as_deref(), Some("111"));
}

#[tokio::test(start_paused = true)]
async fn signed_out_keeps_the_id_and_says_instagram_didnt_answer_when_a_query_fails_on_the_way_or_takes_too_long()
 {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let page = SignedOutPage::new(
        vec![logged_out()],
        s,
        |_| Err(NO_ANSWER.to_string()),
        no_rescan(),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(message_of(f.page(Some("c1"), None).await), NO_ANSWER);
    assert_eq!(page.rec().rescans, 0);
    assert_eq!(page.rec().queries.len(), 1);
    assert_eq!(s.ids.get(SIGNED_OUT_POSTS_QUERY).as_deref(), Some("111"));
}

#[tokio::test(start_paused = true)]
async fn signed_out_tries_a_newer_id_another_page_noted_meanwhile_at_once_keeping_it() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let ids = s.ids;
    let page = SignedOutPage::new(
        vec![logged_out()],
        s,
        move |q| {
            if q.doc_id == "222" {
                return by_cursor(q);
            }
            // another profile's page notes a fresh id while this stale one is on its way
            ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "222"));
            Ok(Some(stale()))
        },
        no_rescan(),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(
        f.page(Some("c1"), None).await.unwrap().next.as_deref(),
        Some("c2")
    );
    assert_eq!(page.rec().rescans, 0);
    assert_eq!(page.doc_ids(), ["111", "222"]);
    assert_eq!(s.ids.get(SIGNED_OUT_POSTS_QUERY).as_deref(), Some("222"));
}

/// A look through the scripts that takes 20 ms, then finds `id`.
fn slow_rescan(ids: &'static OperationIds, id: &'static str) -> RescanFn {
    Arc::new(move || {
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            ids.note(&defines(SIGNED_OUT_POSTS_QUERY, id));
        }
        .boxed()
    })
}

fn stale_but_222(q: &Query) -> Result<Option<Answer>, String> {
    if q.doc_id == "222" {
        by_cursor(q)
    } else {
        Ok(Some(stale()))
    }
}

#[tokio::test(start_paused = true)]
async fn signed_out_lets_two_pages_that_meet_a_stale_id_share_one_look_through_the_pages_scripts() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let page = SignedOutPage::new(
        vec![logged_out()],
        s,
        stale_but_222,
        slow_rescan(s.ids, "222"),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    let (a, b) = tokio::join!(f.page(Some("c1"), None), f.page(Some("c2"), None));
    assert_eq!(
        [a.unwrap().next, b.unwrap().next],
        [Some("c2".to_string()), Some("c3".to_string())]
    );
    assert_eq!(page.rec().rescans, 1);
}

#[tokio::test(start_paused = true)]
async fn signed_out_lets_a_second_profiles_page_that_meets_a_stale_id_wait_for_the_look_the_first_one_is_taking_through_its_scripts()
 {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    // the app looks through a page's scripts once per run: a later look finds nothing, as the real page's does
    let looked = Arc::new(Mutex::new(false));
    let ids = s.ids;
    let look: RescanFn = Arc::new(move || {
        let looked = looked.clone();
        async move {
            if std::mem::replace(&mut *looked.lock().unwrap(), true) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "222"));
        }
        .boxed()
    });
    let a = SignedOutPage::new(vec![logged_out()], s, stale_but_222, look.clone());
    let b = SignedOutPage::new(vec![logged_out()], s, stale_but_222, look);
    let (fa, fb) = (on(&a, s, WAITS), on(&b, s, WAITS));
    let (la, lb) = tokio::join!(fa.profile(), fb.profile());
    la.unwrap();
    lb.unwrap();
    let (pa, pb) = tokio::join!(fa.page(Some("c1"), None), fb.page(Some("c2"), None));
    assert_eq!(
        [pa.unwrap().next, pb.unwrap().next],
        [Some("c2".to_string()), Some("c3".to_string())]
    );
    assert_eq!(a.rec().rescans + b.rec().rescans, 1);
}

#[tokio::test(start_paused = true)]
async fn signed_out_stops_a_called_off_read_nothing_is_sent_and_no_retry_follows_the_look_through_the_scripts()
 {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let before = SignedOutPage::new(vec![logged_out()], s, by_cursor, no_rescan());
    let f = on(&before, s, WAITS);
    f.profile().await.unwrap();
    let off = CancellationToken::new();
    off.cancel();
    assert_eq!(
        message_of(f.page(Some("c1"), Some(&off)).await),
        "Cancelled."
    );
    assert!(before.rec().queries.is_empty());

    let release = Arc::new(tokio::sync::Notify::new());
    let during = SignedOutPage::new(vec![logged_out()], s, |_| Ok(Some(stale())), {
        let release = release.clone();
        Arc::new(move || {
            let release = release.clone();
            async move { release.notified().await }.boxed()
        })
    });
    let g = on(&during, s, WAITS);
    g.profile().await.unwrap();
    let stop = CancellationToken::new();
    let (read, ()) = tokio::join!(g.page(Some("c1"), Some(&stop)), async {
        until(|| during.rec().rescans == 1).await;
        // the query went out with the read's own token: calling it off there calls off the read (a child token,
        // or another, wouldn't reach `stop`)
        let sent = during.rec().cancels[0].clone().expect("a token");
        assert!(!sent.is_cancelled());
        sent.cancel();
        assert!(stop.is_cancelled());
    });
    assert_eq!(message_of(read), "Cancelled.");
    assert_eq!(during.rec().queries.len(), 1);
    release.notify_one();
}

#[tokio::test(start_paused = true)]
async fn signed_out_a_called_off_read_leaves_the_look_through_the_scripts_running_for_the_next() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let release = Arc::new(tokio::sync::Notify::new());
    let ids = s.ids;
    let page = SignedOutPage::new(vec![logged_out()], s, stale_but_222, {
        let release = release.clone();
        Arc::new(move || {
            let release = release.clone();
            async move {
                release.notified().await;
                ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "222"));
            }
            .boxed()
        })
    });
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    let stop = CancellationToken::new();
    let (read, ()) = tokio::join!(f.page(Some("c1"), Some(&stop)), async {
        until(|| page.rec().rescans == 1).await;
        stop.cancel();
    });
    assert_eq!(message_of(read), "Cancelled.");
    // the look goes on without the read that began it, and another read waits for it instead of looking again
    release.notify_one();
    assert_eq!(
        f.page(Some("c1"), None).await.unwrap().next.as_deref(),
        Some("c2")
    );
    assert_eq!(page.rec().rescans, 1);
}

#[tokio::test(start_paused = true)]
async fn signed_out_a_look_through_the_scripts_that_fails_ends_and_the_next_feed_looks_again() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let broken = SignedOutPage::new(
        vec![logged_out()],
        s,
        stale_but_222,
        Arc::new(|| async { panic!("the look through the scripts broke") }.boxed()),
    );
    let f = on(&broken, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(message_of(f.page(Some("c1"), None).await), STALE_SIGNED_OUT);
    assert_eq!(broken.rec().rescans, 1);
    // the failed look is over: another feed that meets a stale id looks again
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let next = SignedOutPage::new(
        vec![logged_out()],
        s,
        stale_but_222,
        rescan_noting(s.ids, defines(SIGNED_OUT_POSTS_QUERY, "222")),
    );
    let g = on(&next, s, WAITS);
    g.profile().await.unwrap();
    assert_eq!(
        g.page(Some("c1"), None).await.unwrap().next.as_deref(),
        Some("c2")
    );
    assert_eq!(next.rec().rescans, 1);
}

#[tokio::test(start_paused = true)]
async fn signed_out_pages_the_highlights_tray_with_instagrams_signed_out_tray_query() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_TRAY_QUERY, "333"));
    let page = SignedOutPage::new(
        vec![long_tray()],
        s,
        |q| {
            Ok(match q.after().as_str() {
                "t1" => Some(tray_answer(
                    &["17900000000000010", "17900000000000011"],
                    Some("t2"),
                )),
                "t2" => Some(tray_answer(&["17900000000000012"], None)),
                _ => None,
            })
        },
        no_rescan(),
    );
    let f = on(&page, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(titles(&f), ["Summer", "Winter"]);
    assert_eq!(f.tray_cursor().as_deref(), Some("t1"));
    let ids = |found: Option<Vec<turbodl_core::instagram::profile::Highlight>>| {
        found.map(|h| h.into_iter().map(|h| h.id).collect::<Vec<_>>())
    };
    assert_eq!(
        ids(f.more_highlights(None).await.unwrap()),
        Some(vec![
            "17900000000000010".to_string(),
            "17900000000000011".to_string()
        ])
    );
    assert_eq!(f.tray_cursor().as_deref(), Some("t2"));
    assert_eq!(
        ids(f.more_highlights(None).await.unwrap()),
        Some(vec!["17900000000000012".to_string()])
    );
    assert_eq!(f.tray_cursor(), None);
    assert_eq!(ids(f.more_highlights(None).await.unwrap()), None);
    // the tray read so far stays on the feed
    assert_eq!(f.highlights().len(), 5);
    let r = page.rec();
    assert_eq!(
        r.queries
            .iter()
            .map(|q| (q.name.as_str(), q.doc_id.as_str()))
            .collect::<Vec<_>>(),
        [(SIGNED_OUT_TRAY_QUERY, "333"); 2]
    );
    assert_eq!(
        stringify(&r.queries[0].variables),
        r#"{"after":"t1","first":12,"id":"5100000000000000001"}"#
    );
}

#[tokio::test(start_paused = true)]
async fn signed_out_waits_a_little_for_the_tray_querys_id_too_when_the_tray_has_more() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    let page = SignedOutPage::new(vec![long_tray()], s, |_| Ok(None), no_rescan());
    let f = on(
        &page,
        s,
        Waits {
            op_wait: 2000,
            ..WAITS
        },
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        s.ids.note(&defines(SIGNED_OUT_TRAY_QUERY, "333"));
    });
    f.profile().await.unwrap();
    let r = page.rec();
    assert_eq!(
        [r.id_at_stop.as_deref(), r.tray_id_at_stop.as_deref()],
        [Some("111"), Some("333")]
    );
}

#[tokio::test(start_paused = true)]
async fn signed_out_learns_a_stale_or_unknown_tray_id_again_once_and_says_so_when_it_stays_stale() {
    let s = state();
    s.ids.note(&defines(SIGNED_OUT_TRAY_QUERY, "333"));
    let learns = SignedOutPage::new(
        vec![long_tray()],
        s,
        |q| {
            if q.doc_id != "444" {
                return Ok(Some(stale()));
            }
            Ok((q.after() == "t1").then(|| tray_answer(&["17900000000000010"], None)))
        },
        rescan_noting(s.ids, defines(SIGNED_OUT_TRAY_QUERY, "444")),
    );
    let f = on(&learns, s, WAITS);
    f.profile().await.unwrap();
    assert_eq!(
        f.more_highlights(None)
            .await
            .unwrap()
            .map(|h| h.into_iter().map(|h| h.id).collect::<Vec<_>>()),
        Some(vec!["17900000000000010".to_string()])
    );
    assert_eq!(learns.rec().rescans, 1);
    assert_eq!(learns.doc_ids(), ["333", "444"]);

    s.ids.forget(SIGNED_OUT_TRAY_QUERY, None);
    let stale_page = SignedOutPage::new(
        vec![long_tray()],
        s,
        |_| Ok(Some(stale())),
        rescan_noting(s.ids, defines(SIGNED_OUT_TRAY_QUERY, "333")),
    );
    let g = on(&stale_page, s, WAITS);
    g.profile().await.unwrap();
    assert_eq!(
        message_of(g.more_highlights(None).await),
        STALE_SIGNED_OUT_TRAY
    );
    assert_eq!(stale_page.rec().rescans, 1);
    assert_eq!(g.tray_cursor().as_deref(), Some("t1"));
}

#[tokio::test(start_paused = true)]
async fn signed_out_has_no_more_highlights_when_the_tray_ends_on_the_page_nor_signed_in() {
    let s = state();
    let out = on(
        &SignedOutPage::new(vec![logged_out()], s, |_| Ok(None), no_rescan()),
        s,
        WAITS,
    );
    out.profile().await.unwrap();
    assert_eq!(out.tray_cursor(), None);
    assert_eq!(out.more_highlights(None).await.unwrap(), None);
    let signed_in = feed(&profile_page(vec![documents()], vec![], None), WAITS);
    signed_in.profile().await.unwrap();
    assert_eq!(signed_in.tray_cursor(), None);
    assert_eq!(signed_in.more_highlights(None).await.unwrap(), None);
}

#[test]
fn the_process_wide_state_uses_the_apps_one_id_store() {
    let shared = turbodl_core::instagram::profile_feed::signed_out_state();
    assert!(std::ptr::eq(
        shared.ids,
        turbodl_core::instagram::signed_out::operation_ids()
    ));
    assert!(std::ptr::eq(
        ProfileFeedOptions::default().signed_out,
        shared
    ));
}

#[tokio::test(start_paused = true)]
async fn says_why_when_the_page_fails_during_the_last_look() {
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        load_error: Some("The browser didn't start in time.".into()),
        load_ends_at_look: Some(1),
        ..FakeScript::default()
    });
    let f = feed(
        &page,
        Waits {
            first_load: 0,
            ..WAITS
        },
    );
    assert_eq!(
        message_of(f.profile().await),
        "The browser didn't start in time."
    );
    assert_eq!(page.record().looks, 1);
}
