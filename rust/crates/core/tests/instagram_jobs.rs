//! Instagram's jobs (TS `test/jobs/instagram-job.test.ts`), every case, the two read-slot ones too (also ported at the
//! lane's level in `instagram_lane.rs`, Task 8a: these check that a job's page reads go through that slot); plus "no
//! browser" on each of a job's paths, the plan warning's words, and what Rust checks at compile time.
//!
//! The TS cases run through the app's controller; here the rigs wire the same pieces: pages that answer what they are
//! told, a clock that moves only when it waits, the real pacer, read slot, backup slot, services and download manager
//! (from a local server). "A backup from the app's screens" is one started straight from the service, outside the
//! jobs' lane, as the Saved and Highlights screens start theirs.

mod instagram_jobs_rig;
mod instagram_profiles_rig;

use std::fs;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use instagram_jobs_rig::{AGENT, JobsRig, collections, jobs_rig, sorted, until};
use instagram_profiles_rig::{
    ProfileSpec, SLOW_DOWN, Site, items, profiles, signed_out_cover, signed_out_site, story,
};
use turbodl_core::instagram::backup::BackupState;
use turbodl_core::instagram::backups::BackupPlan;
use turbodl_core::instagram::driver::NO_BROWSER;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::options::JobOptions;
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_service::{ProfileResult, tagged_unreadable};
use turbodl_core::instagram::saved::{SavedErrorKind, SavedPost};
use turbodl_core::instagram::saved_service::{CollectionsResult, SavedPageResult};
use turbodl_core::instagram::texts::profile_showed_nothing;
use turbodl_core::jobs::backup_follower::READING;
use turbodl_core::jobs::instagram_job::{
    InstagramJobDeps, ProfileParts, is_plan_warning, plan_warning, profile_parts, run_instagram_job,
};
use turbodl_core::jobs::job_record::JobRecord;
use turbodl_core::jobs::model::{
    Job, JobEvent, JobEventBody, JobKind, JobReason, JobRequest, JobState,
};

const IGNORED: &str =
    "Instagram downloads go to TurboDL's Instagram folders; dir and name are ignored.";
const POST: &str = "https://www.instagram.com/p/C1abcDEF/";
const PROFILE_URL: &str = "https://www.instagram.com/sample.user/";
const SAVED: &str = "https://www.instagram.com/sample.user/saved/";
const SIGN_IN_TO_READ: &str = "Sign in to Instagram to read this link.";
const ONE_MISSED: &str = "1 post couldn't be saved; it's tried again on the next run.";

// --- data ---

fn person(id: &str, username: &str) -> InstagramProfile {
    InstagramProfile {
        id: id.into(),
        username: username.into(),
        full_name: "Sample User".into(),
        is_private: false,
        following: true,
        picture: None,
        post_count: Some(3),
    }
}

fn with_count(mut profile: InstagramProfile, count: i64) -> InstagramProfile {
    profile.post_count = Some(count);
    profile
}

fn private(mut profile: InstagramProfile) -> InstagramProfile {
    profile.is_private = true;
    profile.following = false;
    profile
}

fn image(url: &str, media_id: &str) -> InstagramItem {
    InstagramItem {
        kind: InstagramMediaKind::Image,
        url: url.into(),
        width: None,
        height: None,
        duration: None,
        thumbnail: None,
        media_id: Some(media_id.into()),
        shared: None,
        owner: None,
    }
}

fn video(url: &str, media_id: &str) -> InstagramItem {
    InstagramItem {
        kind: InstagramMediaKind::Video,
        ..image(url, media_id)
    }
}

fn post_of(id: &str, items: Vec<InstagramItem>) -> SavedPost {
    SavedPost {
        id: id.into(),
        code: None,
        cover: Some(format!("https://cdn.example/{id}.jpg")),
        items,
        pinned: None,
        unread: None,
        media_type: None,
        sign_in_only: None,
        taken_at: None,
        caption: None,
        tagged_users: None,
    }
}

/// A post of one picture, `https://cdn.example/<id>.jpg`.
fn photo(id: &str) -> SavedPost {
    post_of(
        id,
        vec![image(&format!("https://cdn.example/{id}.jpg"), id)],
    )
}

/// sample.user: posts 1 and 2 on the first page, 3 on the second.
fn sample() -> ProfileSpec {
    ProfileSpec::new(
        person("5100000000000000001", "sample.user"),
        vec![vec![photo("1"), photo("2")], vec![photo("3")]],
    )
}

fn other() -> ProfileSpec {
    ProfileSpec::new(
        with_count(person("5100000000000000002", "other.user"), 1),
        vec![vec![photo("4")]],
    )
}

fn third() -> ProfileSpec {
    ProfileSpec::new(
        with_count(person("5100000000000000003", "third.user"), 1),
        vec![vec![photo("5")]],
    )
}

fn tagged(mut spec: ProfileSpec, pages: Vec<Vec<SavedPost>>) -> ProfileSpec {
    spec.tagged = Ok(pages);
    spec
}

/// sample.user seen signed out, its covers over `listing`.
fn signed_out(listing: Vec<Vec<SavedPost>>) -> Site {
    match signed_out_site() {
        Site::SignedOut { profile, tray, .. } => Site::SignedOut {
            profile,
            listing,
            tray,
        },
        site => site,
    }
}

fn three_pages() -> Vec<Vec<SavedPost>> {
    vec![
        vec![signed_out_cover("p1", "C1"), signed_out_cover("p2", "C2")],
        vec![signed_out_cover("p3", "C3")],
    ]
}

/// C1 shows a and b, C2 c, C3 d.
fn public_posts(r: &JobsRig) {
    let fake = &r.r.fake;
    fake.show(
        "C1",
        items(vec![r.item("a", "sample.user"), r.item("b", "sample.user")]),
    );
    fake.show("C2", items(vec![r.item("c", "sample.user")]));
    fake.show("C3", items(vec![r.item("d", "sample.user")]));
}

fn options(f: impl FnOnce(&mut JobOptions)) -> Option<JobOptions> {
    let mut o = JobOptions::default();
    f(&mut o);
    Some(o)
}

fn request(url: &str, o: Option<JobOptions>) -> JobRequest {
    JobRequest {
        options: o,
        ..JobRequest::url(url)
    }
}

/// Every `find` answers this.
fn find_answers(
    r: &JobsRig,
    f: impl Fn(&InstagramLink, FindOutcome) -> FindOutcome + Send + Sync + 'static,
) {
    r.r.fake.tweaks().find = Some(Arc::new(f));
}

fn failed(job: &Job) -> (JobState, Option<JobReason>, Option<&str>) {
    (job.state, job.reason, job.error.as_deref())
}

/// The note of each progress event.
fn notes(events: &Mutex<Vec<JobEvent>>) -> Vec<Option<String>> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match &e.body {
            JobEventBody::Progress { progress } => Some(progress.note.clone()),
            _ => None,
        })
        .collect()
}

const STORY_ID: &str = "17900000000000002";

/// The rig's one highlight shows these stories.
fn highlight_shows(r: &JobsRig, ids: &[&str]) {
    r.r.fake
        .show(STORY_ID, items(ids.iter().map(|id| story(id)).collect()));
}

// --- link jobs ---

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_a_post_links_items_into_the_accounts_folder_and_reports_their_paths() {
    let r = jobs_rig(signed_out_site()).await;
    r.r.fake.show(
        "C1abcDEF",
        items(vec![r.item("a", "someone"), r.item("b", "someone")]),
    );
    let job = r.run_url(POST).await;
    assert_eq!(
        (job.kind, job.state, job.warnings.len(), job.failed_items),
        (JobKind::InstagramPost, JobState::Done, 0, 0)
    );
    assert_eq!(
        sorted(job.files.clone()),
        [r.dl(&["someone", "a.jpg"]), r.dl(&["someone", "b.jpg"])]
    );
    assert_eq!(fs::read(r.dl(&["someone", "a.jpg"])).unwrap().len(), 300);
    let headers = r.first_download_headers();
    assert_eq!(
        headers.into_iter().collect::<Vec<_>>(),
        [
            (
                "Referer".to_string(),
                "https://www.instagram.com/".to_string()
            ),
            ("User-Agent".to_string(), AGENT.to_string())
        ]
    );
    assert_eq!(r.r.fake.read(), ["C1abcDEF"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ignores_dir_and_name_for_instagram_with_a_warning() {
    let r = jobs_rig(signed_out_site()).await;
    r.r.fake
        .show("C1abcDEF", items(vec![r.item("a", "someone")]));
    let elsewhere = r.r.downloads.parent().unwrap().join("elsewhere");
    let job = r
        .run(JobRequest {
            dir: Some(elsewhere.to_string_lossy().into_owned()),
            name: Some("mine.jpg".into()),
            ..JobRequest::url(POST)
        })
        .await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.warnings, [IGNORED]);
    assert_eq!(job.files, [r.dl(&["someone", "a.jpg"])]);
    assert!(!elsewhere.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_a_re_run_of_a_post_link_from_the_files_already_there_downloading_nothing() {
    let r = jobs_rig(signed_out_site()).await;
    r.r.fake.show(
        "C1abcDEF",
        items(vec![r.item("a", "someone"), r.item("b", "someone")]),
    );
    let first = r.run_url(POST).await;
    let downloads = r.manager.list().len();
    let (id, events) = r.create_followed(JobRequest::url(POST));
    let again = r.ended(&id).await;
    assert_eq!(again.state, JobState::Done);
    assert_eq!(sorted(again.files.clone()), sorted(first.files.clone()));
    let files: Vec<JobEvent> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e.body, JobEventBody::File { .. }))
        .cloned()
        .collect();
    let existing = |path: String| JobEvent {
        body: JobEventBody::File {
            path,
            existing: Some(true),
        },
        job_id: id.clone(),
    };
    assert_eq!(
        files,
        [
            existing(r.dl(&["someone", "a.jpg"])),
            existing(r.dl(&["someone", "b.jpg"]))
        ]
    );
    assert_eq!(r.manager.list().len(), downloads);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_not_found_when_the_link_shows_nothing_and_sign_in_required_when_the_page_asks_a_session_to_sign_in_again()
 {
    let r = jobs_rig(signed_out_site()).await;
    find_answers(&r, |link, _| match link {
        InstagramLink::Post { code } if code == "Chidden" => FindOutcome::SignedOut { at: None },
        _ => FindOutcome::Nothing,
    });
    let job = r.run_url(POST).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::NotFound),
            Some("Instagram showed nothing at this link.")
        )
    );
    // with a session, a page landing on sign-in means the session expired
    r.sign_in();
    let job = r.run_url("https://www.instagram.com/p/Chidden/").await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::SignInRequired),
            Some(SIGN_IN_TO_READ)
        )
    );
    assert!(!r.r.pacer.held());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_rate_limited_and_holds_the_account_when_a_link_read_without_a_session_lands_on_instagrams_login_wall()
 {
    let r = jobs_rig(signed_out_site()).await;
    r.r.fake
        .show("17900000000000009", items(vec![r.item("b", "someone")]));
    find_answers(&r, |_, _| FindOutcome::SignedOut { at: None });
    let highlight = "https://www.instagram.com/stories/highlights/17900000000000009/";
    let job = r.run_url(highlight).await;
    assert_eq!(job.kind, JobKind::InstagramHighlight);
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
    assert!(r.r.pacer.held());
    // the next link loads no page while it holds
    let job = r.run_url(POST).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
    assert_eq!(r.r.fake.read(), ["17900000000000009"]);
}

/// Three post links' jobs, created back to back, run to their ends.
async fn three_links(r: &JobsRig) {
    for (code, id) in [("C1", "a"), ("C2", "b"), ("C3", "c")] {
        r.r.fake.show(code, items(vec![r.item(id, "someone")]));
    }
    let ids: Vec<String> = ["C1", "C2", "C3"]
        .iter()
        .map(|code| {
            r.jobs
                .create(JobRequest::url(format!(
                    "https://www.instagram.com/p/{code}/"
                )))
                .id
        })
        .collect();
    for id in &ids {
        assert_eq!(r.ended(id).await.state, JobState::Done);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spaces_the_pages_jobs_read_3_to_6_s_apart() {
    let r = jobs_rig(signed_out_site()).await;
    three_links(&r).await;
    let reads = r.reads.times();
    assert_eq!(reads.len(), 3);
    for k in [1, 2] {
        let gap = reads[k].0 - reads[k - 1].0;
        assert!((3000..=6000).contains(&gap), "{reads:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loads_the_pages_jobs_read_one_at_a_time_each_3_to_6_s_after_the_last_one_ended() {
    let r = jobs_rig(signed_out_site()).await;
    // each page takes 7 s to load (under the finder's 12 s), longer than any gap: gaps counted from a read's start
    // fail
    r.reads.takes.store(7000, Ordering::SeqCst);
    three_links(&r).await;
    let reads = r.reads.times();
    assert_eq!(reads.len(), 3);
    assert_eq!(r.reads.most.load(Ordering::SeqCst), 1);
    for k in [1, 2] {
        let gap = reads[k].0 - reads[k - 1].1;
        assert!((3000..=6000).contains(&gap), "{reads:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_a_link_while_a_backup_runs_without_waiting_for_it() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    let _hang = r.r.cdn.hold();
    r.r.fake
        .show("C1abcDEF", items(vec![r.item("a", "someone")]));
    r.sign_in();
    let backup = r.jobs.create(JobRequest::url(PROFILE_URL));
    until(|| {
        r.r.backups
            .view()
            .is_some_and(|v| v.state == BackupState::Running)
    })
    .await;
    let job = r.run_url(POST).await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.files, [r.dl(&["someone", "a.jpg"])]);
    assert_eq!(r.jobs.get(&backup.id).unwrap().state, JobState::Running);
    r.jobs.cancel(&backup.id);
    assert_eq!(r.ended(&backup.id).await.state, JobState::Cancelled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_a_highlight_link_without_a_session_and_needs_one_for_a_story_link() {
    let r = jobs_rig(signed_out_site()).await;
    r.r.fake
        .show("17900000000000009", items(vec![r.item("b", "someone")]));
    let job = r
        .run_url("https://www.instagram.com/stories/someone/3800000000000000001/")
        .await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::SignInRequired),
            Some(SIGN_IN_TO_READ)
        )
    );
    assert!(r.r.fake.read().is_empty());
    let job = r
        .run_url("https://www.instagram.com/stories/highlights/17900000000000009/")
        .await;
    assert_eq!(
        (job.kind, job.state),
        (JobKind::InstagramHighlight, JobState::Done)
    );
    assert_eq!(job.files, [r.dl(&["someone", "Highlights", "b.jpg"])]);
    assert_eq!(r.r.fake.read(), ["17900000000000009"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_an_accounts_stories_link_no_story_in_it_with_a_session_and_needs_one_for_it() {
    let r = jobs_rig(signed_out_site()).await;
    let mut unnamed = r.item("b", "someone");
    unnamed.media_id = None;
    // the rig's pages know a stories link as "other"
    r.r.fake
        .show("other", items(vec![r.item("a", "someone"), unnamed]));
    let stories = "https://www.instagram.com/stories/someone/";
    let job = r.run_url(stories).await;
    assert_eq!(
        (job.kind, job.state, job.reason),
        (
            JobKind::InstagramStory,
            JobState::Failed,
            Some(JobReason::SignInRequired)
        )
    );
    assert!(r.r.fake.read().is_empty());
    r.sign_in();
    let job = r.run_url(stories).await;
    assert_eq!(
        (job.kind, job.state),
        (JobKind::InstagramStory, JobState::Done)
    );
    // an item without Instagram's id is named after the account
    assert_eq!(
        sorted(job.files.clone()),
        [
            r.dl(&["someone", "a.jpg"]),
            r.dl(&["someone", "someone-2.jpg"])
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_sign_in_required_for_a_post_only_signed_in_visitors_see_read_signed_out() {
    let r = jobs_rig(signed_out_site()).await;
    find_answers(&r, |_, _| FindOutcome::SignInOnly);
    let job = r.run_url(POST).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::SignInRequired),
            Some("Instagram shows this post only to signed-in visitors.")
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_with_the_reason_when_no_browser_is_installed_and_reads_a_page_that_failed_to_open_otherwise_as_showing_nothing()
 {
    let r = jobs_rig(signed_out_site()).await;
    find_answers(&r, |link, _| match link {
        InstagramLink::Post { code } if code == "C1abcDEF" => {
            FindOutcome::Failed(NO_BROWSER.into())
        }
        _ => FindOutcome::Failed("The page couldn't be opened.".into()),
    });
    let job = r.run_url(POST).await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(NO_BROWSER))
    );
    let job = r.run_url("https://www.instagram.com/p/Cother/").await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::NotFound),
            Some("Instagram showed nothing at this link.")
        )
    );
}

// --- profile jobs ---

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_a_profile_up_then_its_highlights_into_their_folders() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    highlight_shows(&r, &["s1", "s2"]);
    r.sign_in();
    let job = r
        .run(request(PROFILE_URL, options(|o| o.highlights = Some(true))))
        .await;
    assert_eq!(
        (job.kind, job.state, job.failed_items),
        (JobKind::InstagramProfile, JobState::Done, 0)
    );
    assert_eq!(
        job.files,
        [
            r.dl(&["sample.user", "1.jpg"]),
            r.dl(&["sample.user", "2.jpg"]),
            r.dl(&["sample.user", "3.jpg"]),
            r.dl(&["sample.user", "Highlights", "s1.jpg"]),
            r.dl(&["sample.user", "Highlights", "s2.jpg"]),
        ]
    );
    assert_eq!(job.warnings.len(), 1);
    assert!(
        job.warnings[0].starts_with("Backing up 3 posts"),
        "{:?}",
        job.warnings
    );
    assert_eq!(
        r.r.files(&["Instagram", "sample.user", "Highlights"]),
        ["s1.jpg", "s2.jpg"]
    );
    assert_eq!(r.kinds_seen(), ["profile", "highlights"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_up_only_a_profiles_photos_when_videos_is_off() {
    let clip = post_of("2", vec![video("https://cdn.example/2.mp4", "2")]);
    let spec = ProfileSpec::new(
        with_count(person("5100000000000000001", "sample.user"), 2),
        vec![vec![photo("1"), clip]],
    );
    let r = jobs_rig(profiles(vec![spec])).await;
    r.sign_in();
    let job = r
        .run(request(PROFILE_URL, options(|o| o.videos = Some(false))))
        .await;
    assert_eq!((job.state, job.failed_items), (JobState::Done, 0));
    assert_eq!(job.files, [r.dl(&["sample.user", "1.jpg"])]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn treats_posts_off_with_highlights_on_as_highlights_only() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    highlight_shows(&r, &["s1"]);
    r.sign_in();
    let job = r
        .run(request(
            PROFILE_URL,
            options(|o| {
                o.posts = Some(false);
                o.highlights = Some(true);
            }),
        ))
        .await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.files, [r.dl(&["sample.user", "Highlights", "s1.jpg"])]);
}

#[test]
fn profile_parts_takes_posts_and_both_kinds_by_default() {
    assert_eq!(
        profile_parts(&JobOptions::default()),
        ProfileParts {
            posts: true,
            highlights: false,
            tagged: false,
            kinds: vec![InstagramMediaKind::Image, InstagramMediaKind::Video],
        }
    );
}

#[test]
fn profile_parts_reads_highlights_only_as_highlights_without_posts() {
    let parts = profile_parts(&options(|o| o.highlights_only = Some(true)).unwrap());
    assert_eq!((parts.posts, parts.highlights), (false, true));
}

#[test]
fn profile_parts_reads_posts_false_with_highlights_true() {
    let parts = profile_parts(
        &options(|o| {
            o.posts = Some(false);
            o.highlights = Some(true);
        })
        .unwrap(),
    );
    assert_eq!((parts.posts, parts.highlights), (false, true));
}

#[test]
fn profile_parts_narrows_the_kinds() {
    assert_eq!(
        profile_parts(&options(|o| o.videos = Some(false)).unwrap()).kinds,
        [InstagramMediaKind::Image]
    );
    assert_eq!(
        profile_parts(&options(|o| o.photos = Some(false)).unwrap()).kinds,
        [InstagramMediaKind::Video]
    );
}

#[test]
fn profile_parts_passes_tagged_on() {
    assert!(profile_parts(&options(|o| o.tagged = Some(true)).unwrap()).tagged);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_nothing_of_its_backup_before_it_is_running() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    r.sign_in();
    let (id, events) = r.create_followed(JobRequest::url(PROFILE_URL));
    assert_eq!(r.ended(&id).await.state, JobState::Done);
    let events = events.lock().unwrap().clone();
    let running = events
        .iter()
        .position(|e| {
            e.body
                == JobEventBody::State {
                    state: JobState::Running,
                }
        })
        .expect("it ran");
    assert!(
        events
            .iter()
            .any(|e| matches!(e.body, JobEventBody::Progress { .. }))
    );
    assert!(events[..running].iter().all(|e| !matches!(
        e.body,
        JobEventBody::File { .. } | JobEventBody::Progress { .. }
    )));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_failed_its_saved_files_listed_when_a_backup_couldnt_save_every_post() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    highlight_shows(&r, &["s1"]);
    *r.r.cdn.fails_ending.lock().unwrap() = Some("/2.jpg".into());
    r.sign_in();
    let job = r
        .run(request(PROFILE_URL, options(|o| o.highlights = Some(true))))
        .await;
    // the highlights still ran after the posts
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(ONE_MISSED))
    );
    assert_eq!(job.failed_items, 1);
    // what it couldn't save is all that failed
    assert_eq!(job.missed_items, Some(1));
    assert_eq!(
        job.files,
        [
            r.dl(&["sample.user", "1.jpg"]),
            r.dl(&["sample.user", "3.jpg"]),
            r.dl(&["sample.user", "Highlights", "s1.jpg"]),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_failed_with_a_later_parts_error_not_as_posts_it_couldnt_save_when_that_part_breaks() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    *r.r.cdn.fails_ending.lock().unwrap() = Some("/2.jpg".into());
    // the highlights part's own page shows nothing
    r.r.fake.tweaks().profile_fails_on = Some(Arc::new(|_, number| {
        (number > 1).then_some(SavedErrorKind::BadAnswer)
    }));
    r.sign_in();
    let job = r
        .run(request(PROFILE_URL, options(|o| o.highlights = Some(true))))
        .await;
    let nothing = profile_showed_nothing("sample.user");
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::Error),
            Some(nothing.as_str())
        )
    );
    assert_eq!(job.failed_items, 1);
    assert_eq!(job.missed_items, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waits_its_turn_while_a_backup_from_the_apps_screens_runs_then_starts() {
    let r = jobs_rig(profiles(vec![sample(), other()])).await;
    let held = r.r.cdn.hold();
    r.sign_in();
    assert!(matches!(
        r.r.service.load("sample.user").await,
        ProfileResult::Profile { .. }
    ));
    assert!(
        r.r.service
            .start_backup(
                "sample.user",
                &[InstagramMediaKind::Image, InstagramMediaKind::Video]
            )
            .await
            .is_ok()
    );
    let id = r
        .jobs
        .create(JobRequest::url("https://www.instagram.com/other.user/"))
        .id;
    // a negative check: a short settle, and the job still waits for the read slot
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(r.jobs.get(&id).unwrap().state, JobState::Queued);
    assert_eq!(r.r.fake.opened(), ["sample.user"]);
    held.send_replace(true);
    let job = r.ended(&id).await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.files, [r.dl(&["other.user", "4.jpg"])]);
    assert_eq!(r.r.fake.opened(), ["sample.user", "other.user"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_each_backup_after_the_jobs_gap_its_profiles_page_being_a_page_read_too() {
    let empty = |id: &str, username: &str| {
        ProfileSpec::new(with_count(person(id, username), 0), vec![vec![]])
    };
    let r = jobs_rig(profiles(vec![empty("61", "a.user"), empty("62", "b.user")])).await;
    r.sign_in();
    let ids: Vec<String> = ["a.user", "b.user"]
        .iter()
        .map(|u| {
            r.jobs
                .create(JobRequest::url(format!("https://www.instagram.com/{u}/")))
                .id
        })
        .collect();
    for id in &ids {
        assert_eq!(r.ended(id).await.state, JobState::Done);
    }
    let opened = r.r.fake.opened_at();
    assert_eq!(opened.len(), 2);
    let gap = opened[1] - opened[0];
    assert!((3000..=6000).contains(&gap), "{opened:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_every_post_of_a_signed_out_profile_up_over_several_pages_and_ends_done() {
    let r = jobs_rig(signed_out(three_pages())).await;
    public_posts(&r);
    let job = r.run_url(PROFILE_URL).await;
    assert_eq!((job.state, job.failed_items), (JobState::Done, 0));
    assert_eq!(job.limited, None);
    assert_eq!(
        sorted(job.files.clone()),
        [
            r.dl(&["sample.user", "a.jpg"]),
            r.dl(&["sample.user", "b.jpg"]),
            r.dl(&["sample.user", "c.jpg"]),
            r.dl(&["sample.user", "d.jpg"]),
        ]
    );
    assert_eq!(r.r.fake.asked_cursors().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn says_in_its_progress_while_it_does_that_a_signed_out_backup_reads_each_post_from_its_own_page()
 {
    let r = jobs_rig(signed_out(three_pages())).await;
    public_posts(&r);
    let (id, events) = r.create_followed(JobRequest::url(PROFILE_URL));
    let job = r.ended(&id).await;
    assert_eq!(job.state, JobState::Done);
    assert!(notes(&events).contains(&Some(READING.to_string())));
    assert_eq!(READING, "Signed out: reading each post from its own page");
    assert_eq!(job.progress.note, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn has_no_note_in_its_progress_signed_in_where_the_posts_come_with_their_items() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    r.sign_in();
    let (id, events) = r.create_followed(JobRequest::url(PROFILE_URL));
    assert_eq!(r.ended(&id).await.state, JobState::Done);
    let notes = notes(&events);
    assert!(!notes.is_empty());
    assert!(notes.iter().all(Option::is_none));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_a_signed_out_profiles_highlights_up_too() {
    let r = jobs_rig(signed_out_site()).await;
    public_posts(&r);
    r.r.fake
        .show(STORY_ID, items(vec![r.item("s1", "sample.user")]));
    let job = r
        .run(request(PROFILE_URL, options(|o| o.highlights = Some(true))))
        .await;
    assert_eq!((job.state, job.failed_items), (JobState::Done, 0));
    assert_eq!(job.limited, None);
    assert_eq!(job.warnings.len(), 1);
    assert!(
        job.warnings[0].starts_with("Backing up every post"),
        "{:?}",
        job.warnings
    );
    assert_eq!(
        sorted(job.files.clone()),
        [
            r.dl(&["sample.user", "Highlights", "s1.jpg"]),
            r.dl(&["sample.user", "a.jpg"]),
            r.dl(&["sample.user", "b.jpg"]),
            r.dl(&["sample.user", "c.jpg"]),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_a_signed_out_profiles_highlights_up_by_themselves() {
    let r = jobs_rig(signed_out_site()).await;
    r.r.fake
        .show(STORY_ID, items(vec![r.item("s1", "sample.user")]));
    let job = r
        .run(request(
            PROFILE_URL,
            options(|o| o.highlights_only = Some(true)),
        ))
        .await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.files, [r.dl(&["sample.user", "Highlights", "s1.jpg"])]);
    assert!(job.warnings.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_done_and_limited_the_other_posts_saved_when_instagram_shows_a_post_only_to_signed_in_visitors()
 {
    let r = jobs_rig(signed_out(three_pages())).await;
    public_posts(&r);
    find_answers(&r, |link, found| match link {
        InstagramLink::Post { code } if code == "C2" => FindOutcome::SignInOnly,
        _ => found,
    });
    let job = r.run_url(PROFILE_URL).await;
    assert_eq!(
        (job.state, job.limited, job.reason, job.failed_items),
        (
            JobState::Done,
            Some(true),
            Some(JobReason::SignInRequired),
            0
        )
    );
    assert!(job.warnings.contains(
        &"1 post is shown only to signed-in visitors; sign in to save them.".to_string()
    ));
    assert_eq!(
        sorted(job.files.clone()),
        [
            r.dl(&["sample.user", "a.jpg"]),
            r.dl(&["sample.user", "b.jpg"]),
            r.dl(&["sample.user", "d.jpg"]),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn still_names_the_posts_shown_only_to_signed_in_visitors_when_a_signed_out_backup_also_failed_one()
 {
    // C2 and C3 are shown only to signed-in visitors; C4's own page shows nothing
    let r = jobs_rig(signed_out(vec![
        vec![
            signed_out_cover("p1", "C1"),
            signed_out_cover("p2", "C2"),
            signed_out_cover("p3", "C3"),
        ],
        vec![signed_out_cover("p4", "C4")],
    ]))
    .await;
    public_posts(&r);
    find_answers(&r, |link, found| match link {
        InstagramLink::Post { code } if code == "C2" || code == "C3" => FindOutcome::SignInOnly,
        _ => found,
    });
    let job = r.run_url(PROFILE_URL).await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(ONE_MISSED))
    );
    assert_eq!(job.failed_items, 1);
    assert_eq!(job.limited, None);
    assert!(job.warnings.contains(
        &"2 posts are shown only to signed-in visitors; sign in to save them.".to_string()
    ));
    assert_eq!(
        sorted(job.files.clone()),
        [
            r.dl(&["sample.user", "a.jpg"]),
            r.dl(&["sample.user", "b.jpg"]),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_rate_limited_when_instagrams_login_wall_stops_a_signed_out_backup_what_was_saved_listed()
 {
    let r = jobs_rig(signed_out(three_pages())).await;
    public_posts(&r);
    r.r.fake.tweaks().next_pages_fail = Some(SavedErrorKind::RateLimited);
    let job = r.run_url(PROFILE_URL).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
    assert_eq!(
        sorted(job.files.clone()),
        [
            r.dl(&["sample.user", "a.jpg"]),
            r.dl(&["sample.user", "b.jpg"]),
            r.dl(&["sample.user", "c.jpg"]),
        ]
    );
    assert!(r.r.pacer.held());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_failed_when_a_signed_out_backup_couldnt_read_every_post_the_rest_saved() {
    // C2's own page shows nothing
    let r = jobs_rig(signed_out_site()).await;
    r.r.fake.show(
        "C1",
        items(vec![r.item("a", "sample.user"), r.item("b", "sample.user")]),
    );
    let job = r.run_url(PROFILE_URL).await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(ONE_MISSED))
    );
    assert_eq!((job.failed_items, job.missed_items), (1, Some(1)));
    assert_eq!(
        sorted(job.files.clone()),
        [
            r.dl(&["sample.user", "a.jpg"]),
            r.dl(&["sample.user", "b.jpg"]),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_with_the_reason_when_no_browser_is_installed_for_a_signed_out_backups_posts() {
    let r = jobs_rig(signed_out_site()).await;
    find_answers(&r, |_, _| FindOutcome::Failed(NO_BROWSER.into()));
    let job = r.run_url(PROFILE_URL).await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(NO_BROWSER))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_with_the_reason_when_no_browser_is_installed_for_a_profiles_own_page() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    r.r.fake.tweaks().profile_error = Some(NO_BROWSER.into());
    let job = r.run_url(PROFILE_URL).await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(NO_BROWSER))
    );
    r.sign_in();
    let job = r
        .run(request(
            PROFILE_URL,
            options(|o| o.highlights_only = Some(true)),
        ))
        .await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(NO_BROWSER))
    );
}

/// Holds a listener's thread inside its call once armed, until released.
#[derive(Clone, Default)]
struct Hold(Arc<(Mutex<(bool, bool)>, std::sync::Condvar)>);

impl Hold {
    fn entered(&self) -> bool {
        self.0.0.lock().unwrap().0
    }
    fn release(&self) {
        self.0.0.lock().unwrap().1 = true;
        self.0.1.notify_all();
    }
    fn pass(&self) {
        let mut state = self.0.0.lock().unwrap();
        state.0 = true;
        while !state.1 {
            state = self.0.1.wait(state).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tells_everything_its_backup_reported_before_the_job_ran_once_it_runs_in_order() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    // the first page waits: the job's first steps in `create` stop there, and the rest runs on a task
    let (let_in, gate) = tokio::sync::watch::channel(false);
    r.r.fake.tweaks().profile_gate_on = Some(Arc::new(move |_, _| Some(gate.clone())));
    r.sign_in();
    let hold = Hold::default();
    let events: Arc<Mutex<Vec<JobEvent>>> = Arc::default();
    let (job, _unsubscribe) = r.jobs.create_followed(JobRequest::url(PROFILE_URL), {
        let (hold, events) = (hold.clone(), events.clone());
        move |e: &JobEvent| {
            events.lock().unwrap().push(e.clone());
            // the job is told it runs before it claims its backup: held here, its backup runs to its end
            if e.body
                == (JobEventBody::State {
                    state: JobState::Running,
                })
            {
                hold.pass();
            }
        }
    });
    let_in.send_replace(true);
    until(|| hold.entered()).await;
    until(|| {
        r.r.backups
            .view()
            .is_some_and(|v| v.state == BackupState::Finished)
    })
    .await;
    // all the backup reported is kept: nothing of it reached the job yet (looked at while held, checked once let go)
    let now = r.jobs.get(&job.id).unwrap();
    hold.release();
    assert!(now.files.is_empty(), "{:?}", now.files);
    assert_eq!(now.progress.done, 0);
    let ended = r.ended(&job.id).await;
    assert_eq!(ended.state, JobState::Done);
    assert_eq!(
        ended.files,
        [
            r.dl(&["sample.user", "1.jpg"]),
            r.dl(&["sample.user", "2.jpg"]),
            r.dl(&["sample.user", "3.jpg"]),
        ]
    );
    assert_eq!(ended.progress.done, 3);
    let events = events.lock().unwrap().clone();
    let running = events
        .iter()
        .position(|e| {
            e.body
                == JobEventBody::State {
                    state: JobState::Running,
                }
        })
        .unwrap();
    assert!(events[..running].iter().all(|e| !matches!(
        e.body,
        JobEventBody::File { .. } | JobEventBody::Progress { .. }
    )));
    let files: Vec<&JobEvent> = events
        .iter()
        .filter(|e| matches!(e.body, JobEventBody::File { .. }))
        .collect();
    assert_eq!(files.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_private_for_a_private_profile_it_doesnt_follow() {
    let spec = ProfileSpec::new(private(person("52", "shut.door")), vec![vec![photo("1")]]);
    let r = jobs_rig(profiles(vec![spec])).await;
    let url = "https://www.instagram.com/shut.door/";
    let job = r.run_url(url).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::Private),
            Some("This account is private.")
        )
    );
    r.sign_in();
    let job = r.run_url(url).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::Private),
            Some("This account is private.")
        )
    );
    assert!(r.r.cdn.fetched().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_saying_instagram_showed_nothing_when_a_profiles_page_shows_nothing_for_every_part() {
    let r = jobs_rig(profiles(vec![])).await;
    let url = "https://www.instagram.com/nobody.here/";
    let nothing = profile_showed_nothing("nobody.here");
    let expected = (
        JobState::Failed,
        Some(JobReason::Error),
        Some(nothing.as_str()),
    );
    assert_eq!(failed(&r.run_url(url).await), expected);
    let job = r
        .run(request(url, options(|o| o.highlights_only = Some(true))))
        .await;
    assert_eq!(failed(&job), expected);
    r.sign_in();
    let job = r
        .run(request(
            url,
            options(|o| {
                o.posts = Some(false);
                o.tagged = Some(true);
            }),
        ))
        .await;
    assert_eq!(failed(&job), expected);
    assert!(r.r.cdn.fetched().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_done_with_a_warning_when_a_profile_has_no_highlights_to_back_up() {
    let mut spec = ProfileSpec::new(person("54", "no.highlights"), vec![vec![photo("1")]]);
    spec.highlights = Some(vec![]);
    let r = jobs_rig(profiles(vec![spec])).await;
    r.sign_in();
    let job = r
        .run(request(
            "https://www.instagram.com/no.highlights/",
            options(|o| o.highlights_only = Some(true)),
        ))
        .await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.warnings, ["This profile has no highlights."]);
    assert!(job.files.is_empty());
    assert!(r.r.cdn.fetched().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_up_a_profiles_tagged_posts_into_its_tagged_folder() {
    let spec = tagged(sample(), vec![vec![photo("t1")], vec![photo("t2")]]);
    let r = jobs_rig(profiles(vec![spec])).await;
    r.sign_in();
    let job = r
        .run(request(PROFILE_URL, options(|o| o.tagged = Some(true))))
        .await;
    assert_eq!((job.state, job.failed_items), (JobState::Done, 0));
    assert_eq!(job.limited, None);
    assert_eq!(
        job.files,
        [
            r.dl(&["sample.user", "1.jpg"]),
            r.dl(&["sample.user", "2.jpg"]),
            r.dl(&["sample.user", "3.jpg"]),
            r.dl(&["sample.user", "Tagged", "t1.jpg"]),
            r.dl(&["sample.user", "Tagged", "t2.jpg"]),
        ]
    );
    assert_eq!(job.warnings.len(), 1);
    assert!(job.warnings[0].starts_with("Backing up 3 posts"));
    assert_eq!(
        r.r.files(&["Instagram", "sample.user", "Tagged"]),
        ["t1.jpg", "t2.jpg"]
    );
    let mut backups: Vec<String> = Vec::new();
    for view in r.r.views.lock().unwrap().iter() {
        let kind = serde_json::to_value(view.kind).unwrap();
        let seen = format!("{} {}", kind.as_str().unwrap(), view.name);
        if !backups.contains(&seen) {
            backups.push(seen);
        }
    }
    assert_eq!(
        backups,
        ["profile sample.user", "tagged sample.user · Tagged"]
    );
    // the tagged page is closed once its backup is over
    r.r.settle().await;
    assert_eq!(r.r.fake.log().tagged_opened, ["sample.user"]);
    assert_eq!(r.r.fake.log().tagged_closed, ["sample.user"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skips_the_tagged_part_without_a_session_with_a_warning() {
    let r = jobs_rig(signed_out(three_pages())).await;
    public_posts(&r);
    let job = r
        .run(request(PROFILE_URL, options(|o| o.tagged = Some(true))))
        .await;
    assert_eq!(
        (job.state, job.limited, job.failed_items),
        (JobState::Done, Some(true), 0)
    );
    assert!(
        job.warnings
            .contains(&"Tagged posts need a sign-in to Instagram; they weren't saved.".to_string())
    );
    assert_eq!(
        sorted(job.files.clone()),
        [
            r.dl(&["sample.user", "a.jpg"]),
            r.dl(&["sample.user", "b.jpg"]),
            r.dl(&["sample.user", "c.jpg"]),
            r.dl(&["sample.user", "d.jpg"]),
        ]
    );
    assert!(r.r.fake.log().tagged_opened.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_done_with_a_warning_when_the_tagged_page_cant_be_read() {
    let mut spec = sample();
    spec.tagged = Err(SavedErrorKind::BadAnswer);
    let r = jobs_rig(profiles(vec![spec])).await;
    r.sign_in();
    let job = r
        .run(request(PROFILE_URL, options(|o| o.tagged = Some(true))))
        .await;
    // not a sign-in matter: the job is done, its reason not "signInRequired"
    assert_eq!((job.state, job.failed_items), (JobState::Done, 0));
    assert_eq!((job.limited, job.reason), (None, None));
    assert!(job.warnings.contains(&tagged_unreadable("sample.user")));
    assert_eq!(
        tagged_unreadable("sample.user"),
        "TurboDL couldn't read @sample.user's tagged posts; Instagram may have changed its page."
    );
    assert_eq!(
        job.files,
        [
            r.dl(&["sample.user", "1.jpg"]),
            r.dl(&["sample.user", "2.jpg"]),
            r.dl(&["sample.user", "3.jpg"]),
        ]
    );
    r.r.settle().await;
    assert_eq!(r.r.fake.log().tagged_closed, ["sample.user"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closes_the_tagged_page_when_its_backup_doesnt_start_and_opens_a_new_one_when_it_is_tried_again()
 {
    let spec = tagged(sample(), vec![vec![photo("t1")]]);
    let r = jobs_rig(profiles(vec![spec, other()])).await;
    let held = r.r.cdn.hold();
    r.sign_in();
    // the first time, a backup outside the jobs' lane (as a screen's Highlights or Saved backup) starts while the
    // tagged page loads: the slot is taken (busy) when the tagged backup asks for it; the job waits for that backup
    // to end and tries again
    let closed_before_retry: Arc<Mutex<Vec<usize>>> = Arc::default();
    r.r.fake.tweaks().tagged_load = Some(Arc::new({
        let service = r.r.service.clone();
        let fake = r.r.fake.clone();
        let closed_before_retry = closed_before_retry.clone();
        move |number| {
            let (service, fake, closed_before_retry) =
                (service.clone(), fake.clone(), closed_before_retry.clone());
            async move {
                if number == 1 {
                    let kinds = [InstagramMediaKind::Image, InstagramMediaKind::Video];
                    let _ = service.start_backup("other.user", &kinds).await;
                } else {
                    let closed = fake.log().tagged_closed.len();
                    closed_before_retry.lock().unwrap().push(closed);
                }
            }
            .boxed()
        }
    }));
    let id = r
        .jobs
        .create(request(
            PROFILE_URL,
            options(|o| {
                o.posts = Some(false);
                o.tagged = Some(true);
            }),
        ))
        .id;
    until(|| r.r.fake.log().tagged_closed.len() == 1).await;
    let view = r.r.backups.view().unwrap();
    assert_eq!(
        (view.kind, view.name.as_str(), view.state),
        (
            turbodl_core::instagram::backup::BackupKind::Profile,
            "other.user",
            BackupState::Running
        )
    );
    held.send_replace(true);
    let job = r.ended(&id).await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.files, [r.dl(&["sample.user", "Tagged", "t1.jpg"])]);
    assert_eq!(*closed_before_retry.lock().unwrap(), [1]);
    r.r.settle().await;
    assert_eq!(r.r.fake.log().tagged_opened, ["sample.user", "sample.user"]);
    assert_eq!(r.r.fake.log().tagged_closed, ["sample.user", "sample.user"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_private_for_a_private_profiles_tagged_posts_opening_no_tagged_page() {
    let spec = tagged(
        ProfileSpec::new(private(person("52", "shut.door")), vec![vec![photo("1")]]),
        vec![vec![photo("t1")]],
    );
    let r = jobs_rig(profiles(vec![spec])).await;
    r.sign_in();
    let job = r
        .run(request(
            "https://www.instagram.com/shut.door/",
            options(|o| {
                o.posts = Some(false);
                o.tagged = Some(true);
            }),
        ))
        .await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::Private),
            Some("This account is private.")
        )
    );
    assert!(r.r.fake.log().tagged_opened.is_empty());
    assert!(r.r.cdn.fetched().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warns_when_a_profile_has_no_tagged_posts() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    r.sign_in();
    let job = r
        .run(request(
            PROFILE_URL,
            options(|o| {
                o.posts = Some(false);
                o.tagged = Some(true);
            }),
        ))
        .await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.warnings, ["This profile has no tagged posts."]);
    assert!(job.files.is_empty());
    assert_eq!(job.limited, None);
    assert!(r.r.cdn.fetched().is_empty());
    r.r.settle().await;
    assert_eq!(r.r.fake.log().tagged_closed, ["sample.user"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fills_in_a_tagged_posts_video_after_a_photos_only_run() {
    let both = post_of(
        "t3",
        vec![
            image("https://cdn.example/t3a.jpg", "t3a"),
            video("https://cdn.example/t3b.mp4", "t3b"),
        ],
    );
    let spec = tagged(sample(), vec![vec![photo("t1"), both]]);
    let r = jobs_rig(profiles(vec![spec])).await;
    r.sign_in();
    let tagged_only = |videos: Option<bool>| {
        options(|o| {
            o.posts = Some(false);
            o.tagged = Some(true);
            o.videos = videos;
        })
    };
    let photos = r.run(request(PROFILE_URL, tagged_only(Some(false)))).await;
    assert_eq!(photos.state, JobState::Done);
    assert_eq!(
        photos.files,
        [
            r.dl(&["sample.user", "Tagged", "t1.jpg"]),
            r.dl(&["sample.user", "Tagged", "t3a.jpg"]),
        ]
    );
    let all = r.run(request(PROFILE_URL, tagged_only(None))).await;
    assert_eq!(all.state, JobState::Done);
    assert_eq!(all.files, [r.dl(&["sample.user", "Tagged", "t3b.mp4"])]);
    assert_eq!(
        r.r.cdn.fetched(),
        [
            "https://cdn.example/t1.jpg",
            "https://cdn.example/t3a.jpg",
            "https://cdn.example/t3b.mp4"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_stopped_when_the_backup_is_stopped_from_the_app_cancelled_when_the_job_is_cancelled()
{
    let r = jobs_rig(profiles(vec![sample()])).await;
    let _hang = r.r.cdn.hold();
    r.sign_in();
    let first = r.jobs.create(JobRequest::url(PROFILE_URL)).id;
    until(|| r.jobs.get(&first).unwrap().state == JobState::Running).await;
    r.r.backups.stop().await;
    let job = r.ended(&first).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Cancelled,
            Some(JobReason::Stopped),
            Some("The backup was stopped in TurboDL.")
        )
    );
    let second = r.jobs.create(JobRequest::url(PROFILE_URL)).id;
    until(|| r.jobs.get(&second).unwrap().state == JobState::Running).await;
    r.jobs.cancel(&second);
    let job = r.ended(&second).await;
    assert_eq!((job.state, job.reason), (JobState::Cancelled, None));
    assert_eq!(r.r.backups.view().unwrap().state, BackupState::Stopped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_every_queued_instagram_job_at_once_while_instagrams_slow_down_holds() {
    let r = jobs_rig(profiles(vec![sample(), other(), third()])).await;
    let held = r.r.cdn.hold();
    // the backup's next page is where Instagram asks to slow down
    r.r.fake.tweaks().next_pages_fail = Some(SavedErrorKind::RateLimited);
    r.sign_in();
    let ids: Vec<String> = ["sample.user", "other.user", "third.user"]
        .iter()
        .map(|u| {
            r.jobs
                .create(JobRequest::url(format!("https://www.instagram.com/{u}/")))
                .id
        })
        .collect();
    until(|| r.jobs.get(&ids[0]).unwrap().state == JobState::Running).await;
    assert_eq!(
        [
            r.jobs.get(&ids[1]).unwrap().state,
            r.jobs.get(&ids[2]).unwrap().state
        ],
        [JobState::Queued, JobState::Queued]
    );
    held.send_replace(true);
    let limited = (
        JobState::Failed,
        Some(JobReason::RateLimited),
        Some(SLOW_DOWN),
    );
    let first = r.ended(&ids[0]).await;
    assert_eq!(failed(&first), limited);
    assert_eq!(
        first.files,
        [
            r.dl(&["sample.user", "1.jpg"]),
            r.dl(&["sample.user", "2.jpg"])
        ]
    );
    assert_eq!(failed(&r.ended(&ids[1]).await), limited);
    assert_eq!(failed(&r.ended(&ids[2]).await), limited);
    assert_eq!(r.r.fake.opened(), ["sample.user"]);
    // new ones while it holds ask Instagram nothing
    let reads = r.r.fake.read().len();
    assert_eq!(failed(&r.run_url(POST).await), limited);
    assert_eq!(
        failed(&r.run_url("https://www.instagram.com/other.user/").await),
        limited
    );
    let saved = r
        .run(request(SAVED, options(|o| o.all_collections = Some(true))))
        .await;
    assert_eq!(failed(&saved), limited);
    assert_eq!(r.r.fake.read().len(), reads);
    assert_eq!(r.r.fake.opened(), ["sample.user"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_the_jobs_waiting_in_the_lane_at_once_when_one_ends_rate_limited_and_holds_the_account_from_then_on()
 {
    let r = jobs_rig(profiles(vec![sample(), other(), third()])).await;
    // the first profile's page, a backup's start, answers "slow down"
    r.r.fake.tweaks().profile_fails_on = Some(Arc::new(|username, _| {
        (username == "sample.user").then_some(SavedErrorKind::RateLimited)
    }));
    r.sign_in();
    let ids: Vec<String> = ["sample.user", "other.user", "third.user"]
        .iter()
        .map(|u| {
            r.jobs
                .create(JobRequest::url(format!("https://www.instagram.com/{u}/")))
                .id
        })
        .collect();
    for id in &ids {
        let job = r.ended(id).await;
        assert_eq!(
            (job.state, job.reason),
            (JobState::Failed, Some(JobReason::RateLimited))
        );
    }
    assert_eq!(r.r.fake.opened(), ["sample.user"]);
    // the next job waits out Instagram's slow-down instead of asking again
    assert!(r.r.pacer.held());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_a_job_waiting_in_the_lane_at_once_when_a_link_job_meets_instagrams_login_wall() {
    let r = jobs_rig(profiles(vec![sample(), other()])).await;
    let held = r.r.cdn.hold();
    // a screen's backup runs on: the profile job holds the lane's turn, waiting for the backup slot
    let kinds = [InstagramMediaKind::Image, InstagramMediaKind::Video];
    assert!(
        r.r.service
            .start_backup("sample.user", &kinds)
            .await
            .is_ok()
    );
    let waiting = r
        .jobs
        .create(JobRequest::url("https://www.instagram.com/other.user/"))
        .id;
    assert!(r.r.lane.busy());
    find_answers(&r, |_, _| FindOutcome::SignedOut { at: None });
    let link = r.run_url(POST).await;
    assert_eq!(link.reason, Some(JobReason::RateLimited));
    // told by the link job's end, not by the screen's backup ending
    let job = tokio::time::timeout(Duration::from_secs(5), r.jobs.ended(&waiting).unwrap())
        .await
        .expect("ended at once");
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
    assert_eq!(r.r.backups.view().unwrap().state, BackupState::Running);
    assert_eq!(r.r.fake.opened(), ["sample.user"]);
    held.send_replace(true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn holds_the_account_when_the_screens_profile_page_answers_slow_down() {
    let r = jobs_rig(profiles(vec![sample()])).await;
    r.r.fake.tweaks().profile_fails = Some(SavedErrorKind::RateLimited);
    r.sign_in();
    assert_eq!(
        r.r.service.load("sample.user").await,
        ProfileResult::RateLimited
    );
    assert!(r.r.pacer.held());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn never_closes_the_profile_open_on_the_screen() {
    let r = jobs_rig(profiles(vec![sample(), other()])).await;
    r.sign_in();
    assert!(matches!(
        r.r.service.load("sample.user").await,
        ProfileResult::Profile { .. }
    ));
    assert_eq!(r.run_url(PROFILE_URL).await.state, JobState::Done);
    assert_eq!(
        r.run_url("https://www.instagram.com/other.user/")
            .await
            .state,
        JobState::Done
    );
    assert_eq!(r.r.fake.opened(), ["sample.user", "other.user"]);
    r.r.settle().await;
    assert!(!r.r.fake.closed().contains(&"sample.user".to_string()));
    assert!(matches!(
        r.r.service.page("sample.user", None).await,
        SavedPageResult::Page { .. }
    ));
}

// --- Saved jobs ---

fn feed_paths(r: &JobsRig) -> Vec<String> {
    r.instagram
        .feeds
        .lock()
        .unwrap()
        .iter()
        .map(|u| url::Url::parse(u).unwrap().path().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lists_the_collections_and_backs_up_nothing_when_none_is_picked() {
    let r = jobs_rig(profiles(vec![])).await;
    let job = r.run_url(SAVED).await;
    assert_eq!(
        (job.kind, job.state, job.reason),
        (
            JobKind::InstagramSaved,
            JobState::Failed,
            Some(JobReason::SignInRequired)
        )
    );
    assert_eq!(
        job.error.as_deref(),
        Some("Sign in to Instagram to back up Saved.")
    );
    r.sign_in();
    let job = r.run_url(SAVED).await;
    assert_eq!(
        (job.state, job.reason),
        (JobState::Failed, Some(JobReason::Error))
    );
    assert_eq!(
        job.error.as_deref(),
        Some(
            "Pick the collections to back up by name, or take them all. Your collections: Trips (2 posts), Food (12 posts)."
        )
    );
    assert!(r.instagram.feeds.lock().unwrap().is_empty());
    assert!(r.r.backups.view().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_up_the_picked_collections_by_name_in_turn() {
    let r = jobs_rig(profiles(vec![])).await;
    r.sign_in();
    let job = r
        .run(request(
            SAVED,
            options(|o| o.collections = Some(vec!["food".into(), "TRIPS".into()])),
        ))
        .await;
    assert_eq!((job.state, job.failed_items), (JobState::Done, 0));
    assert_eq!(
        job.files,
        [
            r.dl(&["Saved", "Food", "1.jpg"]),
            r.dl(&["Saved", "Food", "2.jpg"]),
            r.dl(&["Saved", "Trips", "1.jpg"]),
            r.dl(&["Saved", "Trips", "2.jpg"]),
        ]
    );
    assert_eq!(
        feed_paths(&r),
        [
            "/api/v1/feed/collection/103/posts/",
            "/api/v1/feed/collection/102/posts/"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_up_every_own_collection_with_all_collections_never_all() {
    let r = jobs_rig(profiles(vec![])).await;
    r.sign_in();
    let job = r
        .run(request(SAVED, options(|o| o.all_collections = Some(true))))
        .await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(
        feed_paths(&r),
        [
            "/api/v1/feed/collection/102/posts/",
            "/api/v1/feed/collection/103/posts/"
        ]
    );
    assert_eq!(r.r.files(&["Instagram", "Saved"]), ["Food", "Trips"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_rate_limited_and_holds_the_account_when_instagram_asks_to_slow_down_on_the_accounts_name()
 {
    let r = jobs_rig(profiles(vec![])).await;
    r.instagram.username_status.store(429, Ordering::SeqCst);
    r.sign_in();
    let job = r
        .run(request(SAVED, options(|o| o.all_collections = Some(true))))
        .await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
    assert!(r.r.pacer.held());
    assert!(r.instagram.feeds.lock().unwrap().is_empty());
    assert!(r.r.backups.view().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn still_shows_the_screen_the_collections_it_had_when_instagram_asks_to_slow_down_on_the_accounts_name_holding_the_account()
 {
    let r = jobs_rig(profiles(vec![])).await;
    r.instagram.username_status.store(429, Ordering::SeqCst);
    let kept = serde_json::json!({ "username": "sample.user", "list": collections() });
    fs::write(
        r.r.user_data.join("instagram-collections.json"),
        kept.to_string(),
    )
    .unwrap();
    r.sign_in();
    assert_eq!(
        r.saved.collections(true).await,
        CollectionsResult::List {
            list: collections(),
            error: None
        }
    );
    assert!(r.r.pacer.held());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_not_found_for_an_unknown_collection_name_before_starting_any() {
    let r = jobs_rig(profiles(vec![])).await;
    r.sign_in();
    let job = r
        .run(request(
            SAVED,
            options(|o| o.collections = Some(vec!["Trips".into(), "Nope".into()])),
        ))
        .await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::NotFound),
            Some("No collection named \"Nope\".")
        )
    );
    assert!(r.instagram.feeds.lock().unwrap().is_empty());
    assert!(r.r.backups.view().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn says_no_browser_is_installed_when_the_collections_known_dont_hold_what_a_saved_job_asks_for()
 {
    let r = jobs_rig(profiles(vec![])).await;
    *r.collections.0.lock().unwrap() = Err(NO_BROWSER.into());
    r.sign_in();
    // nothing known: not "no collections of your own"
    let job = r
        .run(request(SAVED, options(|o| o.all_collections = Some(true))))
        .await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(NO_BROWSER))
    );
    // known from an earlier read: a name it doesn't know is not "no collection named"
    let kept = serde_json::json!({ "username": "sample.user", "list": collections() });
    fs::write(
        r.r.user_data.join("instagram-collections.json"),
        kept.to_string(),
    )
    .unwrap();
    let job = r
        .run(request(
            SAVED,
            options(|o| o.collections = Some(vec!["Nope".into()])),
        ))
        .await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(NO_BROWSER))
    );
    // one it knows is backed up: its feed needs no browser
    let job = r
        .run(request(
            SAVED,
            options(|o| o.collections = Some(vec!["Trips".into()])),
        ))
        .await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(feed_paths(&r), ["/api/v1/feed/collection/102/posts/"]);
}

// --- the plan's words, and Send ---

#[test]
fn words_every_plan_so_a_list_knows_it_for_the_plan() {
    let plan = |count, bytes, free_bytes, resumes| BackupPlan {
        count,
        bytes,
        free_bytes,
        large: false,
        resumes,
    };
    let cases = [
        (plan(Some(3), None, None, false), "Backing up 3 posts."),
        (plan(None, None, None, false), "Backing up every post."),
        (
            plan(Some(12), Some(1536.0), Some(3 * 1024 * 1024 * 1024), true),
            "Backing up 12 posts, about 1.5 KB, 3.0 GB free on the drive; it continues an earlier backup.",
        ),
        (
            plan(None, None, Some(2048), true),
            "Backing up every post, 2.0 KB free on the drive; it continues an earlier backup.",
        ),
        (
            plan(Some(1), None, None, true),
            "Backing up 1 posts; it continues an earlier backup.",
        ),
    ];
    for (plan, words) in cases {
        assert_eq!(plan_warning(&plan), words);
        assert!(is_plan_warning(&plan_warning(&plan)), "{words}");
    }
    assert!(!is_plan_warning("This profile has no highlights."));
}

#[allow(dead_code)]
fn a_job_runs_on_any_thread(job: JobRecord, link: InstagramLink, deps: InstagramJobDeps) {
    fn send<T: Send>(_: T) {}
    send(run_instagram_job(job, link, deps));
}
