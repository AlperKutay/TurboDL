//! Reading a post, story or highlight from its page (TS `apps/desktop/test/instagram/finder.test.ts`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::driver::PageDriver;
use turbodl_core::instagram::fake_page::{FakePage, FakeScript};
use turbodl_core::instagram::finder::{FindOutcome, FinderOptions, InstagramFinder, page_for};
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::PostDetails;
use turbodl_core::instagram::reading::Report;

const CAROUSEL: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-v1-carousel.json");
const HIGHLIGHT_SHARE: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-highlight-share.json"
);
const STORY_REEL: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-story-reel.json");

/// A page whose documents come in steps, one per look; the last step stays.
fn page(steps: Vec<Vec<String>>) -> FakePage {
    FakePage::new(FakeScript {
        steps,
        ..FakeScript::default()
    })
}

/// The same, landing on `at` (Instagram's sign-in or check page).
fn landing(at: &str) -> FakePage {
    FakePage::new(FakeScript {
        steps: vec![vec![]],
        lands_on: Some(at.into()),
        ..FakeScript::default()
    })
}

fn one(document: &str) -> Vec<Vec<String>> {
    vec![vec![document.to_string()]]
}

fn with(page: &FakePage, o: FinderOptions) -> InstagramFinder {
    let page = page.clone();
    InstagramFinder::new(
        Arc::new(move || Arc::new(page.clone()) as Arc<dyn PageDriver>),
        o,
    )
}

fn finder(page: &FakePage, report: Option<Report>) -> InstagramFinder {
    with(
        page,
        FinderOptions {
            poll: 5,
            timeout: 150,
            report,
            ..FinderOptions::default()
        },
    )
}

fn signed_out(page: &FakePage) -> InstagramFinder {
    with(
        page,
        FinderOptions {
            poll: 5,
            timeout: 150,
            signed_in: false,
            ..FinderOptions::default()
        },
    )
}

fn post() -> InstagramLink {
    InstagramLink::Post {
        code: "C1abcDEF".into(),
    }
}

fn items_of(outcome: &FindOutcome) -> Vec<String> {
    match outcome {
        FindOutcome::Items { items, .. } => items
            .iter()
            .map(|i| i.url.rsplit('/').next().unwrap_or("").to_string())
            .collect(),
        other => panic!("no items: {other:?}"),
    }
}

fn signed_out_at(at: Option<&str>) -> FindOutcome {
    FindOutcome::SignedOut {
        at: at.map(String::from),
    }
}

#[tokio::test(start_paused = true)]
async fn reads_a_post_from_its_page() {
    let page = page(one(CAROUSEL));
    let outcome = finder(&page, None).find(&post(), None).await;
    assert_eq!(items_of(&outcome).len(), 3);
    assert_eq!(
        page.record().loads,
        ["https://www.instagram.com/p/C1abcDEF/"]
    );
}

#[tokio::test(start_paused = true)]
async fn reads_a_posts_details_along_with_its_items() {
    let post_json = serde_json::json!({
        "data": { "media": {
            "code": "C1abcDEF",
            "pk": "3300000000000000001",
            "taken_at": 1790000400,
            "caption": { "text": "A caption" },
            "user": { "username": "someone" },
            "usertags": { "in": [{ "user": { "username": "friend_one" } }] },
            "image_versions2": { "candidates": [{ "width": 1080, "height": 1350, "url": "https://scontent.cdninstagram.example/v/t51/photo_1080.jpg" }] },
        } }
    });
    let outcome = finder(&page(one(&post_json.to_string())), None)
        .find(&post(), None)
        .await;
    let FindOutcome::Items { details, .. } = outcome else {
        panic!("no items: {outcome:?}");
    };
    assert_eq!(
        details,
        Some(PostDetails {
            taken_at: Some(1790000400),
            caption: Some("A caption".into()),
            owner: Some("someone".into()),
            tagged_users: vec!["friend_one".into()],
            pinned: None,
        })
    );
    // stories and highlights carry none
    let highlight = finder(&page(one(HIGHLIGHT_SHARE)), None)
        .find(
            &InstagramLink::Highlight {
                id: "17900000000000003".into(),
            },
            None,
        )
        .await;
    assert!(matches!(
        highlight,
        FindOutcome::Items { details: None, .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn waits_for_the_pages_documents() {
    let page = page(vec![vec![], vec![], vec![CAROUSEL.to_string()]]);
    let outcome = finder(&page, None).find(&post(), None).await;
    assert_eq!(items_of(&outcome).len(), 3);
    assert_eq!(page.record().looks, 3);
}

#[tokio::test(start_paused = true)]
async fn answers_sign_in_for_instagrams_sign_in_and_check_pages() {
    let login = "https://www.instagram.com/accounts/login/?next=%2Fp%2FC1abcDEF%2F";
    assert_eq!(
        finder(&landing(login), None).find(&post(), None).await,
        signed_out_at(None)
    );
    assert!(matches!(
        finder(&landing("https://www.instagram.com/challenge/xyz/"), None)
            .find(&post(), None)
            .await,
        FindOutcome::SignedOut { .. }
    ));
}

/// A report hook that keeps the addresses it got.
fn reporting() -> (Arc<Mutex<Vec<String>>>, Report) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let report: Report = {
        let seen = seen.clone();
        Arc::new(move |url: &str, _documents: &[String]| seen.lock().unwrap().push(url.into()))
    };
    (seen, report)
}

#[tokio::test(start_paused = true)]
async fn answers_nothing_when_the_page_shows_nothing_in_time_and_reports_what_it_saw() {
    let (seen, report) = reporting();
    let outcome = finder(&page(one(r#"{"unrelated":true}"#)), Some(report))
        .find(&post(), None)
        .await;
    assert_eq!(outcome, FindOutcome::Nothing);
    assert_eq!(
        *seen.lock().unwrap(),
        ["https://www.instagram.com/p/C1abcDEF/"]
    );
}

#[tokio::test(start_paused = true)]
async fn reads_a_highlight_from_its_own_page() {
    let page = page(one(HIGHLIGHT_SHARE));
    let outcome = finder(&page, None)
        .find(
            &InstagramLink::Highlight {
                id: "17900000000000003".into(),
            },
            None,
        )
        .await;
    assert_eq!(
        page.record().loads,
        ["https://www.instagram.com/stories/highlights/17900000000000003/"]
    );
    assert_eq!(items_of(&outcome), ["winter_one_1080.jpg"]);
}

#[tokio::test(start_paused = true)]
async fn reads_an_accounts_current_stories_from_its_stories_page() {
    let page = page(one(STORY_REEL));
    let outcome = finder(&page, None)
        .find(
            &InstagramLink::Story {
                username: "someone".into(),
                item: None,
            },
            None,
        )
        .await;
    assert_eq!(
        page.record().loads,
        ["https://www.instagram.com/stories/someone/"]
    );
    assert_eq!(
        items_of(&outcome),
        ["story_one.mp4?efg=a", "story_two_1080.jpg"]
    );
}

const GATED: &str =
    r#"{"data":{"xig_polaris_media":{"code":"C1abcDEF","if_not_gated_logged_out":null}}}"#;
const LOGGED_OUT: &str =
    r#"{"__type":"preloader","id":"adp_PolarisLoggedOutMediaQuery","result":{}}"#;

#[tokio::test(start_paused = true)]
async fn asks_to_sign_in_for_a_post_the_signed_out_page_hides_and_for_any_signed_out_page_that_shows_nothing()
 {
    assert_eq!(
        finder(&page(one(GATED)), None).find(&post(), None).await,
        signed_out_at(None)
    );
    assert_eq!(
        finder(&page(one(LOGGED_OUT)), None)
            .find(&post(), None)
            .await,
        signed_out_at(None)
    );
}

#[tokio::test(start_paused = true)]
async fn signed_out_tells_a_post_shown_only_to_signed_in_visitors_from_a_wall() {
    assert_eq!(
        signed_out(&page(one(GATED))).find(&post(), None).await,
        FindOutcome::SignInOnly
    );
}

#[tokio::test(start_paused = true)]
async fn signed_out_answers_nothing_for_a_logged_out_view_that_showed_nothing_in_time() {
    assert_eq!(
        signed_out(&page(one(LOGGED_OUT))).find(&post(), None).await,
        FindOutcome::Nothing
    );
}

#[tokio::test(start_paused = true)]
async fn signed_out_still_answers_signed_out_for_a_sign_in_or_check_page() {
    assert_eq!(
        signed_out(&landing(
            "https://www.instagram.com/accounts/login/?next=%2Fp%2FC1abcDEF%2F"
        ))
        .find(&post(), None)
        .await,
        signed_out_at(None)
    );
    let at = "https://www.instagram.com/challenge/xyz/";
    assert_eq!(
        signed_out(&landing(at)).find(&post(), None).await,
        signed_out_at(Some(at))
    );
}

#[tokio::test(start_paused = true)]
async fn signed_out_reads_a_public_post_as_before() {
    let outcome = signed_out(&page(one(CAROUSEL))).find(&post(), None).await;
    assert!(matches!(outcome, FindOutcome::Items { .. }));
}

#[tokio::test(start_paused = true)]
async fn keeps_where_instagrams_check_page_is_for_the_sign_in_window_to_open() {
    let at = "https://www.instagram.com/challenge/xyz/";
    assert_eq!(
        finder(&landing(at), None).find(&post(), None).await,
        signed_out_at(Some(at))
    );
}

#[tokio::test(start_paused = true)]
async fn gives_up_in_time_even_when_the_page_never_finishes_loading() {
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        load_hangs: true,
        ..FakeScript::default()
    });
    let started = Instant::now();
    assert_eq!(
        finder(&page, None).find(&post(), None).await,
        FindOutcome::Nothing
    );
    assert!(started.elapsed() < Duration::from_millis(2000));
    assert!(page.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn says_why_when_the_window_cant_be_made() {
    let (seen, report) = reporting();
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        load_error: Some("no window".into()),
        ..FakeScript::default()
    });
    assert_eq!(
        finder(&page, Some(report)).find(&post(), None).await,
        FindOutcome::Failed("no window".into())
    );
    // nothing to dump: no page ever opened
    assert!(seen.lock().unwrap().is_empty());
    assert!(page.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn stops_and_closes_the_page_when_the_search_is_called_off() {
    let page = page(vec![vec![]]);
    let stop = CancellationToken::new();
    let search = with(
        &page,
        FinderOptions {
            poll: 5,
            timeout: 60_000,
            ..FinderOptions::default()
        },
    );
    tokio::spawn({
        let stop = stop.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            stop.cancel();
        }
    });
    let started = Instant::now();
    assert_eq!(
        search.find(&post(), Some(&stop)).await,
        FindOutcome::Nothing
    );
    assert!(started.elapsed() < Duration::from_millis(2000));
    assert!(page.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn answers_without_waiting_for_the_page_to_close() {
    let page = FakePage::new(FakeScript {
        steps: vec![vec![CAROUSEL.to_string()]],
        close_blocks: true,
        ..FakeScript::default()
    });
    let watchdog = page.release_after(Duration::from_secs(10));
    let outcome = finder(&page, None).find(&post(), None).await;
    assert!(
        !watchdog.disarm(),
        "the answer waited for the page to close"
    );
    assert!(matches!(outcome, FindOutcome::Items { .. }));
    page.release_close();
    assert!(page.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn closes_the_page_afterwards_found_or_not() {
    let found = page(one(CAROUSEL));
    finder(&found, None).find(&post(), None).await;
    let missing = page(vec![vec![]]);
    finder(&missing, None).find(&post(), None).await;
    assert!(found.wait_closed().await);
    assert!(missing.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn closes_the_page_when_the_search_is_dropped() {
    let page = page(vec![vec![]]);
    let search = finder(&page, None);
    let link = post();
    let find = search.find(&link, None);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), find)
            .await
            .is_err()
    );
    // the drop guard closes it on a blocking thread
    assert!(page.wait_closed().await);
}

#[test]
fn opens_each_links_own_page_and_none_for_profiles() {
    let site = "https://www.instagram.com";
    assert_eq!(
        page_for(&post(), site).as_deref(),
        Some("https://www.instagram.com/p/C1abcDEF/")
    );
    assert_eq!(
        page_for(
            &InstagramLink::Story {
                username: "some.one".into(),
                item: Some("3300000000000000001".into()),
            },
            site
        )
        .as_deref(),
        Some("https://www.instagram.com/stories/some.one/3300000000000000001/")
    );
    assert_eq!(
        page_for(
            &InstagramLink::Profile {
                username: "someone".into()
            },
            site
        ),
        None
    );
    assert_eq!(
        page_for(
            &InstagramLink::Saved {
                username: "someone".into()
            },
            site
        ),
        None
    );
}

#[tokio::test(start_paused = true)]
async fn says_why_when_the_page_fails_during_the_last_look_and_reports_nothing() {
    let (seen, report) = reporting();
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        load_error: Some("The browser didn't start in time.".into()),
        load_ends_at_look: Some(1),
        ..FakeScript::default()
    });
    let search = with(
        &page,
        FinderOptions {
            poll: 5,
            timeout: 0,
            report: Some(report),
            ..FinderOptions::default()
        },
    );
    assert_eq!(
        search.find(&post(), None).await,
        FindOutcome::Failed("The browser didn't start in time.".into())
    );
    // the one look was the last, and the load failed during it
    assert_eq!(page.record().looks, 1);
    assert!(seen.lock().unwrap().is_empty());
}
