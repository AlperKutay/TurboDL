//! A profile's posts listed for a client, and one post read for it (TS `test/instagram/post-list.test.ts`, every
//! case, through the profile service over stand-in pages), plus what the TS tests don't name: the time's format,
//! the answers' JSON, a page that couldn't be opened, and a list dropped midway.

mod instagram_profiles_rig;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::driver::NO_BROWSER;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind, PostDetails};
use turbodl_core::instagram::post_list::{
    InstagramPostInfo, ListReason, PostListOptions, PostListOutcome, PostRead, iso_time,
};
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_service::ProfileResult;
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind, SavedPage, SavedPost};
use turbodl_core::instagram::saved_service::SavedPageResult;

use instagram_profiles_rig::*;

/// A page that failed to open this once (the browser was slow to start).
const SLOW_START: &str = "The browser didn't start in time.";

const DONE: PostListOutcome = PostListOutcome::Done {
    sign_in_only: 0,
    empty: 0,
};

fn pages_changed() -> PostListOutcome {
    PostListOutcome::Refused {
        error: "TurboDL couldn't read 3 posts in a row from their pages; Instagram may have changed them, or is slow.".into(),
        reason: ListReason::Error,
    }
}

fn stalled() -> PostListOutcome {
    PostListOutcome::Refused {
        error: "Instagram kept answering the same posts; TurboDL stopped the list.".into(),
        reason: ListReason::Error,
    }
}

fn slowed_down() -> PostListOutcome {
    PostListOutcome::Refused {
        error: SLOW_DOWN.into(),
        reason: ListReason::RateLimited,
    }
}

fn done(sign_in_only: u64, empty: u64) -> PostListOutcome {
    PostListOutcome::Done {
        sign_in_only,
        empty,
    }
}

// --- posts and pages ---

/// Unix seconds at midnight UTC on that day of October 2026, and the same as ISO 8601.
fn day(d: u32) -> i64 {
    NaiveDate::from_ymd_opt(2026, 10, d)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp()
}

fn iso(d: u32) -> String {
    format!("2026-10-{d:02}T00:00:00.000Z")
}

fn post_url(code: &str) -> String {
    format!("https://www.instagram.com/p/{code}/")
}

/// Items as the finder reads them, with the fields a list leaves out (`thumbnail`, `owner`).
fn photo(code: &str) -> InstagramItem {
    InstagramItem {
        kind: InstagramMediaKind::Image,
        url: format!("https://cdn.example/{code}.jpg"),
        width: Some(1080),
        height: Some(1350),
        duration: None,
        thumbnail: Some(format!("https://cdn.example/{code}_320.jpg")),
        media_id: Some(format!("{code}-1")),
        shared: None,
        owner: Some("sample.user".into()),
    }
}

fn clip(code: &str) -> InstagramItem {
    InstagramItem {
        kind: InstagramMediaKind::Video,
        url: format!("https://cdn.example/{code}.mp4"),
        width: Some(720),
        height: Some(1280),
        duration: Some(12.5),
        thumbnail: Some(format!("https://cdn.example/{code}.jpg")),
        media_id: Some(format!("{code}-1")),
        shared: None,
        owner: Some("sample.user".into()),
    }
}

/// The same items as a list sends them.
fn sent_photo(code: &str) -> Value {
    json!({ "kind": "image", "url": format!("https://cdn.example/{code}.jpg"), "mediaId": format!("{code}-1"), "width": 1080, "height": 1350 })
}

fn sent_clip(code: &str) -> Value {
    json!({ "kind": "video", "url": format!("https://cdn.example/{code}.mp4"), "mediaId": format!("{code}-1"), "width": 720, "height": 1280, "duration": 12.5 })
}

/// What a post's own page says of it, signed out: taken on that day (none: no time), by sample.user.
fn details(d: Option<u32>) -> PostDetails {
    PostDetails {
        taken_at: d.map(day),
        caption: None,
        tagged_users: vec![],
        owner: Some("sample.user".into()),
        pinned: None,
    }
}

/// A post's own page, signed out: one photo, taken on that day, by sample.user.
fn shown(code: &str, d: u32) -> FindOutcome {
    detailed(vec![photo(code)], details(Some(d)))
}

/// A post's own page with its items but no time.
fn timeless(code: &str) -> FindOutcome {
    detailed(vec![photo(code)], details(None))
}

/// A signed-out listing page: the posts' covers.
fn covers(codes: &[&str]) -> Vec<SavedPost> {
    codes
        .iter()
        .map(|code| signed_out_cover(&format!("id-{code}"), code))
        .collect()
}

/// Post pages for these codes, taken on these days.
fn pages_on(days: &[(&str, u32)]) -> Vec<(String, FindOutcome)> {
    days.iter()
        .map(|(code, d)| (code.to_string(), shown(code, *d)))
        .collect()
}

/// sample.user seen signed out (TS `fakeSignedOut`), its posts' pages showing `pages`.
fn signed_out(pages: Vec<(String, FindOutcome)>, listing: Vec<Vec<SavedPost>>) -> Rig {
    signed_out_as(public_profile(), pages, listing)
}

fn signed_out_as(
    profile: InstagramProfile,
    pages: Vec<(String, FindOutcome)>,
    listing: Vec<Vec<SavedPost>>,
) -> Rig {
    let rig = rig(Site::SignedOut {
        profile,
        listing,
        tray: vec![vec![highlight("17900000000000002", "Summer")]],
    });
    for (key, outcome) in pages {
        rig.fake.show(&key, outcome);
    }
    rig
}

/// The default listing: C1 and C2 on one page.
fn one_page() -> Vec<Vec<SavedPost>> {
    vec![covers(&["C1", "C2"])]
}

/// sample.user as a signed-in visitor sees it.
fn person() -> InstagramProfile {
    InstagramProfile {
        id: "5100000000000000001".into(),
        username: "sample.user".into(),
        full_name: "Sample User".into(),
        is_private: false,
        following: true,
        picture: None,
        post_count: Some(5),
    }
}

/// A post as a signed-in feed lists it: its items and details come along.
fn feed_post(code: &str, d: u32) -> SavedPost {
    SavedPost {
        id: format!("id-{code}"),
        code: Some(code.into()),
        cover: Some(format!("https://cdn.example/{code}.jpg")),
        items: vec![photo(code)],
        pinned: None,
        unread: None,
        media_type: None,
        sign_in_only: None,
        taken_at: Some(day(d)),
        caption: None,
        tagged_users: Some(vec![]),
    }
}

fn pinned(post: SavedPost) -> SavedPost {
    SavedPost {
        pinned: Some(true),
        ..post
    }
}

/// sample.user's signed-in feed, these pages; signed in.
fn feed(pages: Vec<Vec<SavedPost>>) -> Rig {
    let rig = rig(profiles(vec![ProfileSpec::new(person(), pages)]));
    rig.sign_in();
    rig
}

/// A signed-in feed whose pages are `pages[cursor]` ("" for the first), cursors as given; it gives up after 10
/// pages (TS `cursored`).
fn cursored(pages: Vec<(&str, Vec<SavedPost>, Option<&str>)>) -> Rig {
    let rig = feed(vec![]);
    let pages: HashMap<String, SavedPage> = pages
        .into_iter()
        .map(|(cursor, posts, next)| {
            (
                cursor.to_string(),
                SavedPage {
                    posts,
                    next: next.map(str::to_string),
                },
            )
        })
        .collect();
    rig.fake.tweaks().cursored = Some(pages);
    rig
}

/// The fake's finder answering `outcome` for one post's page (the page is still read).
fn answering(rig: &Rig, code: &str, outcome: FindOutcome) {
    let code = code.to_string();
    rig.fake.tweaks().find = Some(Arc::new(move |link, found| match link {
        InstagramLink::Post { code: c } if *c == code => outcome.clone(),
        _ => found,
    }));
}

fn signed_out_landing() -> FindOutcome {
    FindOutcome::SignedOut { at: None }
}

// --- listing ---

#[derive(Default)]
struct Ask {
    since: Option<i64>,
    limit: Option<usize>,
    known: &'static [&'static str],
    cancel: Option<CancellationToken>,
    username: Option<&'static str>,
}

struct Listed {
    posts: Vec<InstagramPostInfo>,
    outcome: PostListOutcome,
}

impl Listed {
    fn codes(&self) -> Vec<String> {
        self.posts.iter().map(|p| p.code.clone()).collect()
    }

    fn json(&self) -> Value {
        serde_json::to_value(&self.posts).unwrap()
    }
}

fn known(codes: &[&str]) -> HashSet<String> {
    codes.iter().map(|c| c.to_string()).collect()
}

/// A profile's posts listed through the service: what it sent, and how the list ended.
async fn list(rig: &Rig, ask: Ask) -> Listed {
    let posts: Arc<Mutex<Vec<InstagramPostInfo>>> = Arc::default();
    let outcome = rig
        .service
        .list_posts(
            ask.username.unwrap_or("sample.user"),
            PostListOptions {
                since: ask.since,
                limit: ask.limit,
                known: known(ask.known),
                cancel: ask.cancel.unwrap_or_default(),
                on_post: Box::new({
                    let posts = posts.clone();
                    move |post| posts.lock().unwrap().push(post)
                }),
            },
        )
        .await;
    rig.service.pages_closed().await;
    let posts = posts.lock().unwrap().clone();
    Listed { posts, outcome }
}

fn since(d: u32) -> Ask {
    Ask {
        since: Some(day(d)),
        ..Ask::default()
    }
}

fn diffs(times: &[u64]) -> Vec<u64> {
    times.windows(2).map(|w| w[1] - w[0]).collect()
}

fn post_json(code: &str, d: u32, owner: &str, items: Vec<Value>) -> Value {
    json!({ "code": code, "url": post_url(code), "takenAt": iso(d), "pinned": false, "owner": owner, "taggedUsers": [], "items": items })
}

/// A known post as a list sends it.
fn stub(code: &str, pinned: bool) -> Value {
    json!({ "code": code, "url": post_url(code), "takenAt": null, "pinned": pinned, "owner": "sample.user", "taggedUsers": [], "known": true, "items": [] })
}

#[tokio::test]
async fn lists_a_signed_out_profiles_posts_newest_first_with_their_details_and_items() {
    let rig = signed_out(
        vec![
            (
                "C1".into(),
                detailed(
                    vec![photo("C1")],
                    PostDetails {
                        caption: Some("First light".into()),
                        tagged_users: vec!["friend.one".into(), "friend.two".into()],
                        ..details(Some(20))
                    },
                ),
            ),
            ("C2".into(), detailed(vec![clip("C2")], details(Some(15)))),
            (
                "C3".into(),
                detailed(
                    vec![photo("C3a"), photo("C3b")],
                    PostDetails {
                        owner: Some("partner.user".into()),
                        ..details(Some(10))
                    },
                ),
            ),
        ],
        vec![covers(&["C1", "C2"]), covers(&["C3"])],
    );
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(
        listed.json(),
        json!([
            { "code": "C1", "url": post_url("C1"), "takenAt": "2026-10-20T00:00:00.000Z", "pinned": false, "owner": "sample.user", "caption": "First light", "taggedUsers": ["friend.one", "friend.two"], "items": [sent_photo("C1")] },
            { "code": "C2", "url": post_url("C2"), "takenAt": "2026-10-15T00:00:00.000Z", "pinned": false, "owner": "sample.user", "taggedUsers": [], "items": [sent_clip("C2")] },
            { "code": "C3", "url": post_url("C3"), "takenAt": "2026-10-10T00:00:00.000Z", "pinned": false, "owner": "partner.user", "taggedUsers": [], "items": [sent_photo("C3a"), sent_photo("C3b")] },
        ])
    );
    assert_eq!(rig.fake.read(), ["C1", "C2", "C3"]);
    assert_eq!(rig.fake.asked_cursors(), [None, Some("1".to_string())]);
}

#[tokio::test]
async fn ends_at_the_first_old_unpinned_post_after_the_first_3_and_doesnt_read_it() {
    // signed in, the feed carries every post's time: nothing is read to find the old one; C3 holds the 3rd place
    let rig = feed(vec![
        vec![feed_post("C1", 20), feed_post("C2", 15), feed_post("C3", 5)],
        vec![feed_post("C4", 4)],
        vec![feed_post("C5", 3)],
    ]);
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(listed.codes(), ["C1", "C2", "C3"]);
    assert!(rig.fake.read().is_empty());
    assert_eq!(rig.fake.asked_cursors(), [None, Some("1".to_string())]);
}

#[tokio::test]
async fn signed_out_reads_the_first_old_posts_page_for_its_time_doesnt_send_it_and_asks_nothing_after_it()
 {
    // the signed-out listing has no times: the old post's own page is the one read more
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18), ("C4", 5), ("C5", 3)]),
        vec![
            covers(&["C1", "C2", "C3"]),
            covers(&["C4", "C5"]),
            covers(&["C6"]),
        ],
    );
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(listed.codes(), ["C1", "C2", "C3"]);
    assert_eq!(rig.fake.read(), ["C1", "C2", "C3", "C4"]);
    assert_eq!(rig.fake.asked_cursors(), [None, Some("1".to_string())]);
}

#[tokio::test]
async fn sends_old_pinned_posts_and_still_ends_at_the_first_old_unpinned_one() {
    let rig = feed(vec![
        vec![
            pinned(feed_post("C1", 1)),
            pinned(feed_post("C2", 2)),
            feed_post("C3", 20),
        ],
        vec![feed_post("C4", 5), feed_post("C5", 4)],
    ]);
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.outcome, DONE);
    let seen: Vec<(String, bool, Option<String>)> = listed
        .posts
        .iter()
        .map(|p| (p.code.clone(), p.pinned, p.taken_at.clone()))
        .collect();
    assert_eq!(
        seen,
        [
            ("C1".to_string(), true, Some(iso(1))),
            ("C2".to_string(), true, Some(iso(2))),
            ("C3".to_string(), false, Some(iso(20))),
        ]
    );
    assert!(rig.fake.read().is_empty());
}

fn pinned_marks(listed: &Listed) -> Vec<(String, bool)> {
    listed
        .posts
        .iter()
        .map(|p| (p.code.clone(), p.pinned))
        .collect()
}

fn marks(marks: &[(&str, bool)]) -> Vec<(String, bool)> {
    marks.iter().map(|(c, p)| (c.to_string(), *p)).collect()
}

#[tokio::test]
async fn without_a_pinned_mark_on_the_list_sends_an_old_post_among_the_first_3_and_ends_at_the_first_old_one_after_them()
 {
    let rig = signed_out(
        pages_on(&[("C1", 1), ("C2", 2), ("C3", 20), ("C4", 5), ("C5", 19)]),
        vec![covers(&["C1", "C2", "C3", "C4", "C5"])],
    );
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(
        pinned_marks(&listed),
        marks(&[("C1", false), ("C2", false), ("C3", false)])
    );
    assert_eq!(rig.fake.read(), ["C1", "C2", "C3", "C4"]);
}

#[tokio::test]
async fn with_the_feeds_pinned_mark_never_ends_at_a_pinned_post_at_any_position() {
    let rig = feed(vec![vec![
        feed_post("C1", 20),
        feed_post("C2", 19),
        feed_post("C3", 18),
        pinned(feed_post("C4", 1)),
        feed_post("C5", 2),
        feed_post("C6", 17),
    ]]);
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(listed.codes(), ["C1", "C2", "C3", "C4"]);
}

#[tokio::test]
async fn takes_the_pinned_mark_a_posts_own_page_gives_and_such_a_post_doesnt_end_the_list() {
    // pages read with a session carry it; signed out none does
    let mut pages = pages_on(&[("C1", 20), ("C2", 19), ("C3", 18), ("C5", 2)]);
    pages.push((
        "C4".into(),
        detailed(
            vec![photo("C4")],
            PostDetails {
                pinned: Some(true),
                ..details(Some(1))
            },
        ),
    ));
    let rig = signed_out(pages, vec![covers(&["C1", "C2", "C3", "C4", "C5"])]);
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(
        pinned_marks(&listed),
        marks(&[("C1", false), ("C2", false), ("C3", false), ("C4", true)])
    );
    assert_eq!(rig.fake.read(), ["C1", "C2", "C3", "C4", "C5"]);
}

#[tokio::test]
async fn signed_in_too_sends_an_old_unmarked_post_among_the_first_3_and_ends_at_the_first_old_one_after_them()
 {
    // the feed's pinned mark may be missing: the first 3 places are spared, marked or not
    let rig = feed(vec![vec![
        feed_post("C1", 1),
        feed_post("C2", 20),
        feed_post("C3", 2),
        feed_post("C4", 3),
        feed_post("C5", 19),
    ]]);
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(
        pinned_marks(&listed),
        marks(&[("C1", false), ("C2", false), ("C3", false)])
    );
}

#[tokio::test]
async fn sends_a_profile_topped_by_3_old_posts_with_nothing_new_and_ends_at_the_next_old_one_asking_no_further_page()
 {
    // signed out: no pinned mark, so the first 3 may be pinned; the 4th old post ends the list
    let rig = signed_out(
        pages_on(&[("C1", 1), ("C2", 2), ("C3", 3), ("C4", 4), ("C5", 5)]),
        vec![
            covers(&["C1", "C2", "C3"]),
            covers(&["C4", "C5"]),
            covers(&["C6"]),
        ],
    );
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(listed.codes(), ["C1", "C2", "C3"]);
    assert_eq!(rig.fake.read(), ["C1", "C2", "C3", "C4"]);
    assert_eq!(rig.fake.asked_cursors(), [None, Some("1".to_string())]);
    // signed in, the same profile with its pinned posts marked
    let signed = feed(vec![
        vec![
            pinned(feed_post("C1", 1)),
            pinned(feed_post("C2", 2)),
            pinned(feed_post("C3", 3)),
        ],
        vec![feed_post("C4", 4)],
        vec![feed_post("C5", 5)],
    ]);
    let listed = list(&signed, since(10)).await;
    assert_eq!(listed.codes(), ["C1", "C2", "C3"]);
    assert_eq!(listed.outcome, DONE);
    assert_eq!(signed.fake.asked_cursors(), [None, Some("1".to_string())]);
}

#[tokio::test]
async fn ends_with_an_error_when_the_listing_cursor_stops_moving() {
    let rig = cursored(vec![
        ("", vec![feed_post("C1", 20)], Some("a")),
        ("a", vec![feed_post("C2", 19)], Some("a")),
    ]);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.outcome, stalled());
    assert_eq!(listed.codes(), ["C1", "C2"]);
    assert_eq!(rig.fake.asked_cursors(), [None, Some("a".to_string())]);
    assert_eq!(rig.fake.closed(), ["sample.user"]);
}

#[tokio::test]
async fn ends_with_an_error_when_a_next_page_brings_no_new_posts() {
    let rig = cursored(vec![
        (
            "",
            vec![feed_post("C1", 20), feed_post("C2", 19)],
            Some("a"),
        ),
        (
            "a",
            vec![feed_post("C2", 19), feed_post("C1", 20)],
            Some("b"),
        ),
        ("b", vec![feed_post("C3", 18)], None),
    ]);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.outcome, stalled());
    assert_eq!(listed.codes(), ["C1", "C2"]);
    assert_eq!(rig.fake.asked_cursors(), [None, Some("a".to_string())]);
}

#[tokio::test]
async fn ends_done_at_an_empty_last_page() {
    let rig = cursored(vec![
        ("", vec![feed_post("C1", 20)], Some("a")),
        ("a", vec![], None),
    ]);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.codes(), ["C1"]);
    assert_eq!(listed.outcome, DONE);
}

#[tokio::test]
async fn a_last_page_that_only_repeats_posts_ends_done() {
    let rig = cursored(vec![
        (
            "",
            vec![feed_post("C1", 20), feed_post("C2", 19)],
            Some("a"),
        ),
        ("a", vec![feed_post("C2", 19), feed_post("C1", 20)], None),
    ]);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.codes(), ["C1", "C2"]);
    assert_eq!(listed.outcome, DONE);
    assert_eq!(rig.fake.asked_cursors(), [None, Some("a".to_string())]);
}

#[tokio::test]
async fn a_cancel_during_a_stalled_pages_fetch_ends_cancelled() {
    let called_off = CancellationToken::new();
    // the client goes away while page "a" is fetched; the page still answers, with nothing new and a next cursor
    let rig = cursored(vec![
        ("", vec![feed_post("C1", 20)], Some("a")),
        ("a", vec![feed_post("C1", 20)], Some("b")),
    ]);
    rig.fake.tweaks().answering = Some(Arc::new({
        let called_off = called_off.clone();
        move |cursor| {
            if cursor == Some("a") {
                called_off.cancel();
            }
        }
    }));
    let listed = list(
        &rig,
        Ask {
            cancel: Some(called_off),
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.codes(), ["C1"]);
    assert_eq!(listed.outcome, PostListOutcome::Cancelled);
    assert_eq!(rig.fake.asked_cursors(), [None, Some("a".to_string())]);
}

#[tokio::test]
async fn skips_a_post_code_it_already_took() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C1", "C2"]), covers(&["C2", "C3"])],
    );
    let listed = list(
        &rig,
        Ask {
            known: &["C2"],
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(listed.codes(), ["C1", "C2", "C3"]);
    assert_eq!(rig.fake.read(), ["C1", "C3"]);
}

#[tokio::test]
async fn sends_known_posts_as_stubs_without_reading_their_pages_and_they_dont_end_the_list() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2", "C3"])],
    );
    let listed = list(
        &rig,
        Ask {
            known: &["C1", "C2"],
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(
        listed.json(),
        json!([
            stub("C1", false),
            stub("C2", false),
            post_json("C3", 18, "sample.user", vec![sent_photo("C3")]),
        ])
    );
    assert_eq!(rig.fake.read(), ["C3"]);
}

#[tokio::test]
async fn with_known_and_since_the_stubs_never_end_the_list_and_the_first_unknown_old_post_after_position_3_does()
 {
    let rig = signed_out(
        pages_on(&[("C5", 5), ("C6", 20)]),
        vec![covers(&["C1", "C2", "C3", "C4", "C5", "C6"])],
    );
    let listed = list(
        &rig,
        Ask {
            known: &["C1", "C2", "C3", "C4"],
            ..since(10)
        },
    )
    .await;
    assert_eq!(listed.outcome, DONE);
    let seen: Vec<(String, Option<bool>)> = listed
        .posts
        .iter()
        .map(|p| (p.code.clone(), p.known))
        .collect();
    assert_eq!(
        seen,
        ["C1", "C2", "C3", "C4"].map(|c| (c.to_string(), Some(true)))
    );
    assert_eq!(rig.fake.read(), ["C5"]);
}

#[tokio::test]
async fn keeps_the_feeds_pinned_mark_on_a_known_stub() {
    let rig = feed(vec![vec![pinned(feed_post("C1", 1)), feed_post("C2", 20)]]);
    let listed = list(
        &rig,
        Ask {
            known: &["C1"],
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.json()[0], stub("C1", true));
}

#[tokio::test]
async fn stops_after_limit_posts() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18), ("C4", 17), ("C5", 16)]),
        vec![covers(&["C1", "C2"]), covers(&["C3", "C4", "C5"])],
    );
    let listed = list(
        &rig,
        Ask {
            limit: Some(2),
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(listed.codes(), ["C1", "C2"]);
    assert_eq!(rig.fake.read(), ["C1", "C2"]);
    // the next listing page isn't asked for either
    assert_eq!(rig.fake.asked_cursors().len(), 1);
}

#[tokio::test]
async fn counts_known_stubs_and_pinned_posts_towards_the_limit() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2", "C3"])],
    );
    let listed = list(
        &rig,
        Ask {
            limit: Some(2),
            known: &["C1"],
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.codes(), ["C1", "C2"]);
    assert_eq!(listed.outcome, DONE);
    assert_eq!(rig.fake.read(), ["C2"]);
    let signed = feed(vec![vec![
        pinned(feed_post("C1", 1)),
        feed_post("C2", 20),
        feed_post("C3", 19),
    ]]);
    let listed = list(
        &signed,
        Ask {
            limit: Some(2),
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.codes(), ["C1", "C2"]);
    assert_eq!(listed.outcome, DONE);
}

#[tokio::test]
async fn sends_a_post_shown_only_to_signed_in_visitors_without_items_and_counts_it() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2", "C3"])],
    );
    answering(&rig, "C2", FindOutcome::SignInOnly);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.outcome, done(1, 0));
    assert_eq!(listed.codes(), ["C1", "C2", "C3"]);
    assert_eq!(
        listed.json()[1],
        json!({ "code": "C2", "url": post_url("C2"), "takenAt": null, "pinned": false, "owner": "sample.user", "taggedUsers": [], "signInOnly": true, "items": [] })
    );
}

#[tokio::test]
async fn skips_a_post_whose_page_shows_nothing_twice_and_counts_it() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C3", 18)]),
        vec![covers(&["C1", "C2", "C3"])],
    );
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.outcome, done(0, 1));
    assert_eq!(listed.codes(), ["C1", "C3"]);
    assert_eq!(rig.fake.read(), ["C1", "C2", "C2", "C3"]);
}

#[tokio::test]
async fn reads_a_page_that_showed_nothing_once_more_in_the_read_slot_and_sends_the_post_when_it_shows_then()
 {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2", "C3"])],
    );
    // C2's page is slow the first time
    let first = Arc::new(Mutex::new(true));
    rig.fake.tweaks().find = Some(Arc::new(move |link, found| match link {
        InstagramLink::Post { code }
            if code == "C2" && std::mem::take(&mut *first.lock().unwrap()) =>
        {
            FindOutcome::Nothing
        }
        _ => found,
    }));
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.codes(), ["C1", "C2", "C3"]);
    assert_eq!(listed.outcome, DONE);
    assert_eq!(rig.fake.read(), ["C1", "C2", "C2", "C3"]);
    let log = rig.fake.log();
    let reads: Vec<u64> = log
        .read
        .iter()
        .filter(|r| r.0 == "C2")
        .map(|r| r.1)
        .collect();
    let gap = reads[1] - reads[0];
    assert!((3000..=6000).contains(&gap), "{gap}");
}

#[tokio::test]
async fn counts_a_post_whose_page_shows_nothing_towards_neither_the_limit_nor_the_pinned_places() {
    // C1 shows nothing: C2–C4 take the first 3 places, so the old C5 ends the list
    let rig = signed_out(
        pages_on(&[("C2", 1), ("C3", 2), ("C4", 3), ("C5", 4), ("C6", 20)]),
        vec![covers(&["C1", "C2", "C3", "C4", "C5", "C6"])],
    );
    let listed = list(&rig, since(10)).await;
    assert_eq!(listed.codes(), ["C2", "C3", "C4"]);
    assert_eq!(listed.outcome, done(0, 1));
    assert_eq!(rig.fake.read(), ["C1", "C1", "C2", "C3", "C4", "C5"]);
    let listed = list(
        &rig,
        Ask {
            limit: Some(2),
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.codes(), ["C2", "C3"]);
    assert_eq!(listed.outcome, done(0, 1));
}

#[tokio::test]
async fn ends_with_an_error_after_3_post_pages_in_a_row_show_nothing_or_carry_no_time() {
    // C2 and C4 show nothing, C3 has no time
    let mut pages = pages_on(&[("C1", 20), ("C5", 18), ("C6", 17)]);
    pages.push(("C3".into(), timeless("C3")));
    let rig = signed_out(
        pages,
        vec![covers(&["C1", "C2", "C3"]), covers(&["C4", "C5", "C6"])],
    );
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.outcome, pages_changed());
    let seen: Vec<(String, Option<String>)> = listed
        .posts
        .iter()
        .map(|p| (p.code.clone(), p.taken_at.clone()))
        .collect();
    assert_eq!(
        seen,
        [("C1".to_string(), Some(iso(20))), ("C3".to_string(), None)]
    );
    assert_eq!(rig.fake.read(), ["C1", "C2", "C2", "C3", "C4", "C4"]);
    assert_eq!(rig.fake.closed(), ["sample.user"]);
}

#[tokio::test]
async fn a_post_with_a_time_resets_the_guard() {
    let mut pages = pages_on(&[("C3", 20), ("C6", 18)]);
    pages.push(("C5".into(), timeless("C5")));
    let rig = signed_out(pages, vec![covers(&["C1", "C2", "C3", "C4", "C5", "C6"])]);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.codes(), ["C3", "C5", "C6"]);
    assert_eq!(listed.outcome, done(0, 3));
    // each empty post is read twice, and counts once
    assert_eq!(
        rig.fake.read(),
        ["C1", "C1", "C2", "C2", "C3", "C4", "C4", "C5", "C6"]
    );
}

#[tokio::test]
async fn counts_neither_known_stubs_nor_posts_shown_only_to_signed_in_visitors_for_the_guard_nor_lets_them_reset_it()
 {
    let rig = signed_out(
        pages_on(&[("C2", 20), ("C6", 18)]),
        vec![covers(&["C1", "C2", "C3", "C4", "C5", "C6", "C7"])],
    );
    answering(&rig, "C2", FindOutcome::SignInOnly);
    // C1 shows nothing, C2 is sign-in only, C3 known, C4 and C5 show nothing: the third read without a time is C5
    let listed = list(
        &rig,
        Ask {
            known: &["C3"],
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.outcome, pages_changed());
    assert_eq!(listed.codes(), ["C2", "C3"]);
    assert_eq!(rig.fake.read(), ["C1", "C1", "C2", "C4", "C4", "C5", "C5"]);
}

#[tokio::test]
async fn ends_rate_limited_on_the_login_wall_mid_list_keeping_what_it_sent_and_holds_the_pacer() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2", "C3"])],
    );
    answering(&rig, "C2", signed_out_landing());
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.outcome, slowed_down());
    assert_eq!(listed.codes(), ["C1"]);
    assert_eq!(rig.fake.read(), ["C1", "C2"]);
    assert!(rig.pacer.held());
    assert_eq!(rig.fake.closed(), ["sample.user"]);
}

#[tokio::test]
async fn ends_rate_limited_and_holds_the_pacer_when_the_profiles_page_lands_on_the_login_wall_signed_out()
 {
    let rig = signed_out(pages_on(&[("C1", 20)]), one_page());
    rig.fake.tweaks().profile_fails = Some(SavedErrorKind::SignedOut);
    let listed = list(&rig, Ask::default()).await;
    assert!(listed.posts.is_empty());
    assert_eq!(listed.outcome, slowed_down());
    assert!(rig.pacer.held());
    assert_eq!(rig.fake.closed(), ["sample.user"]);
}

#[tokio::test]
async fn ends_rate_limited_when_instagram_asks_to_slow_down_on_a_next_page_holding_the_account() {
    let rig = feed(vec![vec![feed_post("C1", 20)], vec![feed_post("C2", 19)]]);
    rig.fake.tweaks().next_pages_fail = Some(SavedErrorKind::RateLimited);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.codes(), ["C1"]);
    assert_eq!(listed.outcome, slowed_down());
    assert!(rig.pacer.held());
}

#[tokio::test]
async fn asks_nothing_while_instagrams_slow_down_holds() {
    let rig = signed_out(pages_on(&[("C1", 20)]), one_page());
    rig.pacer.hold();
    let listed = list(&rig, Ask::default()).await;
    assert!(listed.posts.is_empty());
    assert_eq!(listed.outcome, slowed_down());
    assert!(rig.fake.opened().is_empty());
    assert!(rig.fake.read().is_empty());
}

#[tokio::test]
async fn refuses_a_private_profile() {
    let rig = signed_out_as(
        InstagramProfile {
            is_private: true,
            ..public_profile()
        },
        pages_on(&[("C1", 20)]),
        one_page(),
    );
    let listed = list(&rig, Ask::default()).await;
    assert!(listed.posts.is_empty());
    assert_eq!(
        listed.outcome,
        PostListOutcome::Refused {
            error: "This account is private.".into(),
            reason: ListReason::Private
        }
    );
    assert!(rig.fake.asked_cursors().is_empty());
    assert!(rig.fake.read().is_empty());
    assert_eq!(rig.fake.closed(), ["sample.user"]);
}

#[tokio::test]
async fn ends_with_an_error_not_not_found_for_a_profile_instagram_doesnt_show() {
    // it may only have been slow
    let rig = rig(profiles(vec![]));
    let listed = list(
        &rig,
        Ask {
            username: Some("Nobody.Here"),
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(
        listed.outcome,
        PostListOutcome::Refused {
            error: "Instagram didn't show the profile Nobody.Here; it may not exist, or the page was too slow.".into(),
            reason: ListReason::Error
        }
    );
    assert_eq!(rig.fake.closed(), ["nobody.here"]);
}

#[tokio::test]
async fn answers_sign_in_required_when_instagram_signed_the_session_out() {
    let rig = feed(vec![vec![feed_post("C1", 20)]]);
    rig.fake.tweaks().profile_fails = Some(SavedErrorKind::SignedOut);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(
        listed.outcome,
        PostListOutcome::Refused {
            error: "Sign in to Instagram again.".into(),
            reason: ListReason::SignInRequired
        }
    );
    assert!(!rig.pacer.held());
}

#[tokio::test]
async fn uses_the_feeds_items_and_details_signed_in_reading_no_post_page() {
    let rig = feed(vec![
        vec![SavedPost {
            caption: Some("Pinned hello".into()),
            tagged_users: Some(vec!["friend.one".into()]),
            items: vec![photo("C1"), clip("C1v")],
            ..pinned(feed_post("C1", 20))
        }],
        vec![feed_post("C2", 15)],
    ]);
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.outcome, DONE);
    assert_eq!(
        listed.json(),
        json!([
            { "code": "C1", "url": post_url("C1"), "takenAt": iso(20), "pinned": true, "owner": "sample.user", "caption": "Pinned hello", "taggedUsers": ["friend.one"], "items": [sent_photo("C1"), sent_clip("C1v")] },
            post_json("C2", 15, "sample.user", vec![sent_photo("C2")]),
        ])
    );
    assert!(rig.fake.read().is_empty());
    assert_eq!(rig.fake.asked_cursors(), [None, Some("1".to_string())]);
}

#[tokio::test]
async fn stops_at_once_when_cancelled_asking_nothing_more() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2"]), covers(&["C3"])],
    );
    let called_off = CancellationToken::new();
    let posts: Arc<Mutex<Vec<String>>> = Arc::default();
    let outcome = rig
        .service
        .list_posts(
            "sample.user",
            PostListOptions {
                since: None,
                limit: None,
                // a stub would need no request: it isn't sent either
                known: known(&["C2"]),
                cancel: called_off.clone(),
                on_post: Box::new({
                    let posts = posts.clone();
                    move |post| {
                        posts.lock().unwrap().push(post.code);
                        called_off.cancel();
                    }
                }),
            },
        )
        .await;
    assert_eq!(outcome, PostListOutcome::Cancelled);
    assert_eq!(*posts.lock().unwrap(), ["C1"]);
    assert_eq!(rig.fake.read(), ["C1"]);
    assert_eq!(rig.fake.asked_cursors().len(), 1);
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn stops_when_cancelled_while_the_next_page_waits_for_the_read_slot() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19)]),
        vec![covers(&["C1", "C2"])],
    );
    let called_off = CancellationToken::new();
    let posts: Arc<Mutex<Vec<String>>> = Arc::default();
    rig.clock.on_wait({
        let posts = posts.clone();
        let called_off = called_off.clone();
        // the gap before post 2's page: the client goes away meanwhile
        move |_| {
            if !posts.lock().unwrap().is_empty() {
                called_off.cancel();
            }
        }
    });
    let outcome = rig
        .service
        .list_posts(
            "sample.user",
            PostListOptions {
                since: None,
                limit: None,
                known: HashSet::new(),
                cancel: called_off.clone(),
                on_post: Box::new({
                    let posts = posts.clone();
                    move |post| posts.lock().unwrap().push(post.code)
                }),
            },
        )
        .await;
    assert_eq!(outcome, PostListOutcome::Cancelled);
    assert_eq!(rig.fake.read(), ["C1"]);
}

#[tokio::test]
async fn opens_no_page_when_called_off_before_it_starts() {
    let rig = signed_out(pages_on(&[("C1", 20)]), one_page());
    let called_off = CancellationToken::new();
    called_off.cancel();
    let listed = list(
        &rig,
        Ask {
            cancel: Some(called_off),
            ..Ask::default()
        },
    )
    .await;
    assert_eq!(listed.outcome, PostListOutcome::Cancelled);
    assert!(rig.fake.opened().is_empty());
}

#[tokio::test]
async fn closes_its_own_page_when_it_ends_and_leaves_the_screens_open_profile_alone() {
    let rig = feed(vec![vec![feed_post("C1", 20), feed_post("C2", 19)]]);
    assert!(matches!(
        rig.service.load("sample.user").await,
        ProfileResult::Profile { .. }
    ));
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.codes(), ["C1", "C2"]);
    assert_eq!(listed.outcome, DONE);
    assert_eq!(rig.fake.opened(), ["sample.user", "sample.user"]);
    assert_eq!(rig.fake.closed(), ["sample.user"]);
    assert!(matches!(
        rig.service.page("sample.user", None).await,
        SavedPageResult::Page { .. }
    ));
}

#[tokio::test]
async fn reads_its_pages_one_at_a_time_in_the_shared_read_slot_3_to_6_s_apart() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2"]), covers(&["C3"])],
    );
    assert_eq!(list(&rig, Ask::default()).await.outcome, DONE);
    // the profile's page, C1, C2, the listing's next page, C3
    let next = rig.fake.next_pages_at();
    assert_eq!(next.len(), 1);
    let mut all: Vec<u64> = [rig.fake.opened_at(), rig.fake.read_at(), next].concat();
    all.sort_unstable();
    assert_eq!(all.len(), 5);
    for gap in diffs(&all) {
        assert!((3000..=6000).contains(&gap), "{all:?}");
    }
}

#[tokio::test]
async fn reads_each_posts_page_in_the_read_slot_when_a_profile_is_seen_signed_out_with_a_session() {
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2", "C3"])],
    );
    rig.sign_in();
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.codes(), ["C1", "C2", "C3"]);
    assert_eq!(listed.outcome, DONE);
    for gap in diffs(&rig.fake.read_at()) {
        assert!(gap >= 3000, "{gap}");
    }
}

#[tokio::test]
async fn loads_its_profiles_page_in_the_read_slot_signed_in_too() {
    let rig = feed(vec![vec![feed_post("C1", 20)]]);
    list(&rig, Ask::default()).await;
    list(&rig, Ask::default()).await;
    let opened = rig.fake.opened_at();
    assert_eq!(opened.len(), 2);
    let gap = opened[1] - opened[0];
    assert!((3000..=6000).contains(&gap), "{gap}");
}

// --- one post ---

#[tokio::test]
async fn reads_one_post_link_with_its_details() {
    let rig = signed_out(
        vec![(
            "C9".into(),
            detailed(
                vec![clip("C9")],
                PostDetails {
                    caption: Some("Solo".into()),
                    tagged_users: vec!["friend.one".into()],
                    owner: Some("someone".into()),
                    ..details(Some(12))
                },
            ),
        )],
        one_page(),
    );
    let read = rig
        .service
        .read_post_info("C9", &CancellationToken::new())
        .await
        .unwrap();
    let PostRead::Post(post) = read else {
        panic!("{read:?}");
    };
    assert_eq!(
        serde_json::to_value(&post).unwrap(),
        json!({ "code": "C9", "url": post_url("C9"), "takenAt": iso(12), "pinned": false, "owner": "someone", "caption": "Solo", "taggedUsers": ["friend.one"], "items": [sent_clip("C9")] })
    );
    assert_eq!(rig.fake.read(), ["C9"]);
}

#[tokio::test]
async fn keeps_the_pages_pinned_mark_and_answers_sign_in_only_or_nothing_for_a_post_it_cant_show() {
    let rig = signed_out(
        vec![
            (
                "C8".into(),
                detailed(
                    vec![photo("C8")],
                    PostDetails {
                        pinned: Some(true),
                        ..details(Some(12))
                    },
                ),
            ),
            ("C7".into(), shown("C7", 11)),
        ],
        one_page(),
    );
    answering(&rig, "C7", FindOutcome::SignInOnly);
    let never = CancellationToken::new();
    let read = rig.service.read_post_info("C8", &never).await.unwrap();
    assert!(matches!(&read, PostRead::Post(post) if post.code == "C8" && post.pinned));
    assert_eq!(
        rig.service.read_post_info("C7", &never).await.unwrap(),
        PostRead::SignInOnly
    );
    assert_eq!(
        rig.service.read_post_info("C6", &never).await.unwrap(),
        PostRead::Nothing
    );
}

#[tokio::test]
async fn throws_rate_limited_and_holds_the_pacer_when_the_posts_page_lands_on_the_login_wall() {
    let rig = signed_out(vec![("C9".into(), shown("C9", 12))], one_page());
    answering(&rig, "C9", signed_out_landing());
    let err = rig
        .service
        .read_post_info("C9", &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<SavedError>().map(|e| e.kind),
        Some(SavedErrorKind::RateLimited)
    );
    assert!(rig.pacer.held());
}

// --- beyond the TS tests ---

#[tokio::test]
async fn throws_signed_out_holding_nothing_when_a_posts_page_lands_on_sign_in_with_a_session_and_passes_sign_in_only_through()
 {
    // TS controller.test "answers signed out, holding nothing, …" and "passes a post shown only to signed-in
    // visitors through": the finder's answers as the service takes them
    let rig = signed_out(vec![], one_page());
    rig.sign_in();
    rig.fake.tweaks().find = Some(Arc::new(|_, _| signed_out_landing()));
    let never = CancellationToken::new();
    let err = rig.service.read_post_info("C1", &never).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<SavedError>().map(|e| e.kind),
        Some(SavedErrorKind::SignedOut)
    );
    assert!(!rig.pacer.held());
    let rig = signed_out(vec![], one_page());
    rig.fake.tweaks().find = Some(Arc::new(|_, _| FindOutcome::SignInOnly));
    assert_eq!(
        rig.service.read_post_info("C1", &never).await.unwrap(),
        PostRead::SignInOnly
    );
    assert!(!rig.pacer.held());
}

#[tokio::test]
async fn ends_with_the_reason_when_no_browser_is_installed() {
    // no page will ever open: the list ends, saying why
    let rig = signed_out(pages_on(&[("C1", 20)]), vec![covers(&["C1", "C2"])]);
    rig.fake.tweaks().find = Some(Arc::new(|_, _| FindOutcome::Failed(NO_BROWSER.into())));
    let listed = list(&rig, Ask::default()).await;
    assert!(listed.posts.is_empty());
    assert_eq!(
        listed.outcome,
        PostListOutcome::Refused {
            error: NO_BROWSER.into(),
            reason: ListReason::Error
        }
    );
    assert_eq!(rig.fake.read(), ["C1"]);
    let err = rig
        .service
        .read_post_info("C1", &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), NO_BROWSER);
    assert!(!rig.pacer.held());
}

#[tokio::test]
async fn counts_a_post_whose_page_failed_to_open_otherwise_as_one_that_showed_nothing() {
    // a browser slow to start this once: as a page that showed nothing, read once more, then counted empty
    let rig = signed_out(
        pages_on(&[("C1", 20), ("C2", 19), ("C3", 18)]),
        vec![covers(&["C1", "C2", "C3"])],
    );
    answering(&rig, "C2", FindOutcome::Failed(SLOW_START.into()));
    let listed = list(&rig, Ask::default()).await;
    assert_eq!(listed.codes(), ["C1", "C3"]);
    assert_eq!(listed.outcome, done(0, 1));
    assert_eq!(rig.fake.read(), ["C1", "C2", "C2", "C3"]);
    assert_eq!(
        rig.service
            .read_post_info("C2", &CancellationToken::new())
            .await
            .unwrap(),
        PostRead::Nothing
    );
}

#[tokio::test]
async fn answers_cancelled_for_a_post_read_called_off_first() {
    let rig = signed_out(vec![("C9".into(), shown("C9", 12))], one_page());
    let called_off = CancellationToken::new();
    called_off.cancel();
    let err = rig
        .service
        .read_post_info("C9", &called_off)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "Cancelled.");
    assert!(rig.fake.read().is_empty());
}

#[tokio::test]
async fn closes_its_page_when_the_list_is_dropped_midway() {
    // the TS `finally` has no dropped future to cover: the page must not stay open
    let rig = feed(vec![vec![feed_post("C1", 20)]]);
    let (open, gate) = tokio::sync::watch::channel(false);
    rig.fake.tweaks().profile_gate = Some(gate);
    let service = rig.service.clone();
    let listing = tokio::spawn(async move {
        service
            .list_posts(
                "sample.user",
                PostListOptions {
                    since: None,
                    limit: None,
                    known: HashSet::new(),
                    cancel: CancellationToken::new(),
                    on_post: Box::new(|_| {}),
                },
            )
            .await
    });
    for _ in 0..200 {
        if !rig.fake.opened().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(rig.fake.opened(), ["sample.user"]);
    listing.abort();
    assert!(listing.await.unwrap_err().is_cancelled());
    assert_eq!(rig.closed().await, ["sample.user"]);
    drop(open);
}

#[test]
fn writes_times_as_js_does() {
    assert_eq!(iso_time(None), None);
    assert_eq!(iso_time(Some(0)).unwrap(), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso_time(Some(-1)).unwrap(), "1969-12-31T23:59:59.000Z");
    assert_eq!(iso_time(Some(day(20))).unwrap(), iso(20));
    // past year 9999, and before year 0, with six digits and a sign
    assert_eq!(
        iso_time(Some(253_402_300_800)).unwrap(),
        "+010000-01-01T00:00:00.000Z"
    );
    assert_eq!(
        iso_time(Some(-62_198_755_200)).unwrap(),
        "-000001-01-01T00:00:00.000Z"
    );
    // the furthest a JS date goes, and past it (or past i64's ms)
    assert_eq!(
        iso_time(Some(8_640_000_000_000)).unwrap(),
        "+275760-09-13T00:00:00.000Z"
    );
    assert_eq!(iso_time(Some(8_640_000_000_001)), None);
    assert_eq!(iso_time(Some(i64::MAX)), None);
}

#[test]
fn says_how_a_list_ended_in_the_ts_shape() {
    assert_eq!(
        serde_json::to_value(done(1, 2)).unwrap(),
        json!({ "type": "done", "signInOnly": 1, "empty": 2 })
    );
    assert_eq!(
        serde_json::to_value(slowed_down()).unwrap(),
        json!({ "type": "refused", "error": SLOW_DOWN, "reason": "rateLimited" })
    );
    assert_eq!(
        serde_json::to_value(PostListOutcome::Refused {
            error: "x".into(),
            reason: ListReason::SignInRequired
        })
        .unwrap()["reason"],
        "signInRequired"
    );
    assert_eq!(
        serde_json::to_value(PostListOutcome::Cancelled).unwrap(),
        json!({ "type": "cancelled" })
    );
}

#[test]
fn lists_and_reads_on_any_runtime_thread() {
    fn send<T: Send>(_: &T) {}
    let rig = signed_out(vec![], one_page());
    let listing = rig.service.list_posts(
        "sample.user",
        PostListOptions {
            since: None,
            limit: None,
            known: HashSet::new(),
            cancel: CancellationToken::new(),
            on_post: Box::new(|_| {}),
        },
    );
    send(&listing);
    let never = CancellationToken::new();
    let reading = rig.service.read_post_info("C1", &never);
    send(&reading);
}
