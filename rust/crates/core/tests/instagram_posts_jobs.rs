//! Posts-only jobs (TS `test/jobs/posts-job.test.ts`): a profile's posts, or one post, sent as `post` events, saving
//! nothing; nothing read before a client follows, and a list nobody follows stopped. Every case but "a posts-only
//! file link fails unsupported": that one is the app's job runner's (TS `controller.ts` `runJob`), ported with it.
//! Plus what the TS leaves out: no browser on a post link, and the 60 s that `run_instagram_job` gives a list.
//!
//! The TS cases run through the app's controller; here the jobs rig wires the same pieces. The cases that fake the
//! TS timers run on tokio's paused time, driving a job by hand with a 1 s no-follower stop.

mod instagram_jobs_rig;
mod instagram_profiles_rig;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use instagram_jobs_rig::{JobsRig, jobs_rig, until};
use instagram_profiles_rig::{SLOW_DOWN, Site, detailed, public_profile, signed_out_cover};
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::backups::StartResult;
use turbodl_core::instagram::driver::NO_BROWSER;
use turbodl_core::instagram::finder::FindOutcome;
use turbodl_core::instagram::lane::{LaneBackup, LaneJob, slowed_down};
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind, PostDetails};
use turbodl_core::instagram::options::JobOptions;
use turbodl_core::instagram::saved::SavedPost;
use turbodl_core::jobs::job_record::JobRecord;
use turbodl_core::jobs::model::{
    Job, JobEvent, JobEventBody, JobKind, JobReason, JobRequest, JobState,
};
use turbodl_core::jobs::posts_job::{POSTS_UNSUPPORTED, run_posts_job};

const UNSUPPORTED: &str = "Post lists take profile, post and reel links.";
const NOBODY_FOLLOWING: &str = "Nobody followed the list for 60 s; it was stopped.";
const NOTHING_SHOWN: &str =
    "Instagram showed nothing at this link; it may not exist, or the page was too slow.";
const PROFILE: &str = "https://www.instagram.com/sample.user/";
const POST: &str = "https://www.instagram.com/p/C9/";

// --- posts and pages ---

/// Unix seconds at midnight UTC on that day of October 2026.
fn day(d: u32) -> i64 {
    NaiveDate::from_ymd_opt(2026, 10, d)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp()
}

fn photo(code: &str) -> InstagramItem {
    InstagramItem {
        kind: InstagramMediaKind::Image,
        url: format!("https://cdn.example/{code}.jpg"),
        width: Some(1080),
        height: Some(1350),
        duration: None,
        thumbnail: None,
        media_id: Some(format!("{code}-1")),
        shared: None,
        owner: Some("sample.user".into()),
    }
}

/// A post's own page: one photo, taken on that day, by sample.user.
fn shown(code: &str, d: u32, caption: Option<&str>) -> FindOutcome {
    detailed(
        vec![photo(code)],
        PostDetails {
            taken_at: Some(day(d)),
            caption: caption.map(str::to_string),
            tagged_users: vec![],
            owner: Some("sample.user".into()),
            pinned: None,
        },
    )
}

fn covers(codes: &[&str]) -> Vec<SavedPost> {
    codes
        .iter()
        .map(|code| signed_out_cover(&format!("id-{code}"), code))
        .collect()
}

/// sample.user seen signed out (TS `fakeSignedOut`): its listing's pages, its posts' pages on these days.
async fn signed_out(pages: &[(&str, u32)], listing: Vec<Vec<SavedPost>>) -> JobsRig {
    let r = jobs_rig(Site::SignedOut {
        profile: public_profile(),
        listing,
        tray: vec![],
    })
    .await;
    for (code, d) in pages {
        r.r.fake.show(code, shown(code, *d, None));
    }
    r
}

/// The fake's finder answering `outcome` for one post's page.
fn answering(r: &JobsRig, code: &str, outcome: FindOutcome) {
    let code = code.to_string();
    r.r.fake.tweaks().find = Some(Arc::new(move |link, found| match link {
        InstagramLink::Post { code: c } if *c == code => outcome.clone(),
        _ => found,
    }));
}

/// Post pages that never answer until the job is called off (a list that is still reading).
fn hanging(r: &JobsRig) {
    r.r.fake.tweaks().posts_hang = true;
}

// --- jobs ---

fn posts_only(options: JobOptions) -> JobOptions {
    JobOptions {
        posts_only: Some(true),
        ..options
    }
}

fn request(url: &str, options: JobOptions) -> JobRequest {
    JobRequest {
        options: Some(posts_only(options)),
        ..JobRequest::url(url)
    }
}

/// Runs a posts-only job through the jobs, following its events from the start.
async fn run(r: &JobsRig, url: &str, options: JobOptions) -> (Job, Vec<JobEvent>) {
    let (id, events) = r.create_followed(request(url, options));
    let job = r.ended(&id).await;
    let events = events.lock().unwrap().clone();
    (job, events)
}

fn post_codes(events: &[JobEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.body {
            JobEventBody::Post { post } => Some(post.code.clone()),
            _ => None,
        })
        .collect()
}

fn failed(job: &Job) -> (JobState, Option<JobReason>, Option<&str>) {
    (job.state, job.reason, job.error.as_deref())
}

/// A job driven by hand, as the TS cases make one.
fn record(url: &str, kind: JobKind) -> JobRecord {
    JobRecord::new(
        "j1",
        request(url, JobOptions::default()),
        kind,
        Arc::new(|| 0),
    )
}

fn profile_link() -> InstagramLink {
    InstagramLink::Profile {
        username: "sample.user".into(),
    }
}

fn post_link() -> InstagramLink {
    InstagramLink::Post { code: "C9".into() }
}

const SECOND: Duration = Duration::from_secs(1);

async fn ms(n: u64) {
    tokio::time::sleep(Duration::from_millis(n)).await;
}

/// Waits for a job's run to end, by now: the no-follower stop (or a cancel) has come already, so the run ends within
/// a moment of tokio's time (as the TS `await running` after its timers ran); one that doesn't fails the test.
async fn ends(run: tokio::task::JoinHandle<()>) {
    tokio::time::timeout(Duration::from_millis(100), run)
        .await
        .expect("the job's run didn't end in time")
        .unwrap();
}

#[test]
fn says_what_post_lists_take() {
    assert_eq!(POSTS_UNSUPPORTED, UNSUPPORTED);
}

#[tokio::test]
async fn a_posts_only_profile_job_emits_each_post_and_ends_done_saving_nothing() {
    let r = signed_out(
        &[("C1", 20), ("C2", 19), ("C3", 18)],
        vec![covers(&["C1", "C2"]), covers(&["C3"])],
    )
    .await;
    let (job, events) = run(&r, PROFILE, JobOptions::default()).await;
    assert_eq!(
        (job.kind, job.state, job.failed_items, job.progress.done),
        (JobKind::InstagramProfile, JobState::Done, 0, 3)
    );
    assert!(job.files.is_empty() && job.warnings.is_empty());
    assert_eq!(post_codes(&events), ["C1", "C2", "C3"]);
    assert!(matches!(
        events.last().unwrap().body,
        JobEventBody::End { .. }
    ));
    assert!(r.manager.list().is_empty());
    assert!(r.r.backups.target().is_none());
}

#[tokio::test]
async fn passes_since_limit_and_known_to_the_list() {
    let r = signed_out(
        &[("C1", 20), ("C2", 19), ("C3", 5), ("C4", 4), ("C5", 3)],
        vec![covers(&["C1", "C2", "C3", "C4", "C5"])],
    )
    .await;
    let options = JobOptions {
        since: Some("2026-10-10T00:00:00.000Z".into()),
        known: Some(vec!["C1".into()]),
        limit: Some(2),
        ..JobOptions::default()
    };
    let (_, events) = run(&r, PROFILE, options).await;
    let sent: Vec<(String, bool)> = events
        .iter()
        .filter_map(|e| match &e.body {
            JobEventBody::Post { post } => Some((post.code.clone(), post.known == Some(true))),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [("C1".into(), true), ("C2".into(), false)]);
    assert_eq!(r.r.fake.read(), ["C2"]);
}

/// The list ends at its `since`, in seconds: at the first post taken before it past the first 3 places (C5, on the
/// 5th), which isn't sent. C3, old too, is in the places a pinned post may hold; C4 is newer than the `since`.
/// Without the `since` all 5 would be sent; with it in ms (every post older), the list would end at C4.
#[tokio::test]
async fn ends_the_list_at_since() {
    let r = signed_out(
        &[("C1", 20), ("C2", 19), ("C3", 5), ("C4", 17), ("C5", 5)],
        vec![covers(&["C1", "C2", "C3", "C4", "C5"])],
    )
    .await;
    let options = JobOptions {
        // the 10th of October, read as JS reads the text the API keeps
        since: Some("2026-10-10T00:00:00.000Z".into()),
        ..JobOptions::default()
    };
    let (job, events) = run(&r, PROFILE, options).await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(post_codes(&events), ["C1", "C2", "C3", "C4"]);
}

#[tokio::test]
async fn a_posts_only_post_link_emits_its_one_post() {
    let r = signed_out(&[], vec![]).await;
    r.r.fake.show("C9", shown("C9", 12, Some("Solo")));
    let (job, events) = run(&r, POST, JobOptions::default()).await;
    assert_eq!((job.state, job.progress.done), (JobState::Done, 1));
    assert!(job.files.is_empty());
    let posts: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.body {
            JobEventBody::Post { post } => Some((post.code.clone(), post.caption.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(posts, [("C9".into(), Some("Solo".into()))]);
    assert!(r.manager.list().is_empty());
}

#[tokio::test]
async fn a_posts_only_post_link_fails_with_an_error_not_not_found_when_instagram_shows_nothing_and_sign_in_required_when_it_needs_a_sign_in()
 {
    let r = signed_out(&[], vec![]).await;
    let (job, _) = run(&r, POST, JobOptions::default()).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::Error),
            Some(NOTHING_SHOWN)
        )
    );
    answering(&r, "C9", FindOutcome::SignInOnly);
    let (job, _) = run(&r, POST, JobOptions::default()).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::SignInRequired),
            Some("Instagram shows this post only to signed-in visitors.")
        )
    );
}

#[tokio::test]
async fn a_posts_only_post_link_ends_rate_limited_on_the_login_wall() {
    let r = signed_out(&[], vec![]).await;
    answering(&r, "C9", FindOutcome::SignedOut { at: None });
    let (job, _) = run(&r, POST, JobOptions::default()).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
}

#[tokio::test]
async fn a_posts_only_post_link_ends_sign_in_required_when_the_session_expired() {
    let r = signed_out(&[], vec![]).await;
    answering(&r, "C9", FindOutcome::SignedOut { at: None });
    r.sign_in();
    let (job, _) = run(&r, POST, JobOptions::default()).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::SignInRequired),
            Some("Sign in to Instagram to read this link.")
        )
    );
}

#[tokio::test]
async fn a_posts_only_story_link_fails_unsupported() {
    let r = signed_out(&[], vec![]).await;
    let (job, _) = run(
        &r,
        "https://www.instagram.com/stories/sample.user/3000000000000000001/",
        JobOptions::default(),
    )
    .await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::Unsupported),
            Some(UNSUPPORTED)
        )
    );
    assert!(r.r.fake.opened().is_empty());
    assert!(r.r.fake.read().is_empty());
}

#[tokio::test]
async fn ends_done_but_limited_with_the_warning_when_posts_need_a_sign_in() {
    let r = signed_out(&[("C1", 20), ("C3", 18)], vec![covers(&["C1", "C2", "C3"])]).await;
    answering(&r, "C2", FindOutcome::SignInOnly);
    let (job, events) = run(&r, PROFILE, JobOptions::default()).await;
    assert_eq!(
        (job.state, job.limited, job.reason),
        (JobState::Done, Some(true), Some(JobReason::SignInRequired))
    );
    assert_eq!(
        job.warnings,
        ["1 post is shown only to signed-in visitors; sign in to save them."]
    );
    assert_eq!(post_codes(&events), ["C1", "C2", "C3"]);
}

#[tokio::test]
async fn warns_about_posts_that_showed_nothing_and_counts_them_as_failed_items_the_sign_in_warning_first()
 {
    let r = signed_out(&[("C1", 20)], vec![covers(&["C1", "C2"])]).await;
    let (job, _) = run(&r, PROFILE, JobOptions::default()).await;
    assert_eq!((job.state, job.failed_items), (JobState::Done, 1));
    assert_eq!(job.warnings, ["1 post showed nothing and was skipped."]);

    let r = signed_out(&[("C1", 20)], vec![covers(&["C1", "C2", "C3", "C4"])]).await;
    answering(&r, "C3", FindOutcome::SignInOnly);
    let (job, _) = run(&r, PROFILE, JobOptions::default()).await;
    assert_eq!(
        (job.state, job.limited, job.failed_items),
        (JobState::Done, Some(true), 2)
    );
    assert_eq!(
        job.warnings,
        [
            "1 post is shown only to signed-in visitors; sign in to save them.",
            "2 posts showed nothing and were skipped."
        ]
    );
}

#[tokio::test]
async fn ends_rate_limited_on_the_login_wall_and_ends_the_lanes_waiting_jobs_with_it() {
    let r = signed_out(&[("C1", 20), ("C2", 19)], vec![covers(&["C1", "C2"])]).await;
    answering(&r, "C2", FindOutcome::SignedOut { at: None });
    // a lane job holding the turn, and one waiting for it: only a slow-down ends the wait
    let holder = LaneJob::new(CancellationToken::new(), CancellationToken::new());
    let ok = || async { StartResult::Ok };
    assert_eq!(
        r.r.lane.backup(&holder, ok).await,
        LaneBackup::Answer(StartResult::Ok)
    );
    let waiter = LaneJob::new(CancellationToken::new(), CancellationToken::new());
    let waiting = tokio::spawn({
        let lane = r.r.lane.clone();
        async move { lane.backup(&waiter, ok).await }
    });
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished());

    let (job, events) = run(&r, PROFILE, JobOptions::default()).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
    assert_eq!(job.progress.done, 1);
    assert_eq!(post_codes(&events), ["C1"]);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap(),
        LaneBackup::Answer(slowed_down())
    );
    assert!(r.r.pacer.held());
    // while the slow-down holds, a later list asks nothing
    let read = r.r.fake.read().len();
    let (job, _) = run(&r, POST, JobOptions::default()).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
    assert_eq!(r.r.fake.read().len(), read);
    holder.end();
}

/// The link's kind is looked at before Instagram's slow-down: a story link is refused as one a list doesn't take, even
/// while the slow-down holds; a profile link is then refused as slowed down, asking nothing.
#[tokio::test]
async fn tells_a_link_it_doesnt_take_before_instagrams_slow_down() {
    let r = signed_out(&[("C1", 20)], vec![covers(&["C1"])]).await;
    r.r.pacer.hold();
    let (job, _) = run(
        &r,
        "https://www.instagram.com/stories/sample.user/3000000000000000001/",
        JobOptions::default(),
    )
    .await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::Unsupported),
            Some(UNSUPPORTED)
        )
    );
    let (job, _) = run(&r, PROFILE, JobOptions::default()).await;
    assert_eq!(
        failed(&job),
        (
            JobState::Failed,
            Some(JobReason::RateLimited),
            Some(SLOW_DOWN)
        )
    );
    assert!(r.r.fake.opened().is_empty());
    assert!(r.r.fake.read().is_empty());
}

#[tokio::test(start_paused = true)]
async fn is_cancelled_after_60_s_with_nobody_following_and_asks_instagram_nothing_more() {
    let r = signed_out(&[], vec![covers(&["C1", "C2"])]).await;
    hanging(&r);
    let job = record(PROFILE, JobKind::InstagramProfile);
    let unfollow = job.subscribe(|_| {});
    let running = tokio::spawn(run_posts_job(
        job.clone(),
        profile_link(),
        r.deps.clone(),
        SECOND,
    ));
    ms(500).await;
    assert_eq!(job.view().state, JobState::Running);
    unfollow.unsubscribe();
    ms(1000).await;
    ends(running).await;
    let last = job.view();
    assert_eq!(last.state, JobState::Cancelled);
    assert_eq!(last.warnings, [NOBODY_FOLLOWING]);
    assert_eq!(r.r.fake.read(), ["C1"]);
    ms(10_000).await;
    assert_eq!(r.r.fake.read(), ["C1"]);
}

#[tokio::test(start_paused = true)]
async fn doesnt_read_anything_until_someone_follows() {
    let r = signed_out(&[("C1", 20), ("C9", 12)], vec![covers(&["C1"])]).await;
    let profile = record(PROFILE, JobKind::InstagramProfile);
    let post = JobRecord::new(
        "j2",
        request(POST, JobOptions::default()),
        JobKind::InstagramPost,
        Arc::new(|| 0),
    );
    let running = [
        tokio::spawn(run_posts_job(
            profile.clone(),
            profile_link(),
            r.deps.clone(),
            SECOND,
        )),
        tokio::spawn(run_posts_job(
            post.clone(),
            post_link(),
            r.deps.clone(),
            SECOND,
        )),
    ];
    ms(500).await;
    // waiting in running, where the no-follower rule watches it
    assert_eq!(
        [profile.view().state, post.view().state],
        [JobState::Running, JobState::Running]
    );
    assert!(r.r.fake.opened().is_empty());
    assert!(r.r.fake.read().is_empty());
    // nobody ever came: cancelled 60 s (here 1 s) after it was made, having asked Instagram nothing
    ms(1000).await;
    for run in running {
        ends(run).await;
    }
    for job in [&profile, &post] {
        let last = job.view();
        assert_eq!((last.state, last.progress.done), (JobState::Cancelled, 0));
        assert_eq!(last.warnings, [NOBODY_FOLLOWING]);
    }
    assert!(r.r.fake.opened().is_empty());
    assert!(r.r.fake.read().is_empty());
}

#[tokio::test]
async fn starts_once_a_follower_subscribes() {
    let r = signed_out(&[("C1", 20), ("C2", 19)], vec![covers(&["C1", "C2"])]).await;
    let job = record(PROFILE, JobKind::InstagramProfile);
    let running = tokio::spawn(run_posts_job(
        job.clone(),
        profile_link(),
        r.deps.clone(),
        Duration::from_secs(60),
    ));
    // a while for a read, were it not waiting for a follower (as the TS case waits): nothing to await for what
    // must not happen
    ms(20).await;
    assert!(r.r.fake.opened().is_empty());
    let events: Arc<Mutex<Vec<JobEvent>>> = Arc::default();
    job.subscribe({
        let events = events.clone();
        move |e| events.lock().unwrap().push(e.clone())
    });
    tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .unwrap()
        .unwrap();
    let last = job.view();
    assert_eq!((last.state, last.progress.done), (JobState::Done, 2));
    assert_eq!(post_codes(&events.lock().unwrap()), ["C1", "C2"]);
    assert_eq!(r.r.fake.read(), ["C1", "C2"]);
}

#[tokio::test(start_paused = true)]
async fn keeps_running_while_someone_follows() {
    let r = signed_out(&[], vec![covers(&["C1"])]).await;
    hanging(&r);
    let job = record(PROFILE, JobKind::InstagramProfile);
    job.subscribe(|_| {});
    let running = tokio::spawn(run_posts_job(
        job.clone(),
        profile_link(),
        r.deps.clone(),
        SECOND,
    ));
    ms(10_000).await;
    let now = job.view();
    assert_eq!(now.state, JobState::Running);
    assert!(now.warnings.is_empty());
    job.cancel();
    ends(running).await;
    assert_eq!(job.view().state, JobState::Cancelled);
}

#[tokio::test]
async fn a_client_cancel_stops_the_list_at_once() {
    let r = signed_out(&[], vec![covers(&["C1", "C2"])]).await;
    hanging(&r);
    let (id, _events) = r.create_followed(request(PROFILE, JobOptions::default()));
    until(|| !r.r.fake.read().is_empty()).await;
    assert_eq!(r.r.fake.read(), ["C1"]);
    r.jobs.cancel(&id);
    assert_eq!(r.ended(&id).await.state, JobState::Cancelled);
    assert_eq!(r.r.fake.read(), ["C1"]);
    assert!(r.manager.list().is_empty());
}

// --- beyond the TS cases ---

/// "No browser" reaches the client as the job's error (a post link's page couldn't be opened).
#[tokio::test]
async fn a_posts_only_post_link_fails_with_the_reason_when_no_browser_is_installed() {
    let r = signed_out(&[], vec![]).await;
    r.r.fake.tweaks().find = Some(Arc::new(|_, _| FindOutcome::Failed(NO_BROWSER.into())));
    let (job, _) = run(&r, POST, JobOptions::default()).await;
    assert_eq!(
        failed(&job),
        (JobState::Failed, Some(JobReason::Error), Some(NO_BROWSER))
    );
    assert!(!r.r.pacer.held());
}

/// A list made through the jobs gets 60 s to be followed, not more, not less.
#[tokio::test(start_paused = true)]
async fn a_list_made_through_the_jobs_is_stopped_after_60_s_with_nobody_following() {
    let r = signed_out(&[("C1", 20)], vec![covers(&["C1"])]).await;
    let id = r.jobs.create(request(PROFILE, JobOptions::default())).id;
    ms(59_000).await;
    assert_eq!(r.jobs.get(&id).unwrap().state, JobState::Running);
    ms(2_000).await;
    let last = r.jobs.get(&id).unwrap();
    assert_eq!(last.state, JobState::Cancelled);
    assert_eq!(last.warnings, [NOBODY_FOLLOWING]);
    assert!(r.r.fake.opened().is_empty());
}

/// A posts-only request never runs a backup, a dir and name not even warned about (the list saves nothing).
#[tokio::test]
async fn a_posts_only_request_runs_no_backup_and_ignores_dir_and_name() {
    let r = signed_out(&[("C1", 20)], vec![covers(&["C1"])]).await;
    let request = JobRequest {
        dir: Some("C:\\elsewhere".into()),
        name: Some("x".into()),
        ..request(PROFILE, JobOptions::default())
    };
    let (id, _events) = r.create_followed(request);
    let job = r.ended(&id).await;
    assert_eq!(job.state, JobState::Done);
    assert!(job.warnings.is_empty());
    assert!(r.r.views.lock().unwrap().is_empty());
    assert!(r.manager.list().is_empty());
}
