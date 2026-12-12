//! A profile's tagged posts, page by page (TS `apps/desktop/test/instagram/tagged-feed.test.ts`).

use std::sync::{Arc, Mutex};

use turbodl_core::instagram::backup::SourceError;
use turbodl_core::instagram::driver::Answer;
use turbodl_core::instagram::fake_page::{FakePage, FakeScript};
use turbodl_core::instagram::reading::Report;
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind};
use turbodl_core::instagram::tagged_feed::{TaggedFeed, TaggedFeedOptions, TaggedSource};

const GRAPHQL: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-tagged-graphql.json"
);
const REST: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-tagged-rest.json");

use SavedErrorKind::{BadAnswer, RateLimited, SignedOut};

fn ok(text: &str) -> Result<Option<Answer>, SavedError> {
    Ok(Some(Answer {
        status: 200,
        text: text.into(),
    }))
}

/// A tagged page whose documents come in steps, one per look (the last stays), and whose re-sends answer in turn.
fn tagged_page(
    steps: Vec<Vec<String>>,
    resends: Vec<Result<Option<Answer>, SavedError>>,
) -> FakePage {
    FakePage::new(FakeScript {
        steps,
        resends,
        ..FakeScript::default()
    })
}

fn one(document: &str) -> Vec<Vec<String>> {
    vec![vec![document.to_string()]]
}

fn options() -> TaggedFeedOptions {
    TaggedFeedOptions {
        poll: 5,
        first_load: 2000,
        request_wait: 200,
        ..TaggedFeedOptions::default()
    }
}

fn feed(page: &FakePage, o: TaggedFeedOptions) -> TaggedFeed {
    TaggedFeed::new(Arc::new(page.clone()), "someone", o)
}

/// What a report hook got: the address and the documents.
type Reports = Arc<Mutex<Vec<(String, Vec<String>)>>>;

fn reporting() -> (Reports, Report) {
    let reports: Reports = Arc::default();
    let hook: Report = {
        let reports = reports.clone();
        Arc::new(move |url: &str, documents: &[String]| {
            reports
                .lock()
                .unwrap()
                .push((url.to_string(), documents.to_vec()));
        })
    };
    (reports, hook)
}

fn failure<T>(result: Result<T, SavedError>) -> Option<SavedErrorKind> {
    result.err().map(|e| e.kind)
}

/// The push-back a load's error is, if it is one.
fn load_failure(result: Result<(), SourceError>) -> Option<SavedErrorKind> {
    result
        .err()
        .and_then(|e| e.downcast_ref::<SavedError>().map(|s| s.kind))
}

fn codes(page: &turbodl_core::instagram::saved::SavedPage) -> Vec<&str> {
    page.posts
        .iter()
        .map(|p| p.code.as_deref().unwrap_or(""))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn loads_the_tagged_page_and_gives_the_posts_it_loaded_then_keeps_no_more_of_the_pages_answers()
 {
    let page = tagged_page(one(GRAPHQL), vec![]);
    let f = feed(&page, options());
    f.load().await.unwrap();
    assert_eq!(
        page.record().loads,
        ["https://www.instagram.com/someone/tagged/"]
    );
    let first = f.page(None, None).await.unwrap();
    assert_eq!(codes(&first), ["T1carOUS", "T2vidEO"]);
    assert_eq!(first.next.as_deref(), Some("QVFDtagged-next"));
    assert!(page.record().stopped);
}

#[tokio::test(start_paused = true)]
async fn reads_the_next_posts_by_sending_the_pages_own_request_again() {
    let page = tagged_page(one(GRAPHQL), vec![ok(REST)]);
    let f = feed(&page, options());
    f.load().await.unwrap();
    let next = f.page(Some("QVFDtagged-next"), None).await.unwrap();
    assert_eq!(page.record().cursors, ["QVFDtagged-next"]);
    assert_eq!(codes(&next), ["T1carOUS", "T2vidEO"]);
    assert_eq!(next.next.as_deref(), Some("3400000000000000002_501"));
    assert_eq!(page.record().scrolls, 0);
}

#[tokio::test(start_paused = true)]
async fn reads_a_first_page_the_page_fetched_as_the_rest_feed_from_the_usertags_address() {
    let page = FakePage::new(FakeScript {
        steps: one(REST),
        usertags: vec![REST.into()],
        ..FakeScript::default()
    });
    let f = feed(&page, options());
    f.load().await.unwrap();
    let first = f.page(None, None).await.unwrap();
    assert_eq!(first.posts.len(), 2);
    assert_eq!(first.next.as_deref(), Some("3400000000000000002_501"));
}

#[tokio::test(start_paused = true)]
async fn doesnt_take_a_rest_shaped_answer_from_another_address_for_the_tagged_posts() {
    let (reports, report) = reporting();
    let f = feed(
        &tagged_page(one(REST), vec![]),
        TaggedFeedOptions {
            first_load: 100,
            report: Some(report),
            ..options()
        },
    );
    assert_eq!(load_failure(f.load().await), Some(BadAnswer));
    let documents: Vec<Vec<String>> = reports
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.1.clone())
        .collect();
    assert_eq!(documents, [[REST.to_string()]]);
}

#[tokio::test(start_paused = true)]
async fn waits_for_the_pages_answers_while_it_loads() {
    let page = tagged_page(
        vec![
            vec![],
            vec![r#"{"unrelated":true}"#.into()],
            vec![GRAPHQL.into()],
        ],
        vec![],
    );
    feed(&page, options()).load().await.unwrap();
    assert_eq!(page.record().looks, 3);
}

#[tokio::test(start_paused = true)]
async fn loads_the_page_once() {
    let page = tagged_page(one(GRAPHQL), vec![]);
    let f = feed(&page, options());
    let (a, b) = tokio::join!(f.load(), f.load());
    a.unwrap();
    b.unwrap();
    f.load().await.unwrap();
    assert_eq!(page.record().loads.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failed_load_may_be_tried_again() {
    let page = tagged_page(one(r#"{"unrelated":true}"#), vec![]);
    let f = feed(
        &page,
        TaggedFeedOptions {
            first_load: 100,
            ..options()
        },
    );
    let (a, b) = tokio::join!(f.load(), f.load());
    assert_eq!(
        [load_failure(a), load_failure(b)],
        [Some(BadAnswer), Some(BadAnswer)]
    );
    assert_eq!(page.record().loads.len(), 1);
    assert_eq!(load_failure(f.load().await), Some(BadAnswer));
    assert_eq!(page.record().loads.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn loads_from_the_stand_in_site_when_given_one() {
    let page = tagged_page(one(GRAPHQL), vec![]);
    TaggedFeed::new(
        Arc::new(page.clone()),
        "some.one",
        TaggedFeedOptions {
            poll: 5,
            site: "http://127.0.0.1:4567".into(),
            ..TaggedFeedOptions::default()
        },
    )
    .load()
    .await
    .unwrap();
    assert_eq!(
        page.record().loads,
        ["http://127.0.0.1:4567/some.one/tagged/"]
    );
}

#[tokio::test(start_paused = true)]
async fn answers_signed_out_for_instagrams_sign_in_page() {
    let (reports, report) = reporting();
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        lands_on: Some(
            "https://www.instagram.com/accounts/login/?next=%2Fsomeone%2Ftagged%2F".into(),
        ),
        ..FakeScript::default()
    });
    let f = feed(
        &page,
        TaggedFeedOptions {
            report: Some(report),
            ..options()
        },
    );
    assert_eq!(load_failure(f.load().await), Some(SignedOut));
    assert!(reports.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn reports_a_page_that_shows_only_the_profile_as_everyone_sees_it_as_any_page_it_cant_read() {
    let everyone =
        serde_json::json!({ "data": { "xig_user_by_igid_v2": { "username": "someone" } } })
            .to_string();
    let (reports, report) = reporting();
    let f = feed(
        &tagged_page(one(&everyone), vec![]),
        TaggedFeedOptions {
            first_load: 100,
            report: Some(report),
            ..options()
        },
    );
    assert_eq!(load_failure(f.load().await), Some(BadAnswer));
    let documents: Vec<Vec<String>> = reports
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.1.clone())
        .collect();
    assert_eq!(documents, [[everyone]]);
}

#[tokio::test(start_paused = true)]
async fn reports_what_the_page_held_and_says_it_cant_read_it_when_nothing_readable_comes_in_time() {
    let (reports, report) = reporting();
    let page = tagged_page(one(r#"{"unrelated":true}"#), vec![]);
    let f = feed(
        &page,
        TaggedFeedOptions {
            first_load: 100,
            report: Some(report),
            ..options()
        },
    );
    assert_eq!(load_failure(f.load().await), Some(BadAnswer));
    assert_eq!(
        *reports.lock().unwrap(),
        [(
            "https://www.instagram.com/someone/tagged/".to_string(),
            vec![r#"{"unrelated":true}"#.to_string()]
        )]
    );
    assert!(!page.record().stopped);
}

#[tokio::test(start_paused = true)]
async fn has_no_page_before_it_has_loaded() {
    let f = feed(&tagged_page(one(GRAPHQL), vec![]), options());
    assert_eq!(failure(f.page(None, None).await), Some(BadAnswer));
}

#[tokio::test(start_paused = true)]
async fn scrolls_once_and_waits_for_the_page_to_make_its_own_request_first() {
    let page = tagged_page(one(GRAPHQL), vec![Ok(None), Ok(None), ok(REST)]);
    let f = feed(&page, options());
    f.load().await.unwrap();
    assert_eq!(
        f.page(Some("QVFDtagged-next"), None)
            .await
            .unwrap()
            .posts
            .len(),
        2
    );
    assert_eq!(page.record().scrolls, 1);
    assert_eq!(
        page.record().cursors,
        ["QVFDtagged-next", "QVFDtagged-next", "QVFDtagged-next"]
    );
}

#[tokio::test(start_paused = true)]
async fn says_it_cant_read_on_when_the_page_never_makes_a_request_of_its_own() {
    let f = feed(
        &tagged_page(one(GRAPHQL), vec![Ok(None)]),
        TaggedFeedOptions {
            request_wait: 100,
            ..options()
        },
    );
    f.load().await.unwrap();
    assert_eq!(
        failure(f.page(Some("QVFDtagged-next"), None).await),
        Some(BadAnswer)
    );
}

#[tokio::test(start_paused = true)]
async fn passes_instagrams_push_back_on_a_re_sent_request_on() {
    let f = feed(
        &tagged_page(
            one(GRAPHQL),
            vec![Ok(Some(Answer {
                status: 429,
                text: String::new(),
            }))],
        ),
        options(),
    );
    f.load().await.unwrap();
    assert_eq!(
        failure(f.page(Some("QVFDtagged-next"), None).await),
        Some(RateLimited)
    );
}

#[tokio::test(start_paused = true)]
async fn closes_its_page() {
    let page = tagged_page(one(GRAPHQL), vec![]);
    feed(&page, options()).close();
    assert!(page.record().closed);
}

#[tokio::test(start_paused = true)]
async fn works_as_a_tagged_source() {
    let page = tagged_page(one(GRAPHQL), vec![]);
    let source: Box<dyn TaggedSource> = Box::new(feed(&page, options()));
    source.load().await.unwrap();
    assert_eq!(source.page(None, None).await.unwrap().posts.len(), 2);
    source.close();
    assert!(page.record().closed);
}

#[tokio::test(start_paused = true)]
async fn says_why_when_the_page_cant_be_opened() {
    let (reports, report) = reporting();
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        load_error: Some("No Chrome or Edge was found.".into()),
        ..FakeScript::default()
    });
    let f = feed(
        &page,
        TaggedFeedOptions {
            report: Some(report),
            ..options()
        },
    );
    let started = tokio::time::Instant::now();
    let err = f.load().await.unwrap_err();
    assert!(started.elapsed() < std::time::Duration::from_millis(100));
    assert!(err.downcast_ref::<SavedError>().is_none());
    assert_eq!(err.to_string(), "No Chrome or Edge was found.");
    // nothing to dump: no page ever opened
    assert!(reports.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn says_why_when_the_page_fails_during_the_last_look_and_reports_nothing() {
    let (reports, report) = reporting();
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        load_error: Some("The browser didn't start in time.".into()),
        load_ends_at_look: Some(1),
        ..FakeScript::default()
    });
    let f = feed(
        &page,
        TaggedFeedOptions {
            first_load: 0,
            report: Some(report),
            ..options()
        },
    );
    let err = f.load().await.unwrap_err();
    assert!(err.downcast_ref::<SavedError>().is_none());
    assert_eq!(err.to_string(), "The browser didn't start in time.");
    assert_eq!(page.record().looks, 1);
    assert!(reports.lock().unwrap().is_empty());
}
