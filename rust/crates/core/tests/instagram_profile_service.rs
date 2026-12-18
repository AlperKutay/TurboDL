//! The profile service (TS `profile-service.ts`; the ProfileService cases of `controller.test.ts` "Instagram
//! profiles", "Instagram highlights" and "Instagram signed out, and a folder per account", through the service
//! itself, and tagged backups from the service's code), over stand-in pages, the real pacer, read slot and backup
//! slot, and real ledgers and Profiles list in a temp folder.

mod instagram_profiles_rig;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::backup::{BackupKind, BackupState, BackupView, SourceError};
use turbodl_core::instagram::backups::{
    BACKUP_RUNNING, BackupWatcher, NOTHING_TO_CONTINUE, StartReason, StartResult,
};
use turbodl_core::instagram::driver::NO_BROWSER;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::options::MEDIA_KINDS;
use turbodl_core::instagram::pacer::PaceClock;
use turbodl_core::instagram::post_list::{PostListOptions, PostListOutcome};
use turbodl_core::instagram::profile::{Highlight, InstagramProfile};
use turbodl_core::instagram::profile_service::{
    HighlightResult, NO_HIGHLIGHTS, NO_TAGGED, ProfileResult, ProfileService, TAGGED_NEEDS_SIGN_IN,
    tagged_unreadable,
};
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind, SavedPage, SavedPost};
use turbodl_core::instagram::saved_service::SavedPageResult;
use turbodl_core::instagram::texts::profile_showed_nothing;

use instagram_profiles_rig::*;

const KINDS: &[InstagramMediaKind] = &MEDIA_KINDS;
const SAMPLE_ID: &str = "5100000000000000001";

fn refused(error: &str, reason: StartReason) -> StartResult {
    StartResult::refused(error, reason)
}

fn slowed() -> StartResult {
    refused(SLOW_DOWN, StartReason::RateLimited)
}

fn busy() -> StartResult {
    refused(BACKUP_RUNNING, StartReason::Busy)
}

fn signed_in(site: Site) -> Rig {
    let rig = rig(site);
    rig.sign_in();
    rig
}

fn person(id: &str, username: &str) -> InstagramProfile {
    InstagramProfile {
        id: id.into(),
        username: username.into(),
        full_name: "Sample User".into(),
        is_private: false,
        following: false,
        picture: Some("https://cdn.example/sample.jpg".into()),
        post_count: Some(3),
    }
}

/// sample.user: posts 1 and 2 on the first page, 3 on the second.
fn sample() -> ProfileSpec {
    ProfileSpec::new(
        person(SAMPLE_ID, "sample.user"),
        vec![
            vec![photo_post("1"), photo_post("2")],
            vec![photo_post("3")],
        ],
    )
}

fn shut_door() -> ProfileSpec {
    ProfileSpec::new(
        InstagramProfile {
            is_private: true,
            ..person("52", "shut.door")
        },
        vec![vec![photo_post("1")]],
    )
}

fn other_user() -> ProfileSpec {
    ProfileSpec::new(person("53", "other.user"), vec![vec![]])
}

fn no_highlights() -> ProfileSpec {
    ProfileSpec {
        highlights: Some(vec![]),
        ..ProfileSpec::new(person("54", "no.highlights"), vec![vec![]])
    }
}

fn media_ids(items: &[InstagramItem]) -> Vec<String> {
    items.iter().filter_map(|i| i.media_id.clone()).collect()
}

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|i| i.to_string()).collect()
}

fn is_profile(result: &ProfileResult) -> bool {
    matches!(result, ProfileResult::Profile { .. })
}

fn highlights_of(result: &ProfileResult) -> Vec<String> {
    match result {
        ProfileResult::Profile { highlights, .. } => {
            highlights.iter().map(|h| h.id.clone()).collect()
        }
        other => panic!("{other:?}"),
    }
}

/// The kind of a `SavedError` a service's error is.
fn kind(err: &SourceError) -> Option<SavedErrorKind> {
    err.downcast_ref::<SavedError>().map(|e| e.kind)
}

fn diffs(times: &[u64]) -> Vec<u64> {
    times.windows(2).map(|w| w[1] - w[0]).collect()
}

// --- Instagram profiles ---

#[tokio::test]
async fn opens_a_profiles_page_without_a_session_too() {
    // as signed-out visitors see it
    let rig = rig(profiles(vec![sample()]));
    assert!(is_profile(&rig.service.load("sample.user").await));
    assert_eq!(rig.fake.opened(), ["sample.user"]);
}

#[tokio::test]
async fn answers_the_profile_and_its_highlights_from_its_page() {
    let rig = signed_in(profiles(vec![sample()]));
    assert_eq!(
        rig.service.load("sample.user").await,
        ProfileResult::Profile {
            profile: sample().profile,
            highlights: vec![highlight("17900000000000002", "Summer")],
            limited: None,
        }
    );
    assert!(matches!(
        rig.service.load("nobody").await,
        ProfileResult::Failed { .. }
    ));
}

#[tokio::test]
async fn asks_nothing_more_of_a_private_profile_it_doesnt_follow() {
    let rig = signed_in(profiles(vec![shut_door()]));
    rig.service.load("shut.door").await;
    assert_eq!(
        rig.service.page("shut.door", None).await,
        SavedPageResult::Page {
            page: SavedPage {
                posts: vec![],
                next: None
            }
        }
    );
    assert!(rig.fake.asked_cursors().is_empty());
}

#[tokio::test]
async fn paces_a_profiles_next_pages_with_the_saved_feeds_1_5_s_apart() {
    let rig = signed_in(profiles(vec![sample()]));
    rig.service.load("sample.user").await;
    // back to back (the stand-in clock moves only when something waits); a saved feed takes the account's next slot
    rig.service.page("sample.user", Some("1")).await;
    let asked = rig.fake.log().asked[0].2;
    rig.pacer.pace(None).await;
    assert!(rig.clock.now() - asked >= 1500);
}

#[tokio::test]
async fn reads_picked_posts_in_pick_order_for_the_profiles_own_folder() {
    let rig = signed_in(profiles(vec![sample()]));
    rig.service.load("sample.user").await;
    rig.service.page("sample.user", None).await;
    let picked = rig.service.read_picks(&ids(&["2", "1"])).await.unwrap();
    assert_eq!(media_ids(&picked), ["2", "1"]);
    assert_eq!(
        rig.service.folder("sample.user"),
        rig.dl(&["Instagram", "sample.user"])
    );
    // a page never served isn't picked
    assert!(
        rig.service
            .read_picks(&ids(&["3"]))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn backs_a_profile_up_into_its_usernames_folder_keyed_by_the_accounts_number_and_lists_it() {
    let rig = signed_in(profiles(vec![sample()]));
    rig.service.load("sample.user").await;
    assert_eq!(
        rig.service.start_backup("sample.user", KINDS).await,
        StartResult::Ok
    );
    let view = rig.backup_ends().await;
    assert_eq!(view.state, BackupState::Finished);
    assert_eq!(view.kind, BackupKind::Profile);
    assert_eq!(
        (view.name.as_str(), view.done, view.saved),
        ("sample.user", 3, 3)
    );
    assert_eq!(
        rig.files(&["Instagram", "sample.user"]),
        ["1.jpg", "2.jpg", "3.jpg"]
    );
    assert!(rig.ledger_exists("profile-5100000000000000001"));
    let listed = rig.service.profiles_list();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (
            listed[0].id.as_str(),
            listed[0].username.as_str(),
            listed[0].saved
        ),
        (SAMPLE_ID, "sample.user", 3)
    );
}

#[tokio::test]
async fn keeps_a_renamed_accounts_ledger_nothing_is_fetched_again() {
    let renamed = ProfileSpec::new(person(SAMPLE_ID, "renamed.user"), sample().pages);
    let rig = signed_in(profiles(vec![sample(), renamed]));
    rig.service.load("sample.user").await;
    rig.service.start_backup("sample.user", KINDS).await;
    rig.backup_ends().await;
    let fetched = rig.cdn.fetched().len();
    rig.service.load("renamed.user").await;
    rig.service.start_backup("renamed.user", KINDS).await;
    let view = rig.backup_ends().await;
    assert_eq!(view.state, BackupState::Finished);
    assert_eq!(view.name, "renamed.user");
    assert_eq!(rig.cdn.fetched().len(), fetched);
    let listed = rig.service.profiles_list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].username, "renamed.user");
}

#[tokio::test]
async fn runs_one_backup_at_a_time() {
    let rig = signed_in(profiles(vec![sample()]));
    let _gate = rig.cdn.hold();
    rig.service.load("sample.user").await;
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    assert_eq!(rig.service.start_backup("sample.user", KINDS).await, busy());
    assert_eq!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await,
        busy()
    );
    assert_eq!(
        rig.service.start_tagged_backup("sample.user", KINDS).await,
        busy()
    );
    rig.backups.stop().await;
}

#[tokio::test]
async fn says_why_a_backup_cant_start() {
    let rig = signed_in(profiles(vec![sample(), shut_door(), no_highlights()]));
    let _gate = rig.cdn.hold();
    assert_eq!(
        rig.service.start_backup("nobody", KINDS).await,
        refused(&profile_showed_nothing("nobody"), StartReason::Error)
    );
    assert_eq!(
        rig.service.start_backup("shut.door", KINDS).await,
        refused("This account is private.", StartReason::Private)
    );
    assert_eq!(
        rig.service
            .start_highlights_backup("no.highlights", KINDS)
            .await,
        refused(NO_HIGHLIGHTS, StartReason::Empty)
    );
    // the pages opened only for those are closed again (each close runs on its own, so in any order)
    let mut closed = rig.closed().await;
    closed.sort();
    assert_eq!(closed, ["no.highlights", "nobody", "shut.door"]);
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    assert_eq!(rig.service.start_backup("sample.user", KINDS).await, busy());
    assert_eq!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await,
        busy()
    );
    rig.backups.stop().await;
}

#[tokio::test]
async fn says_nothing_showed_for_the_lowercased_name() {
    let rig = signed_in(profiles(vec![]));
    assert_eq!(
        rig.service.start_backup("No.Body", KINDS).await,
        refused(&profile_showed_nothing("no.body"), StartReason::Error)
    );
}

#[tokio::test]
async fn keeps_a_backed_up_profiles_page_open_until_its_backup_ends_even_when_another_profile_opens()
 {
    let rig = signed_in(profiles(vec![sample(), other_user()]));
    let _gate = rig.cdn.hold();
    rig.service.load("sample.user").await;
    rig.service.start_backup("sample.user", KINDS).await;
    rig.service.load("other.user").await;
    assert!(rig.closed().await.is_empty());
    rig.backups.stop().await;
    rig.settle().await;
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn continues_the_last_backup_of_whatever_kind_even_after_its_profile_was_left() {
    let rig = signed_in(profiles(vec![sample(), other_user()]));
    let _gate = rig.cdn.hold();
    assert_eq!(
        rig.backups.continue_last().await,
        StartResult::failed(NOTHING_TO_CONTINUE)
    );
    rig.service.load("sample.user").await;
    rig.service.start_backup("sample.user", KINDS).await;
    rig.service.load("other.user").await;
    rig.backups.stop().await;
    assert_eq!(rig.backups.continue_last().await, StartResult::Ok);
    let view = rig.backups.view().unwrap();
    assert_eq!(view.state, BackupState::Running);
    assert_eq!(view.name, "sample.user");
    rig.backups.stop().await;
}

#[tokio::test]
async fn forgets_a_profile_from_the_list_along_with_its_ledger() {
    let rig = signed_in(profiles(vec![sample()]));
    rig.service.load("sample.user").await;
    rig.service.start_backup("sample.user", KINDS).await;
    rig.backup_ends().await;
    rig.service.remove(SAMPLE_ID).unwrap();
    assert!(rig.service.profiles_list().is_empty());
    assert!(!rig.ledger_exists("profile-5100000000000000001"));
}

// --- tagged posts (the TS tests them only through the screen's jobs) ---

fn with_tagged(tagged: Result<Vec<Vec<SavedPost>>, SavedErrorKind>) -> Site {
    profiles(vec![ProfileSpec { tagged, ..sample() }])
}

#[tokio::test]
async fn backs_up_tagged_posts_into_their_own_folder_keyed_by_the_accounts_number() {
    let rig = signed_in(with_tagged(Ok(vec![
        vec![photo_post("t1")],
        vec![photo_post("t2")],
    ])));
    assert_eq!(
        rig.service.start_tagged_backup("Sample.User", KINDS).await,
        StartResult::Ok
    );
    let view = rig.backup_ends().await;
    assert_eq!(view.state, BackupState::Finished);
    assert_eq!(view.kind, BackupKind::Tagged);
    assert_eq!(view.name, "sample.user · Tagged");
    assert_eq!((view.done, view.saved), (2, 2));
    assert_eq!(
        rig.files(&["Instagram", "sample.user", "Tagged"]),
        ["t1.jpg", "t2.jpg"]
    );
    assert!(rig.ledger_exists("tagged-5100000000000000001"));
    // the profile's page told its number and went; the tagged page went with the backup
    assert_eq!(rig.closed().await, ["sample.user"]);
    let log = rig.fake.log();
    assert_eq!(log.tagged_opened, ["sample.user"]);
    assert_eq!(log.tagged_closed, ["sample.user"]);
    drop(log);
    assert_eq!(rig.service.profiles_list()[0].saved, 2);
}

#[tokio::test]
async fn puts_tagged_posts_beside_the_accounts_folder_when_not_kept_per_account() {
    let rig = signed_in(with_tagged(Ok(vec![vec![photo_post("t1")]])));
    rig.by_account.store(false, Ordering::SeqCst);
    assert!(
        rig.service
            .start_tagged_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    rig.backup_ends().await;
    assert_eq!(
        rig.files(&["Instagram", "sample.user · Tagged"]),
        ["t1.jpg"]
    );
    assert_eq!(
        rig.service.highlights_folder("sample.user"),
        rig.dl(&["Instagram", "sample.user · Highlights"])
    );
}

#[tokio::test]
async fn opens_no_tagged_page_without_a_session() {
    let rig = rig(with_tagged(Ok(vec![vec![photo_post("t1")]])));
    assert_eq!(
        rig.service.start_tagged_backup("sample.user", KINDS).await,
        refused(TAGGED_NEEDS_SIGN_IN, StartReason::SignInRequired)
    );
    assert!(rig.fake.opened().is_empty());
    assert!(rig.fake.log().tagged_opened.is_empty());
}

#[tokio::test]
async fn says_a_profile_has_no_tagged_posts_and_closes_the_tagged_page() {
    let rig = signed_in(with_tagged(Ok(vec![vec![]])));
    assert_eq!(
        rig.service.start_tagged_backup("sample.user", KINDS).await,
        refused(NO_TAGGED, StartReason::Empty)
    );
    rig.service.pages_closed().await;
    assert_eq!(rig.fake.log().tagged_closed, ["sample.user"]);
    assert!(rig.backups.view().is_none());
}

#[tokio::test]
async fn says_why_a_tagged_page_couldnt_be_backed_up() {
    for (kind, answer) in [
        (
            SavedErrorKind::BadAnswer,
            refused(&tagged_unreadable("sample.user"), StartReason::Unreadable),
        ),
        (
            SavedErrorKind::SignedOut,
            refused("Sign in to Instagram again.", StartReason::SignInRequired),
        ),
        (SavedErrorKind::RateLimited, slowed()),
    ] {
        let rig = signed_in(with_tagged(Err(kind)));
        assert_eq!(
            rig.service.start_tagged_backup("sample.user", KINDS).await,
            answer
        );
        rig.service.pages_closed().await;
        assert_eq!(rig.fake.log().tagged_closed, ["sample.user"]);
        // its slow-down holds the account
        assert_eq!(rig.pacer.held(), kind == SavedErrorKind::RateLimited);
    }
}

#[tokio::test]
async fn opens_no_tagged_page_of_a_private_profile_or_while_instagrams_slow_down_holds() {
    let rig = signed_in(profiles(vec![shut_door()]));
    assert_eq!(
        rig.service.start_tagged_backup("shut.door", KINDS).await,
        refused("This account is private.", StartReason::Private)
    );
    rig.pacer.hold();
    assert_eq!(
        rig.service.start_tagged_backup("shut.door", KINDS).await,
        slowed()
    );
    assert!(rig.fake.log().tagged_opened.is_empty());
    assert_eq!(rig.fake.opened(), ["shut.door"]);
}

#[tokio::test]
async fn continues_a_tagged_backup_through_a_tagged_page_of_its_own() {
    let rig = signed_in(with_tagged(Ok(vec![vec![photo_post("t1")]])));
    let gate = rig.cdn.hold();
    assert!(
        rig.service
            .start_tagged_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    rig.backups.stop().await;
    rig.settle().await;
    assert_eq!(rig.backups.continue_last().await, StartResult::Ok);
    assert_eq!(rig.backups.view().unwrap().kind, BackupKind::Tagged);
    gate.send(true).unwrap();
    assert_eq!(rig.backup_ends().await.state, BackupState::Finished);
    assert_eq!(rig.fake.log().tagged_opened.len(), 2);
}

/// TS: a sign-out clears the pages' partition. Here a tagged backup going on from a tagged page opened with the
/// session (one started in the sign-out's gap, after its stop of the backups) is stopped, and its page goes when it
/// has ended.
#[tokio::test]
async fn stops_a_tagged_backup_whose_page_was_opened_with_the_session_when_signed_out() {
    let rig = signed_in(with_tagged(Ok(vec![vec![photo_post("t1")]])));
    let _held = rig.cdn.hold();
    assert!(
        rig.service
            .start_tagged_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    rig.session.write().unwrap().clear().unwrap();
    rig.service.reopen_signed_out();
    assert_eq!(rig.backup_ends().await.state, BackupState::Stopped);
    assert_eq!(rig.fake.log().tagged_closed, ["sample.user"]);
}

#[tokio::test]
async fn opens_the_tagged_page_in_the_accounts_pace_after_the_profiles() {
    let rig = signed_in(with_tagged(Ok(vec![vec![photo_post("t1")]])));
    // a request a moment ago (a grid's page, say) took the account's slot: the next is 1.5 s later
    rig.pacer.pace(None).await;
    assert!(
        rig.service
            .start_tagged_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    // the profile's page, signed in, is no paced request of its own; the tagged page waits for the next slot
    assert_eq!(rig.fake.opened_at(), [0]);
    assert_eq!(rig.fake.log().tagged_opened_at, [1500]);
    rig.backup_ends().await;
}

// --- Instagram highlights ---

const H2: &str = "17900000000000002";
const H3: &str = "17900000000000003";
const H4: &str = "17900000000000004";

fn tray() -> Vec<Highlight> {
    vec![
        Highlight {
            cover: Some("https://cdn.example/h2.jpg".into()),
            ..highlight(H2, "Summer")
        },
        Highlight {
            cover: Some("https://cdn.example/h3.jpg".into()),
            ..highlight(H3, "Winter")
        },
    ]
}

/// A profile with two highlights, its page signed in, the profile opened; `stories` is what each highlight's page
/// shows (TS `fakeHighlights`).
async fn highlights_open(stories: &[(&str, FindOutcome)]) -> Rig {
    let spec = ProfileSpec {
        highlights: Some(tray()),
        ..ProfileSpec::new(
            InstagramProfile {
                id: SAMPLE_ID.into(),
                username: "sample.user".into(),
                full_name: "Sample User".into(),
                is_private: false,
                following: true,
                picture: None,
                post_count: Some(3),
            },
            vec![vec![]],
        )
    };
    let rig = signed_in(profiles(vec![spec]));
    for (id, shown) in stories {
        rig.fake.show(id, shown.clone());
    }
    rig.service.load("sample.user").await;
    rig
}

fn stories(ids: &[&str]) -> FindOutcome {
    items(ids.iter().map(|id| story(id)).collect())
}

fn landing() -> FindOutcome {
    FindOutcome::SignedOut { at: None }
}

#[tokio::test]
async fn reads_the_picked_highlights_stories_in_pick_order_for_the_highlights_folder() {
    let rig = highlights_open(&[(H2, stories(&["s1", "s2"])), (H3, stories(&["s3"]))]).await;
    assert_eq!(
        rig.service.load_highlight(H3).await,
        HighlightResult::Stories { count: 1 }
    );
    assert_eq!(
        rig.service.load_highlight(H2).await,
        HighlightResult::Stories { count: 2 }
    );
    assert_eq!(
        media_ids(&rig.service.picked_stories(&ids(&[H3, H2]))),
        ["s3", "s1", "s2"]
    );
    assert_eq!(
        rig.service.highlights_folder("sample.user"),
        rig.dl(&["Instagram", "sample.user", "Highlights"])
    );
}

#[tokio::test]
async fn skips_a_highlight_that_shows_nothing() {
    let rig = highlights_open(&[(H2, stories(&["s1"])), (H3, FindOutcome::Nothing)]).await;
    assert_eq!(
        rig.service.load_highlight(H3).await,
        HighlightResult::Nothing
    );
    rig.service.load_highlight(H2).await;
    assert_eq!(
        media_ids(&rig.service.picked_stories(&ids(&[H3, H2]))),
        ["s1"]
    );
    assert!(rig.service.picked_stories(&ids(&[H3])).is_empty());
}

#[tokio::test]
async fn answers_signed_out_holding_nothing_when_a_highlights_page_is_instagrams_sign_in_page() {
    let rig = highlights_open(&[(H2, landing())]).await;
    assert_eq!(
        rig.service.load_highlight(H2).await,
        HighlightResult::SignedOut
    );
    assert!(!rig.pacer.held());
}

#[tokio::test]
async fn reads_highlights_one_at_a_time_in_the_accounts_pace() {
    let rig = highlights_open(&[(H2, stories(&["s1"])), (H3, stories(&["s3"]))]).await;
    rig.service.load_highlight(H2).await;
    rig.service.load_highlight(H3).await;
    let gap = diffs(&rig.fake.read_at())[0];
    assert!(gap >= 1500, "{gap}");
    // signed in, no read slot's 3–6 s
    assert!(gap < 3000, "{gap}");
}

#[tokio::test]
async fn backs_every_highlight_up_into_its_folder_by_story_counting_highlights() {
    let rig = highlights_open(&[(H2, stories(&["s1", "s2"])), (H3, stories(&["s3"]))]).await;
    assert_eq!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await,
        StartResult::Ok
    );
    let view = rig.backup_ends().await;
    assert_eq!(view.state, BackupState::Finished);
    assert_eq!(view.kind, BackupKind::Highlights);
    assert_eq!(view.name, "sample.user · Highlights");
    assert_eq!((view.done, view.left, view.saved), (2, Some(0), 3));
    assert_eq!(
        rig.files(&["Instagram", "sample.user", "Highlights"]),
        ["s1.jpg", "s2.jpg", "s3.jpg"]
    );
    assert!(rig.ledger_exists("highlights-5100000000000000001"));
    assert_eq!(rig.service.profiles_list()[0].saved, 3);
}

#[tokio::test]
async fn closes_the_page_a_highlights_backup_opened_for_itself_once() {
    // the profile isn't open: the backup opens a page for the tray, which it no longer needs once read
    let spec = ProfileSpec {
        highlights: Some(tray()),
        ..sample()
    };
    let rig = signed_in(profiles(vec![spec]));
    rig.fake.show(H2, stories(&["s1"]));
    rig.fake.show(H3, stories(&["s3"]));
    assert_eq!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await,
        StartResult::Ok
    );
    assert_eq!(rig.backup_ends().await.state, BackupState::Finished);
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn goes_through_every_highlight_on_a_later_run_and_saves_only_a_new_story() {
    let rig = highlights_open(&[(H2, stories(&["s1"])), (H3, stories(&["s3"]))]).await;
    rig.service
        .start_highlights_backup("sample.user", KINDS)
        .await;
    rig.backup_ends().await;
    rig.fake.show(H2, stories(&["s1", "s4"]));
    let fetched = rig.cdn.fetched().len();
    let read = rig.fake.read().len();
    rig.service
        .start_highlights_backup("sample.user", KINDS)
        .await;
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.saved), (BackupState::Finished, 1));
    assert_eq!(rig.cdn.fetched()[fetched..], [format!("{CDN}/s4.jpg")]);
    assert_eq!(rig.fake.read()[read..], [H2, H3]);
}

#[tokio::test]
async fn counts_a_highlight_that_shows_nothing_as_failed_and_tries_it_again_next_run() {
    let rig = highlights_open(&[(H2, stories(&["s1"])), (H3, FindOutcome::Nothing)]).await;
    rig.service
        .start_highlights_backup("sample.user", KINDS)
        .await;
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed),
        (BackupState::Finished, 1, 1)
    );
    rig.fake.show(H3, stories(&["s3"]));
    rig.service
        .start_highlights_backup("sample.user", KINDS)
        .await;
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed, view.saved),
        (BackupState::Finished, 2, 0, 1)
    );
}

#[tokio::test]
async fn stops_the_backup_as_signed_out_when_a_highlights_page_asks_to_sign_in() {
    let rig = highlights_open(&[(H2, stories(&["s1"])), (H3, landing())]).await;
    rig.service
        .start_highlights_backup("sample.user", KINDS)
        .await;
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.saved), (BackupState::SignedOut, 1));
}

// --- signed out, and a folder per account ---

fn item(id: &str) -> InstagramItem {
    InstagramItem {
        owner: Some("sample.user".into()),
        ..story(id)
    }
}

/// sample.user seen signed out: C1 and C2 on its first page, C3 on its second; each post's own page shows `OWN`.
fn listing() -> Vec<Vec<SavedPost>> {
    vec![
        vec![signed_out_cover("p1", "C1"), signed_out_cover("p2", "C2")],
        vec![signed_out_cover("p3", "C3")],
    ]
}

fn signed_out_with(
    profile: InstagramProfile,
    pages: Vec<(&str, FindOutcome)>,
    listing: Vec<Vec<SavedPost>>,
    tray: Vec<Vec<Highlight>>,
) -> Rig {
    let rig = rig(Site::SignedOut {
        profile,
        listing,
        tray,
    });
    for (key, shown) in pages {
        rig.fake.show(key, shown);
    }
    rig
}

fn one_tray() -> Vec<Vec<Highlight>> {
    vec![vec![highlight(H2, "Summer")]]
}

fn own() -> Vec<(&'static str, FindOutcome)> {
    vec![
        ("C1", items(vec![item("a"), item("b")])),
        ("C2", items(vec![item("c")])),
        ("C3", items(vec![item("d")])),
    ]
}

fn signed_out_backup() -> Rig {
    signed_out_with(public_profile(), own(), listing(), one_tray())
}

fn walls(rig: &Rig, wall: impl Fn(&InstagramLink) -> bool + Send + Sync + 'static) {
    rig.fake.tweaks().find = Some(Arc::new(
        move |link, found| {
            if wall(link) { landing() } else { found }
        },
    ));
}

fn post_is(code: &'static str) -> impl Fn(&InstagramLink) -> bool + Send + Sync {
    move |link| matches!(link, InstagramLink::Post { code: c } if c == code)
}

fn opened_with(rig: &Rig) -> Vec<(String, Vec<String>)> {
    rig.fake.opened_with()
}

fn by(username: &str, cookies: &[&str]) -> (String, Vec<String>) {
    (
        username.to_string(),
        cookies.iter().map(|c| c.to_string()).collect(),
    )
}

#[tokio::test]
async fn opens_a_public_profile_without_a_session_as_instagram_shows_it_to_signed_out_visitors() {
    let rig = signed_out_with(public_profile(), vec![], listing(), one_tray());
    assert_eq!(
        rig.service.load("sample.user").await,
        ProfileResult::Profile {
            profile: public_profile(),
            highlights: vec![highlight(H2, "Summer")],
            limited: Some(true),
        }
    );
    assert_eq!(opened_with(&rig), [by("sample.user", &[])]);
}

#[tokio::test]
async fn reads_picked_posts_from_their_own_pages_when_only_their_covers_are_known_skipping_those_that_show_nothing()
 {
    let rig = signed_out_with(
        public_profile(),
        vec![("C1", items(vec![item("a"), item("b")]))],
        vec![vec![
            signed_out_cover("p1", "C1"),
            signed_out_cover("p2", "C2"),
        ]],
        one_tray(),
    );
    rig.service.load("sample.user").await;
    rig.service.page("sample.user", None).await;
    let picked = rig.service.read_picks(&ids(&["p2", "p1"])).await.unwrap();
    assert_eq!(rig.fake.read(), ["C2", "C1"]);
    assert_eq!(media_ids(&picked), ["a", "b"]);
    assert!(
        rig.service
            .read_picks(&ids(&["p2"]))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn backs_a_profile_up_without_a_session_reading_each_post_from_its_own_page_into_its_usernames_folder()
 {
    let rig = signed_out_backup();
    assert_eq!(
        rig.service.start_backup("sample.user", KINDS).await,
        StartResult::Ok
    );
    let view = rig.backup_ends().await;
    assert_eq!(view.state, BackupState::Finished);
    assert_eq!(
        (view.kind, view.name.as_str()),
        (BackupKind::Profile, "sample.user")
    );
    assert_eq!((view.done, view.failed, view.saved), (3, 0, 4));
    assert_eq!(
        rig.files(&["Instagram", "sample.user"]),
        ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]
    );
    assert_eq!(opened_with(&rig), [by("sample.user", &[])]);
    assert_eq!(rig.fake.asked_cursors(), [None, Some("1".to_string())]);
    assert_eq!(rig.fake.read(), ["C1", "C2", "C3"]);
    let listed = rig.service.profiles_list();
    assert_eq!(
        (
            listed[0].id.as_str(),
            listed[0].username.as_str(),
            listed[0].saved
        ),
        (SAMPLE_ID, "sample.user", 4)
    );
    // the page it opened goes with the backup
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn reads_no_page_for_a_post_known_by_its_cover_whose_code_is_empty() {
    // as the TS `!code`: an empty code is none, so there is no page to read
    let rig = signed_out_with(
        public_profile(),
        own(),
        vec![vec![
            signed_out_cover("p1", "C1"),
            signed_out_cover("p0", ""),
            signed_out_cover("p2", "C2"),
        ]],
        one_tray(),
    );
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed),
        (BackupState::Finished, 2, 1)
    );
    assert_eq!(rig.fake.read(), ["C1", "C2"]);
}

#[tokio::test]
async fn reads_a_signed_out_backups_pages_one_at_a_time_in_the_read_slot_it_shares_3_to_6_s_apart()
{
    let rig = signed_out_backup();
    rig.service.load("sample.user").await;
    rig.service.page("sample.user", None).await;
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    // a pick read from the screen meanwhile takes its turn in the same slot
    let service = rig.service.clone();
    let picked = tokio::spawn(async move { service.read_picks(&ids(&["p2"])).await });
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 3));
    assert!(picked.await.unwrap().is_ok());
    assert_eq!(rig.fake.read().iter().filter(|c| *c == "C2").count(), 2);
    assert_eq!(rig.fake.0.most.load(Ordering::SeqCst), 1);
    // the listing's next page is a page read too
    let mut pages = [rig.fake.read_at(), rig.fake.next_pages_at()].concat();
    pages.sort_unstable();
    assert_eq!(pages.len(), 5);
    for gap in diffs(&pages) {
        assert!(gap >= 3000, "{pages:?}");
    }
}

#[tokio::test]
async fn still_refuses_a_private_profile_with_or_without_a_session_closing_the_page_it_opened() {
    let rig = signed_out_with(
        InstagramProfile {
            is_private: true,
            ..public_profile()
        },
        own(),
        listing(),
        one_tray(),
    );
    let shut = refused("This account is private.", StartReason::Private);
    assert_eq!(rig.service.start_backup("sample.user", KINDS).await, shut);
    assert_eq!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await,
        shut
    );
    // signed in, yet the page came as signed-out visitors see it
    rig.sign_in_with(&[cookie("sessionid", "s")]);
    assert_eq!(rig.service.start_backup("sample.user", KINDS).await, shut);
    assert_eq!(rig.fake.opened().len(), 3);
    assert_eq!(
        rig.closed().await,
        ["sample.user", "sample.user", "sample.user"]
    );
    assert!(rig.fake.read().is_empty());
}

#[tokio::test]
async fn stops_a_signed_out_backup_at_instagrams_login_wall_on_a_posts_page_holding_the_account_and_keeps_what_it_saved()
 {
    let rig = signed_out_backup();
    walls(&rig, post_is("C2"));
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed),
        (BackupState::RateLimited, 1, 0)
    );
    assert!(rig.pacer.held());
    assert_eq!(rig.fake.read(), ["C1", "C2"]);
    assert_eq!(rig.fake.asked_cursors(), [None]);
    assert_eq!(rig.files(&["Instagram", "sample.user"]), ["a.jpg", "b.jpg"]);
}

#[tokio::test]
async fn takes_a_listing_page_that_asks_to_sign_in_without_a_session_for_the_login_wall() {
    let rig = signed_out_backup();
    rig.fake.tweaks().next_pages_fail = Some(SavedErrorKind::SignedOut);
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::RateLimited, 2));
    assert!(rig.pacer.held());
}

#[tokio::test]
async fn takes_a_profiles_page_landing_on_sign_in_for_the_login_wall_without_a_session_and_for_an_expired_session_with_one()
 {
    let rig = signed_out_with(public_profile(), vec![], listing(), one_tray());
    rig.fake.tweaks().profile_fails = Some(SavedErrorKind::SignedOut);
    assert_eq!(
        rig.service.start_backup("sample.user", KINDS).await,
        slowed()
    );
    assert!(rig.pacer.held());
    rig.clock.wait(MINUTES_2, None).await;
    rig.sign_in_with(&[cookie("sessionid", "s")]);
    assert_eq!(
        rig.service.start_backup("sample.user", KINDS).await,
        refused("Sign in to Instagram again.", StartReason::SignInRequired)
    );
    assert!(!rig.pacer.held());
    assert_eq!(rig.closed().await, ["sample.user", "sample.user"]);
}

#[tokio::test]
async fn takes_the_screens_profile_page_landing_on_sign_in_for_the_login_wall_without_a_session_and_for_an_expired_session_with_one()
 {
    let rig = signed_out_with(public_profile(), vec![], listing(), one_tray());
    rig.fake.tweaks().profile_fails = Some(SavedErrorKind::SignedOut);
    assert_eq!(
        rig.service.load("sample.user").await,
        ProfileResult::RateLimited
    );
    assert!(rig.pacer.held());
    rig.clock.wait(MINUTES_2, None).await;
    rig.sign_in_with(&[cookie("sessionid", "s")]);
    assert_eq!(
        rig.service.load("sample.user").await,
        ProfileResult::SignedOut
    );
    assert!(!rig.pacer.held());
    // a page that failed isn't kept
    assert_eq!(rig.closed().await, ["sample.user", "sample.user"]);
}

#[tokio::test]
async fn opens_the_profiles_page_afresh_with_the_session_on_the_screens_next_load_once_signed_in_its_grid_paging_on_until_then()
 {
    let rig = signed_out_with(public_profile(), vec![], listing(), one_tray());
    assert!(matches!(
        rig.service.load("sample.user").await,
        ProfileResult::Profile {
            limited: Some(true),
            ..
        }
    ));
    rig.sign_in_with(&[cookie("sessionid", "s")]);
    rig.service.reopen_signed_in();
    assert!(matches!(
        rig.service.page("sample.user", Some("1")).await,
        SavedPageResult::Page { .. }
    ));
    assert!(rig.closed().await.is_empty());
    rig.service.load("sample.user").await;
    assert_eq!(rig.closed().await, ["sample.user"]);
    assert_eq!(
        opened_with(&rig),
        [by("sample.user", &[]), by("sample.user", &["sessionid"])]
    );
}

#[tokio::test]
async fn backs_up_from_a_page_of_its_own_with_the_session_when_signed_in_after_the_screen_opened_the_profile_signed_out()
 {
    let rig = signed_out_backup();
    rig.service.load("sample.user").await;
    rig.sign_in_with(&[cookie("sessionid", "s")]);
    rig.service.reopen_signed_in();
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 3));
    assert_eq!(
        opened_with(&rig),
        [by("sample.user", &[]), by("sample.user", &["sessionid"])]
    );
    // the backup's page went with it; the screen's stays until its next load
    assert_eq!(rig.closed().await, ["sample.user"]);
    assert!(matches!(
        rig.service.page("sample.user", Some("1")).await,
        SavedPageResult::Page { .. }
    ));
}

#[tokio::test]
async fn keeps_a_running_signed_out_backups_page_when_signed_in_meanwhile() {
    let rig = signed_out_backup();
    let gate = rig.cdn.hold();
    rig.service.load("sample.user").await;
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    rig.sign_in_with(&[cookie("sessionid", "s")]);
    rig.service.reopen_signed_in();
    assert!(rig.closed().await.is_empty());
    gate.send(true).unwrap();
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 3));
    assert_eq!(rig.fake.opened().len(), 1);
    // once that backup ends, the screen's next load opens the profile afresh with the session
    rig.settle().await;
    assert!(rig.closed().await.is_empty());
    rig.service.load("sample.user").await;
    assert_eq!(rig.closed().await, ["sample.user"]);
    assert_eq!(
        opened_with(&rig),
        [by("sample.user", &[]), by("sample.user", &["sessionid"])]
    );
}

#[tokio::test]
async fn answers_no_part_of_the_picks_when_instagram_pushes_back_partway() {
    let rig = signed_out_with(public_profile(), own(), listing(), one_tray());
    walls(&rig, post_is("C2"));
    rig.service.load("sample.user").await;
    rig.service.page("sample.user", None).await;
    // without a session: Instagram's login wall, which holds the account
    let err = rig
        .service
        .read_picks(&ids(&["p1", "p2"]))
        .await
        .unwrap_err();
    assert_eq!(kind(&err), Some(SavedErrorKind::RateLimited));
    assert_eq!(rig.fake.read(), ["C1", "C2"]);
    assert!(rig.pacer.held());
    // nothing is read while it holds
    let err = rig.service.read_picks(&ids(&["p1"])).await.unwrap_err();
    assert_eq!(kind(&err), Some(SavedErrorKind::RateLimited));
    assert_eq!(rig.fake.read().len(), 2);
    // with one: the session expired
    rig.clock.wait(MINUTES_2, None).await;
    rig.sign_in_with(&[cookie("sessionid", "s")]);
    let err = rig
        .service
        .read_picks(&ids(&["p1", "p2"]))
        .await
        .unwrap_err();
    assert_eq!(kind(&err), Some(SavedErrorKind::SignedOut));
    assert!(!rig.pacer.held());
}

/// The post's or highlight's page with this key fails to open, saying `why`.
fn fails_to_open(rig: &Rig, key: &'static str, why: &'static str) {
    rig.fake.tweaks().find = Some(Arc::new(move |link, found| match link {
        InstagramLink::Post { code } if code == key => FindOutcome::Failed(why.into()),
        InstagramLink::Highlight { id } if id == key => FindOutcome::Failed(why.into()),
        _ => found,
    }));
}

/// A page that failed to open this once (the browser was slow to start).
const SLOW_START: &str = "The browser didn't start in time.";

#[tokio::test]
async fn answers_no_part_of_the_picks_and_says_why_when_no_browser_is_installed() {
    // no page will ever open: the picks end with the reason
    let rig = signed_out_with(public_profile(), own(), listing(), one_tray());
    fails_to_open(&rig, "C2", NO_BROWSER);
    rig.service.load("sample.user").await;
    rig.service.page("sample.user", None).await;
    let err = rig
        .service
        .read_picks(&ids(&["p1", "p2"]))
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), NO_BROWSER);
    assert_eq!(kind(&err), None);
    assert!(!rig.pacer.held());
}

#[tokio::test]
async fn leaves_out_a_picked_post_whose_page_failed_to_open_otherwise() {
    let rig = signed_out_with(public_profile(), own(), listing(), one_tray());
    fails_to_open(&rig, "C2", SLOW_START);
    rig.service.load("sample.user").await;
    rig.service.page("sample.user", None).await;
    let picked = rig.service.read_picks(&ids(&["p1", "p2"])).await.unwrap();
    assert_eq!(media_ids(&picked), ["a", "b"]);
}

#[tokio::test]
async fn ends_a_signed_out_backup_with_the_reason_when_no_browser_is_installed() {
    let rig = signed_out_backup();
    fails_to_open(&rig, "C2", NO_BROWSER);
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.error.as_deref()),
        (BackupState::Failed, 1, Some(NO_BROWSER))
    );
    assert_eq!(rig.fake.read(), ["C1", "C2"]);
}

#[tokio::test]
async fn counts_a_post_whose_page_failed_to_open_otherwise_as_failed_and_goes_on() {
    let rig = signed_out_backup();
    fails_to_open(&rig, "C2", SLOW_START);
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed, view.error),
        (BackupState::Finished, 2, 1, None)
    );
    assert_eq!(rig.fake.read(), ["C1", "C2", "C3"]);
}

#[tokio::test]
async fn ends_a_highlights_backup_with_the_reason_when_no_browser_is_installed() {
    let rig = highlights_open(&[(H2, stories(&["s1"])), (H3, stories(&["s3"]))]).await;
    fails_to_open(&rig, H3, NO_BROWSER);
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.error.as_deref()),
        (BackupState::Failed, 1, Some(NO_BROWSER))
    );
}

#[tokio::test]
async fn counts_a_highlight_whose_page_failed_to_open_otherwise_as_failed_and_goes_on() {
    let rig = highlights_open(&[(H2, stories(&["s1"])), (H3, stories(&["s3"]))]).await;
    fails_to_open(&rig, H2, SLOW_START);
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed, view.error),
        (BackupState::Finished, 1, 1, None)
    );
    assert_eq!(rig.fake.read(), [H2, H3]);
}

#[tokio::test]
async fn opens_no_profile_page_for_a_backup_while_instagrams_slow_down_holds_continue_included_and_paces_the_page_it_opens_signed_out()
 {
    let rig = signed_out_backup();
    walls(&rig, post_is("C2"));
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    assert_eq!(rig.backup_ends().await.state, BackupState::RateLimited);
    assert_eq!(rig.backups.continue_last().await, slowed());
    assert_eq!(
        rig.service.start_backup("sample.user", KINDS).await,
        slowed()
    );
    assert_eq!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await,
        slowed()
    );
    assert_eq!(rig.fake.opened().len(), 1);
    // once the hold is over, the page it opens takes its slot in the account's pace
    rig.clock.wait(MINUTES_2, None).await;
    rig.fake.tweaks().find = None;
    rig.pacer.pace(None).await;
    let before = rig.clock.now();
    assert_eq!(rig.backups.continue_last().await, StartResult::Ok);
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 3));
    let opened = rig.fake.opened_at();
    assert_eq!(opened.len(), 2);
    assert!(opened[1] - before >= 1500);
}

/// A signed-out backup whose first read waits for the read slot, held meanwhile by another read during which
/// Instagram asks to slow down.
async fn slowed_while_waiting(listing: Vec<Vec<SavedPost>>) -> Rig {
    let rig = signed_out_with(public_profile(), own(), listing, one_tray());
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let lane = rig.lane.clone();
    let other = tokio::spawn(async move {
        lane.read(None, || async move {
            let _ = released.await;
        })
        .await
    });
    tokio::task::yield_now().await;
    // the service itself: a screen's profile backup is a job, whose start would wait for the slot too
    assert_eq!(
        rig.service.start_backup("sample.user", KINDS).await,
        StartResult::Ok
    );
    // the run's wait for the slot has no signal of its own: a short settle lets it get there first (on a slow
    // machine the hold may come before it, and the run then meets the slow-down at its first ask instead)
    tokio::time::sleep(Duration::from_millis(20)).await;
    rig.pacer.hold();
    release.send(()).unwrap();
    other.await.unwrap().unwrap();
    rig
}

#[tokio::test]
async fn reads_no_posts_page_once_a_slow_down_begins_while_a_signed_out_backup_waits_for_the_read_slot()
 {
    let rig = slowed_while_waiting(listing()).await;
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed),
        (BackupState::RateLimited, 0, 0)
    );
    assert!(rig.fake.read().is_empty());
    assert_eq!(rig.fake.asked_cursors(), [None]);
}

#[tokio::test]
async fn asks_for_no_listing_page_once_a_slow_down_begins_while_a_signed_out_backup_waits_for_the_read_slot()
 {
    let rig = slowed_while_waiting(vec![vec![], vec![signed_out_cover("p3", "C3")]]).await;
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::RateLimited, 0));
    assert!(rig.fake.read().is_empty());
    assert_eq!(rig.fake.asked_cursors(), [None]);
}

#[tokio::test]
async fn opens_a_highlights_stories_without_a_session_in_the_read_slot_and_the_accounts_pace() {
    let rig = signed_out_with(
        public_profile(),
        vec![
            (H2, items(vec![item("a"), item("b")])),
            (H3, items(vec![item("c")])),
        ],
        listing(),
        vec![vec![highlight(H2, "Summer"), highlight(H3, "Winter")]],
    );
    rig.service.load("sample.user").await;
    assert_eq!(
        rig.service.load_highlight(H2).await,
        HighlightResult::Stories { count: 2 }
    );
    assert_eq!(
        rig.service.load_highlight(H3).await,
        HighlightResult::Stories { count: 1 }
    );
    assert!(diffs(&rig.fake.read_at())[0] >= 3000);
    assert_eq!(
        media_ids(&rig.service.picked_stories(&ids(&[H3, H2]))),
        ["c", "a", "b"]
    );
}

fn three_trays() -> Vec<Vec<Highlight>> {
    vec![
        vec![highlight(H2, "Summer")],
        vec![highlight(H3, "Winter")],
        vec![highlight(H4, "Spring")],
    ]
}

#[tokio::test]
async fn shows_a_long_trays_first_page_when_the_profile_opens_reading_no_more_pages_of_it() {
    let rig = signed_out_with(public_profile(), vec![], listing(), three_trays());
    let loaded = rig.service.load("sample.user").await;
    assert_eq!(highlights_of(&loaded), [H2]);
    assert!(rig.fake.tray_asked().is_empty());
}

#[tokio::test]
async fn backs_a_profiles_highlights_up_without_a_session_paging_its_tray_as_it_goes_every_read_3_to_6_s_apart()
 {
    let rig = signed_out_with(
        public_profile(),
        vec![
            (H2, items(vec![item("a"), item("b")])),
            (H3, items(vec![item("c")])),
            (H4, items(vec![item("d")])),
        ],
        listing(),
        three_trays(),
    );
    assert_eq!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await,
        StartResult::Ok
    );
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.kind, view.done, view.failed, view.saved),
        (BackupState::Finished, BackupKind::Highlights, 3, 0, 4)
    );
    assert_eq!(
        rig.files(&["Instagram", "sample.user", "Highlights"]),
        ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]
    );
    assert_eq!(rig.fake.read(), [H2, H3, H4]);
    assert_eq!(opened_with(&rig), [by("sample.user", &[])]);
    let mut pages = [rig.fake.read_at(), rig.fake.tray_asked()].concat();
    pages.sort_unstable();
    assert_eq!(pages.len(), 5);
    for gap in diffs(&pages) {
        assert!(gap >= 3000, "{pages:?}");
    }
    // the page it opened goes with the backup
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn pages_a_tray_from_a_jobs_read_slot_without_deadlocking() {
    let rig = signed_out_with(
        public_profile(),
        vec![(H2, items(vec![item("a")])), (H3, items(vec![item("c")]))],
        listing(),
        vec![vec![highlight(H2, "Summer")], vec![highlight(H3, "Winter")]],
    );
    let service = rig.service.clone();
    let started = rig
        .lane
        .read(None, || {
            service.start_highlights_backup("sample.user", KINDS)
        })
        .await
        .unwrap();
    assert_eq!(started, StartResult::Ok);
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.saved),
        (BackupState::Finished, 2, 2)
    );
    assert_eq!(rig.fake.tray_asked().len(), 1);
}

fn thirty_trays() -> Vec<Vec<Highlight>> {
    (0..30)
        .map(|k| vec![highlight(&format!("1790000000000{k:04}"), &format!("h{k}"))])
        .collect()
}

#[tokio::test]
async fn pages_at_most_20_further_pages_of_a_tray() {
    let rig = signed_out_with(public_profile(), vec![], listing(), thirty_trays());
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed),
        (BackupState::Finished, 0, 21)
    );
    assert_eq!(rig.fake.tray_asked().len(), 20);
}

#[tokio::test]
async fn keeps_a_tray_whole_when_its_profile_is_opened_again_and_a_later_highlights_backup_goes_through_all_of_it()
 {
    let rig = signed_out_with(
        public_profile(),
        vec![(H2, items(vec![item("a")])), (H3, items(vec![item("c")]))],
        listing(),
        vec![vec![highlight(H2, "Summer")], vec![highlight(H3, "Winter")]],
    );
    rig.service.load("sample.user").await;
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    assert_eq!(rig.backup_ends().await.done, 2);
    let again = rig.service.load("sample.user").await;
    assert_eq!(highlights_of(&again), [H2, H3]);
    let read = rig.fake.read().len();
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 2));
    assert_eq!(rig.fake.read()[read..], [H2, H3]);
    assert_eq!(rig.fake.tray_asked().len(), 1);
}

#[tokio::test]
async fn goes_through_the_whole_tray_again_after_a_login_wall_mid_tray_with_no_reload_between_and_on_a_second_backup()
 {
    let rig = signed_out_with(
        public_profile(),
        vec![
            (H2, items(vec![item("a")])),
            (H3, items(vec![item("c")])),
            (H4, items(vec![item("d")])),
        ],
        listing(),
        three_trays(),
    );
    let wall = Arc::new(std::sync::Mutex::new(true));
    rig.fake.tweaks().find = Some(Arc::new(move |link, found| match link {
        InstagramLink::Highlight { id }
            if id == H3 && std::mem::take(&mut *wall.lock().unwrap()) =>
        {
            landing()
        }
        _ => found,
    }));
    rig.service.load("sample.user").await;
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::RateLimited, 1));
    rig.clock.wait(MINUTES_2, None).await;
    assert_eq!(rig.backups.continue_last().await, StartResult::Ok);
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed),
        (BackupState::Finished, 3, 0)
    );
    assert_eq!(rig.fake.read()[2..], [H2, H3, H4]);
    let read = rig.fake.read().len();
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 3));
    assert_eq!(rig.fake.read()[read..], [H2, H3, H4]);
}

#[tokio::test]
async fn leaves_the_count_of_a_highlights_backup_unset_while_its_tray_may_have_more_and_warns_when_the_20_page_cap_stops_it()
 {
    let rig = signed_out_with(public_profile(), vec![], listing(), thirty_trays());
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!(view.state, BackupState::Finished);
    assert_eq!(
        view.warning.as_deref(),
        Some("Instagram has more highlights than TurboDL read in one run.")
    );
    assert_eq!(view.left, None);
}

#[tokio::test]
async fn counts_a_highlights_backups_plan_from_the_tray_its_page_has_read_with_no_reload() {
    let rig = signed_out_with(
        public_profile(),
        vec![
            (H2, items(vec![item("a")])),
            (H3, items(vec![item("c")])),
            (H4, items(vec![item("d")])),
        ],
        listing(),
        three_trays(),
    );
    rig.service.load("sample.user").await;
    assert_eq!(rig.service.highlights_plan("sample.user").count, None);
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    assert_eq!(rig.backup_ends().await.done, 3);
    assert_eq!(rig.service.highlights_plan("sample.user").count, Some(3));
}

#[tokio::test]
async fn warns_when_a_tray_page_comes_back_empty_while_the_tray_has_more() {
    let rig = signed_out_with(
        public_profile(),
        vec![(H2, items(vec![item("a")]))],
        listing(),
        vec![
            vec![highlight(H2, "Summer")],
            vec![],
            vec![highlight(H4, "Spring")],
        ],
    );
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 1));
    assert_eq!(
        view.warning.as_deref(),
        Some("Instagram has more highlights than TurboDL read in one run.")
    );
    assert_eq!(rig.fake.tray_asked().len(), 1);
}

#[tokio::test]
async fn pages_no_tray_for_a_posts_backup() {
    let rig = signed_out_with(
        public_profile(),
        own(),
        listing(),
        vec![vec![highlight(H2, "Summer")], vec![highlight(H3, "Winter")]],
    );
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    let view = rig.backup_ends().await;
    assert_eq!((view.state, view.done), (BackupState::Finished, 3));
    assert!(rig.fake.tray_asked().is_empty());
}

#[tokio::test]
async fn holds_the_account_when_a_highlights_page_lands_on_the_login_wall_stopping_a_signed_out_highlights_backup_and_keeping_what_it_saved()
 {
    let rig = signed_out_with(
        public_profile(),
        vec![(H2, items(vec![item("a")])), (H3, items(vec![item("c")]))],
        listing(),
        vec![vec![
            highlight(H2, "Summer"),
            highlight(H3, "Winter"),
            highlight(H4, "Spring"),
        ]],
    );
    walls(
        &rig,
        |link| matches!(link, InstagramLink::Highlight { id } if id == H3),
    );
    assert!(
        rig.service
            .start_highlights_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    let view = rig.backup_ends().await;
    assert_eq!(
        (view.state, view.done, view.failed),
        (BackupState::RateLimited, 1, 0)
    );
    assert!(rig.pacer.held());
    assert_eq!(rig.fake.read(), [H2, H3]);
    assert_eq!(
        rig.files(&["Instagram", "sample.user", "Highlights"]),
        ["a.jpg"]
    );
}

#[tokio::test]
async fn answers_rate_limited_holding_the_account_when_a_highlight_opened_from_the_screen_lands_on_the_login_wall_without_a_session()
 {
    let rig = signed_out_with(public_profile(), vec![], listing(), one_tray());
    rig.fake.tweaks().find = Some(Arc::new(|_, _| landing()));
    rig.service.load("sample.user").await;
    assert_eq!(
        rig.service.load_highlight(H2).await,
        HighlightResult::RateLimited
    );
    assert!(rig.pacer.held());
    let read = rig.fake.read().len();
    assert_eq!(
        rig.service.load_highlight(H2).await,
        HighlightResult::RateLimited
    );
    assert_eq!(rig.fake.read().len(), read);
}

// --- beyond the TS tests ---

#[tokio::test]
async fn closes_pages_away_from_the_thread_that_let_them_go() {
    // a browser page's close blocks: never on a runtime's (here, the test's) thread
    let rig = signed_in(profiles(vec![sample(), other_user()]));
    rig.service.load("sample.user").await;
    rig.service.load("other.user").await;
    assert_eq!(rig.closed().await, ["sample.user"]);
    let here = std::thread::current().id();
    assert!(rig.fake.log().close_threads.iter().all(|t| *t != here));
}

#[test]
fn closes_a_page_let_go_outside_any_runtime_on_a_thread_of_its_own() {
    // the UI thread lets a page go: no runtime there, and the close may block
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rig = runtime.block_on(async {
        let rig = signed_in(profiles(vec![sample()]));
        rig.service.load("sample.user").await;
        rig
    });
    rig.service.close("sample.user");
    runtime.block_on(rig.service.pages_closed());
    assert_eq!(rig.fake.closed(), ["sample.user"]);
    let here = std::thread::current().id();
    assert!(rig.fake.log().close_threads.iter().all(|t| *t != here));
}

/// `work`, which must not wait for a page's teardown: done within a second while every close blocks.
async fn without_waiting_for_teardowns<T>(rig: &Rig, work: impl Future<Output = T>) -> T {
    let gate = rig.hold_closes();
    let done = tokio::time::timeout(Duration::from_secs(1), work).await;
    gate.open();
    rig.service.pages_closed().await;
    done.expect("it waited for a page's teardown")
}

#[tokio::test]
async fn opens_another_profile_without_waiting_for_the_last_ones_page_to_close() {
    let rig = signed_in(profiles(vec![sample(), other_user()]));
    rig.service.load("sample.user").await;
    let loaded = without_waiting_for_teardowns(&rig, rig.service.load("other.user")).await;
    assert!(is_profile(&loaded));
    assert_eq!(rig.fake.closed(), ["sample.user"]);
}

#[tokio::test]
async fn refuses_a_backup_without_waiting_for_its_page_to_close() {
    let rig = signed_in(profiles(vec![shut_door(), no_highlights()]));
    let refused_posts =
        without_waiting_for_teardowns(&rig, rig.service.start_backup("shut.door", KINDS)).await;
    assert_eq!(
        refused_posts,
        refused("This account is private.", StartReason::Private)
    );
    let refused_highlights = without_waiting_for_teardowns(
        &rig,
        rig.service.start_highlights_backup("no.highlights", KINDS),
    )
    .await;
    assert_eq!(
        refused_highlights,
        refused(NO_HIGHLIGHTS, StartReason::Empty)
    );
    let refused_nobody =
        without_waiting_for_teardowns(&rig, rig.service.start_backup("nobody", KINDS)).await;
    assert_eq!(
        refused_nobody,
        refused(&profile_showed_nothing("nobody"), StartReason::Error)
    );
    assert_eq!(rig.fake.closed(), ["shut.door", "no.highlights", "nobody"]);
}

#[tokio::test]
async fn refuses_an_empty_tagged_page_without_waiting_for_its_pages_to_close() {
    let rig = signed_in(with_tagged(Ok(vec![vec![]])));
    let refused_tagged =
        without_waiting_for_teardowns(&rig, rig.service.start_tagged_backup("sample.user", KINDS))
            .await;
    assert_eq!(refused_tagged, refused(NO_TAGGED, StartReason::Empty));
    assert_eq!(rig.fake.log().tagged_closed, ["sample.user"]);
}

#[tokio::test]
async fn ends_a_list_without_waiting_for_its_page_to_close() {
    let rig = signed_in(profiles(vec![sample()]));
    let listed = without_waiting_for_teardowns(
        &rig,
        rig.service.list_posts(
            "sample.user",
            PostListOptions {
                since: None,
                limit: None,
                known: Default::default(),
                cancel: CancellationToken::new(),
                on_post: Box::new(|_| {}),
            },
        ),
    )
    .await;
    assert!(matches!(listed, PostListOutcome::Done { .. }));
    assert_eq!(rig.fake.closed(), ["sample.user"]);
}

#[tokio::test]
async fn closes_the_screens_page_when_the_screen_closes_but_not_a_running_backups() {
    let rig = signed_in(profiles(vec![sample(), other_user()]));
    let gate = rig.cdn.hold();
    rig.service.load("other.user").await;
    // another profile's close leaves the open one alone
    rig.service.close("sample.user");
    assert!(rig.closed().await.is_empty());
    rig.service.close("Other.User");
    assert_eq!(rig.closed().await, ["other.user"]);
    rig.service.load("sample.user").await;
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    rig.service.close("sample.user");
    assert_eq!(rig.closed().await, ["other.user"]);
    // the backup's page goes with the backup
    gate.send(true).unwrap();
    rig.backup_ends().await;
    assert_eq!(rig.closed().await, ["other.user", "sample.user"]);
}

#[tokio::test]
async fn closes_every_page_it_holds_when_the_app_quits() {
    let rig = signed_in(with_tagged(Ok(vec![vec![photo_post("t1")]])));
    let _gate = rig.cdn.hold();
    assert!(
        rig.service
            .start_tagged_backup("sample.user", KINDS)
            .await
            .is_ok()
    );
    rig.service.load("sample.user").await;
    rig.service.close_all();
    rig.service.pages_closed().await;
    // the profile page the tagged backup read first, then the screen's; and the tagged page
    assert_eq!(rig.fake.closed(), ["sample.user", "sample.user"]);
    assert_eq!(rig.fake.log().tagged_closed, ["sample.user"]);
    rig.backups.stop().await;
    rig.settle().await;
    // nothing is closed twice once the backup ends
    assert_eq!(rig.fake.log().tagged_closed, ["sample.user"]);
}

#[tokio::test]
async fn closes_the_page_a_dropped_backup_start_opened() {
    let rig = signed_in(profiles(vec![sample()]));
    let (open, gate) = tokio::sync::watch::channel(false);
    rig.fake.tweaks().profile_gate = Some(gate);
    let service = rig.service.clone();
    let starting = tokio::spawn(async move { service.start_backup("sample.user", KINDS).await });
    for _ in 0..200 {
        if !rig.fake.opened().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    starting.abort();
    assert!(starting.await.unwrap_err().is_cancelled());
    assert_eq!(rig.closed().await, ["sample.user"]);
    drop(open);
}

#[tokio::test]
async fn closes_the_screens_old_page_when_a_dropped_load_left_it_open() {
    // a load whose caller went keeps its page as the screen's: the next profile lets it go
    let rig = signed_in(profiles(vec![sample(), other_user()]));
    let (open, gate) = tokio::sync::watch::channel(false);
    rig.fake.tweaks().profile_gate = Some(gate);
    let service = rig.service.clone();
    let loading = tokio::spawn(async move { service.load("sample.user").await });
    for _ in 0..200 {
        if !rig.fake.opened().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    loading.abort();
    let _ = loading.await;
    open.send(true).unwrap();
    rig.service.load("other.user").await;
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn says_why_when_no_browser_is_installed_and_shows_nothing_for_a_page_that_failed_to_open_otherwise()
 {
    let rig = signed_in(profiles(vec![sample()]));
    rig.service.load("sample.user").await;
    fails_to_open(&rig, H2, NO_BROWSER);
    assert_eq!(
        rig.service.load_highlight(H2).await,
        HighlightResult::Failed {
            message: NO_BROWSER.into()
        }
    );
    fails_to_open(&rig, H2, SLOW_START);
    assert_eq!(
        rig.service.load_highlight(H2).await,
        HighlightResult::Nothing
    );
}

#[tokio::test]
async fn answers_nothing_to_continue_once_the_service_is_gone() {
    let rig = signed_in(profiles(vec![sample()]));
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    rig.backup_ends().await;
    let Rig {
        service, backups, ..
    } = rig;
    drop(service);
    assert_eq!(
        backups.continue_last().await,
        StartResult::failed(NOTHING_TO_CONTINUE)
    );
}

fn video_post(id: &str) -> SavedPost {
    post(
        id,
        vec![InstagramItem {
            kind: InstagramMediaKind::Video,
            ..story(id)
        }],
    )
}

#[tokio::test]
async fn estimates_a_backup_from_at_most_500_posts_of_the_grid() {
    // 500 photos, then 100 videos the estimate never sees
    let posts: Vec<SavedPost> = (0..600)
        .map(|k| {
            if k < 500 {
                photo_post(&format!("p{k}"))
            } else {
                video_post(&format!("v{k}"))
            }
        })
        .collect();
    let spec = ProfileSpec::new(
        InstagramProfile {
            post_count: Some(2000),
            ..person(SAMPLE_ID, "sample.user")
        },
        vec![posts],
    );
    let rig = signed_in(profiles(vec![spec]));
    assert_eq!(rig.service.plan("sample.user").count, None);
    rig.service.load("sample.user").await;
    rig.service.page("sample.user", None).await;
    let plan = rig.service.plan("Sample.User");
    assert_eq!(plan.count, Some(2000));
    assert_eq!(plan.bytes, Some(2000.0 * 600_000.0));
    assert!(plan.large);
    assert!(!plan.resumes);
}

#[tokio::test]
async fn estimates_from_each_post_once_however_often_the_grid_showed_it() {
    // a photo and a video, then the photo again on the next page: the estimate is the mean of the two
    let spec = ProfileSpec::new(
        InstagramProfile {
            post_count: Some(10),
            ..person(SAMPLE_ID, "sample.user")
        },
        vec![
            vec![photo_post("p1"), video_post("v1")],
            vec![photo_post("p1")],
        ],
    );
    let rig = signed_in(profiles(vec![spec]));
    rig.service.load("sample.user").await;
    rig.service.page("sample.user", None).await;
    rig.service.page("sample.user", Some("1")).await;
    rig.service.page("sample.user", None).await;
    assert_eq!(
        rig.service.plan("sample.user").bytes,
        Some(10.0 * (600_000.0 + 8_000_000.0) / 2.0)
    );
}

/// A first backup whose item is still being written once it is stopped (its fetch ends only when the returned gate
/// opens), so a next start waits inside `Backups::start` for it to settle.
async fn stopped_but_unsettled(
    rig: &Rig,
    start: BoxFuture<'static, StartResult>,
) -> tokio::sync::watch::Sender<bool> {
    let gate = rig.cdn.hold_stubbornly();
    assert!(start.await.is_ok());
    for _ in 0..400 {
        if !rig.cdn.fetched().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!rig.cdn.fetched().is_empty());
    // stopped, not settled: its fetch goes on until the gate opens
    drop(rig.backups.stop());
    gate
}

/// Runs `start` until it waits inside `Backups::start` (once `ready` holds), then drops it.
async fn drop_waiting_start(
    rig: &Rig,
    start: BoxFuture<'static, StartResult>,
    ready: impl Fn(&Rig) -> bool,
) {
    let starting = tokio::spawn(start);
    for _ in 0..400 {
        if ready(rig) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(ready(rig));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !starting.is_finished(),
        "the start didn't wait for the stopped backup"
    );
    starting.abort();
    assert!(starting.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn closes_the_page_of_a_posts_backup_start_dropped_while_the_last_backup_settles() {
    let rig = signed_out_backup();
    let gate = stopped_but_unsettled(&rig, rig.service.start_backup("sample.user", KINDS)).await;
    drop_waiting_start(
        &rig,
        rig.service.start_backup("sample.user", KINDS),
        |rig| rig.fake.opened().len() == 2,
    )
    .await;
    // the first backup's page went as its end was seen; the second's with its dropped start
    assert_eq!(rig.closed().await, ["sample.user", "sample.user"]);
    gate.send(true).unwrap();
}

#[tokio::test]
async fn closes_the_page_of_a_highlights_backup_start_dropped_while_the_last_backup_settles() {
    let rig = posts_and_two_trays();
    let gate = stopped_but_unsettled(&rig, rig.service.start_backup("sample.user", KINDS)).await;
    // the tray has another page: the start keeps its page for it
    drop_waiting_start(
        &rig,
        rig.service.start_highlights_backup("sample.user", KINDS),
        |rig| rig.fake.opened().len() == 2,
    )
    .await;
    assert_eq!(rig.closed().await, ["sample.user", "sample.user"]);
    gate.send(true).unwrap();
}

#[tokio::test]
async fn closes_the_tagged_page_of_a_tagged_backup_start_dropped_while_the_last_backup_settles() {
    let rig = signed_in(with_tagged(Ok(vec![vec![photo_post("t1")]])));
    let gate = stopped_but_unsettled(&rig, rig.service.start_backup("sample.user", KINDS)).await;
    drop_waiting_start(
        &rig,
        rig.service.start_tagged_backup("sample.user", KINDS),
        |rig| {
            let log = rig.fake.log();
            log.asked.iter().any(|a| a.0 == "sample.user/tagged")
        },
    )
    .await;
    rig.service.pages_closed().await;
    assert_eq!(rig.fake.log().tagged_closed, ["sample.user"]);
    gate.send(true).unwrap();
}

#[tokio::test]
async fn answers_in_the_ts_shapes() {
    assert_eq!(
        serde_json::to_value(ProfileResult::Profile {
            profile: public_profile(),
            highlights: vec![],
            limited: Some(true)
        })
        .unwrap()["limited"],
        json!(true)
    );
    assert_eq!(
        serde_json::to_value(ProfileResult::Failed {
            message: "x".into()
        })
        .unwrap(),
        json!({ "type": "failed", "message": "x" })
    );
    assert_eq!(
        serde_json::to_value(HighlightResult::Stories { count: 2 }).unwrap(),
        json!({ "type": "stories", "count": 2 })
    );
    assert_eq!(
        serde_json::to_value(HighlightResult::RateLimited).unwrap(),
        json!({ "type": "rateLimited" })
    );
}

#[test]
fn works_on_any_runtime_thread() {
    fn send<T: Send>(_: &T) {}
    let rig = rig(profiles(vec![sample()]));
    let service = &rig.service;
    send(&service.load("sample.user"));
    send(&service.page("sample.user", None));
    let picks = ids(&["1"]);
    send(&service.read_picks(&picks));
    send(&service.load_highlight(H2));
    send(&service.start_backup("sample.user", KINDS));
    send(&service.start_highlights_backup("sample.user", KINDS));
    send(&service.start_tagged_backup("sample.user", KINDS));
    send(&service.pages_closed());
    let never = CancellationToken::new();
    send(&service.read_post_info("C1", &never));
}

#[tokio::test]
async fn keeps_the_profiles_list_file_in_the_electron_shape() {
    let rig = signed_in(profiles(vec![sample()]));
    rig.service.start_backup("sample.user", KINDS).await;
    rig.backup_ends().await;
    let text = fs::read_to_string(rig.user_data.join("instagram-profiles.json")).unwrap();
    let rows: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(rows[0]["id"], SAMPLE_ID);
    assert_eq!(rows[0]["username"], "sample.user");
    assert_eq!(rows[0]["picture"], "https://cdn.example/sample.jpg");
    // when it ran, on the service's clock
    assert!(rows[0]["lastRun"].is_i64());
}

/// sample.user seen signed out, its posts' and two highlights' pages showing items, its tray on two pages.
fn posts_and_two_trays() -> Rig {
    let mut pages = own();
    pages.push((H2, items(vec![item("h")])));
    pages.push((H3, items(vec![item("w")])));
    signed_out_with(
        public_profile(),
        pages,
        listing(),
        vec![vec![highlight(H2, "Summer")], vec![highlight(H3, "Winter")]],
    )
}

/// Starts the profile's highlights backup the moment its posts' backup shows it finished, as a job's next part
/// does: before that backup has settled.
struct NextPart {
    service: ProfileService,
    started: std::sync::Mutex<
        Option<tokio::sync::oneshot::Sender<tokio::task::JoinHandle<StartResult>>>,
    >,
}

impl BackupWatcher for NextPart {
    fn view(&self, view: &BackupView) {
        if view.kind != BackupKind::Profile || view.state != BackupState::Finished {
            return;
        }
        if let Some(started) = self.started.lock().unwrap().take() {
            let service = self.service.clone();
            let start =
                tokio::spawn(
                    async move { service.start_highlights_backup("sample.user", KINDS).await },
                );
            let _ = started.send(start);
        }
    }
}

/// A posts backup, then the highlights backup started from its final view; how the second ended.
async fn next_part_at_once(rig: &Rig) -> BackupView {
    let (started, start) = tokio::sync::oneshot::channel();
    let _watching = rig.backups.watch(Arc::new(NextPart {
        service: rig.service.clone(),
        started: std::sync::Mutex::new(Some(started)),
    }));
    assert!(rig.service.start_backup("sample.user", KINDS).await.is_ok());
    let start = start.await.unwrap();
    assert_eq!(start.await.unwrap(), StartResult::Ok);
    let view = rig.backup_ends().await;
    rig.settle().await;
    view
}

#[tokio::test]
async fn starts_the_next_backup_of_a_profile_from_the_last_ones_final_view_without_losing_its_page()
{
    // the posts backup's page is let go as that backup settles; the next part comes before that, and must neither
    // read from a page being closed nor leave one open
    let rig = posts_and_two_trays();
    let view = next_part_at_once(&rig).await;
    assert_eq!(
        (view.state, view.kind, view.done, view.error.as_deref()),
        (BackupState::Finished, BackupKind::Highlights, 2, None)
    );
    assert_eq!(rig.fake.closed().len(), rig.fake.opened().len());
    assert_eq!(rig.fake.tray_asked().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_the_next_backup_of_a_profile_from_the_last_ones_final_view_on_any_thread() {
    for round in 0..20 {
        let rig = posts_and_two_trays();
        let view = next_part_at_once(&rig).await;
        assert_eq!(
            (view.state, view.kind, view.done, view.error.as_deref()),
            (BackupState::Finished, BackupKind::Highlights, 2, None),
            "round {round}"
        );
        assert_eq!(
            rig.fake.closed().len(),
            rig.fake.opened().len(),
            "round {round}"
        );
    }
}
