//! The backups the Instagram screens start (TS `test/controller.test.ts`, the screen-backup cases at lines 1084–1360,
//! and `instagram-job.test.ts` "waits its turn while a backup from the app's screens runs" with the screen's own
//! profile job), against [`ScreenBackups`] over the jobs rig: the screens hear the `screenBackup` views through `tell`,
//! and the backups' views reach `backup_changed` as the app's `on_backup` hands them over.
//!
//! A job's runner runs inside `create` until it really waits, and a Rust future that is ready doesn't wait: with the
//! rig's instant clock a screen job may already be running when the screen is first told of it (the TS one never is:
//! its first `await` always yields). The case that checks the first view holds the profile's page to see it.

mod instagram_jobs_rig;
mod instagram_profiles_rig;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use instagram_jobs_rig::{JobsRig, collection, jobs_rig, until};
use instagram_profiles_rig::{ProfileSpec, SLOW_DOWN, Site, items, profiles, story};
use serde_json::json;
use tokio::sync::watch;
use turbodl_core::instagram::backup::{BackupKind, BackupState, BackupView};
use turbodl_core::instagram::backups::{BACKUP_RUNNING, StartReason, StartResult};
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::options::{DEFAULT_SAVE_OPTIONS, ProfileSaveOptions};
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_service::{ProfileResult, tagged_unreadable};
use turbodl_core::instagram::saved::{SavedErrorKind, SavedPost};
use turbodl_core::jobs::model::{JobEvent, JobEventBody, JobKind, JobReason, JobRequest, JobState};
use turbodl_core::jobs::screen_job::{
    ScreenBackupState, ScreenBackupView, ScreenBackups, ScreenBackupsDeps, profile_account,
};

const PROFILE_URL: &str = "https://www.instagram.com/sample.user/";
const POSTS_ONLY: ProfileSaveOptions = ProfileSaveOptions {
    highlights: false,
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};
/// posts, then highlights: the parts a signed-out backup can save
const POSTS_AND_HIGHLIGHTS: ProfileSaveOptions = ProfileSaveOptions {
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};
const POSTS_AND_TAGGED: ProfileSaveOptions = ProfileSaveOptions {
    highlights: false,
    ..DEFAULT_SAVE_OPTIONS
};
const PRIVATE: &str = "This account is private.";

fn busy() -> StartResult {
    StartResult::refused(BACKUP_RUNNING, StartReason::Busy)
}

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

fn photo(id: &str) -> SavedPost {
    let url = format!("https://cdn.example/{id}.jpg");
    SavedPost {
        id: id.into(),
        code: None,
        cover: Some(url.clone()),
        items: vec![InstagramItem {
            kind: InstagramMediaKind::Image,
            url,
            width: None,
            height: None,
            duration: None,
            thumbnail: None,
            media_id: Some(id.into()),
            shared: None,
            owner: None,
        }],
        pinned: None,
        unread: None,
        media_type: None,
        sign_in_only: None,
        taken_at: None,
        caption: None,
        tagged_users: None,
    }
}

fn sample() -> ProfileSpec {
    ProfileSpec::new(
        person("5100000000000000001", "sample.user"),
        vec![vec![photo("1"), photo("2")], vec![photo("3")]],
    )
}

fn shut_door() -> ProfileSpec {
    let mut profile = person("52", "shut.door");
    profile.is_private = true;
    profile.following = false;
    ProfileSpec::new(profile, vec![vec![photo("1")]])
}

fn no_highlights() -> ProfileSpec {
    let mut spec = ProfileSpec::new(person("54", "no.highlights"), vec![vec![]]);
    spec.highlights = Some(vec![]);
    spec
}

struct Screen {
    r: JobsRig,
    screen: ScreenBackups,
    told: Arc<Mutex<Vec<Option<ScreenBackupView>>>>,
}

/// The screens' backups over the jobs rig, its one highlight showing story s1.
async fn screen_rig(site: Site) -> Screen {
    let r = jobs_rig(site).await;
    r.r.fake.show("17900000000000002", items(vec![story("s1")]));
    let told: Arc<Mutex<Vec<Option<ScreenBackupView>>>> = Arc::default();
    let screen = ScreenBackups::new(ScreenBackupsDeps {
        jobs: r.jobs.clone(),
        backups: r.r.backups.clone(),
        lane: r.r.lane.clone(),
        session: r.r.session.clone(),
        profiles: r.r.service.clone(),
        saved: r.saved.clone(),
        tell: Arc::new({
            let told = told.clone();
            move |view: Option<&ScreenBackupView>| told.lock().unwrap().push(view.cloned())
        }),
    });
    *r.r.on_backup.lock().unwrap() = Some(Arc::new({
        let screen = screen.clone();
        move |view: &BackupView| screen.backup_changed(Some(view))
    }));
    Screen { r, screen, told }
}

impl Screen {
    fn jobs(&self) -> Vec<turbodl_core::jobs::model::Job> {
        self.r.jobs.list()
    }

    fn told(&self) -> Vec<Option<ScreenBackupView>> {
        self.told.lock().unwrap().clone()
    }

    fn backup(&self) -> Option<BackupView> {
        self.r.r.backups.view()
    }

    /// The backup's view once it no longer runs.
    async fn backup_ends(&self) -> Option<BackupView> {
        until(|| {
            self.backup()
                .is_none_or(|v| v.state != BackupState::Running)
        })
        .await;
        self.backup()
    }

    fn files(&self, parts: &[&str]) -> Vec<String> {
        let mut all = vec!["Instagram"];
        all.extend_from_slice(parts);
        self.r.r.files(&all)
    }

    /// Profile pages opened from the `number`th on wait for the gate.
    fn hold_profile_page(&self, from: usize) -> watch::Sender<bool> {
        let (open, gate) = watch::channel(false);
        self.r.r.fake.tweaks().profile_gate_on = Some(Arc::new(move |_, number| {
            (number >= from).then(|| gate.clone())
        }));
        open
    }

    fn opened(&self) -> Vec<String> {
        self.r.r.fake.opened()
    }
}

fn view(
    username: &str,
    state: ScreenBackupState,
    warnings: &[&str],
    error: Option<&str>,
    ran: bool,
) -> ScreenBackupView {
    ScreenBackupView {
        username: username.into(),
        state,
        warnings: warnings.iter().map(|w| w.to_string()).collect(),
        error: error.map(str::to_string),
        ran,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backs_up_posts_then_highlights_from_the_screen_as_one_backup() {
    let s = screen_rig(profiles(vec![sample()])).await;
    s.r.sign_in();
    assert!(matches!(
        s.r.r.service.load("sample.user").await,
        ProfileResult::Profile { .. }
    ));
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_AND_HIGHLIGHTS)
            .await,
        StartResult::Ok
    );
    let job = s.jobs()[0].clone();
    assert_eq!(
        (job.url.as_str(), job.kind),
        (PROFILE_URL, JobKind::InstagramProfile)
    );
    let ended = s.r.ended(&job.id).await;
    assert_eq!((ended.state, ended.failed_items), (JobState::Done, 0));
    assert_eq!(
        s.files(&["sample.user"]),
        ["1.jpg", "2.jpg", "3.jpg", "Highlights"]
    );
    assert_eq!(s.files(&["sample.user", "Highlights"]), ["s1.jpg"]);
    assert_eq!(s.r.kinds_seen(), ["profile", "highlights"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continues_a_stopped_screen_backup_through_every_part() {
    let s = screen_rig(profiles(vec![sample()])).await;
    let held = s.r.r.cdn.hold();
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_AND_HIGHLIGHTS)
            .await,
        StartResult::Ok
    );
    let first = s.jobs()[0].id.clone();
    s.screen.stop_backup().await;
    // the job stopped with its backup, before its highlights; Continue starts the whole job again
    assert_eq!(s.screen.continue_backup().await, StartResult::Ok);
    let stopped = s.r.ended(&first).await;
    assert_eq!(
        (stopped.state, stopped.reason),
        (JobState::Cancelled, Some(JobReason::Stopped))
    );
    let jobs = s.jobs();
    assert_eq!(jobs.len(), 2);
    let running = s.backup().unwrap();
    assert_eq!(
        (running.kind, running.name.as_str(), running.state),
        (BackupKind::Profile, "sample.user", BackupState::Running)
    );
    held.send_replace(true);
    let again = s.r.ended(&jobs[0].id).await;
    assert_eq!((again.state, again.failed_items), (JobState::Done, 0));
    assert_eq!(
        s.files(&["sample.user"]),
        ["1.jpg", "2.jpg", "3.jpg", "Highlights"]
    );
    assert_eq!(s.files(&["sample.user", "Highlights"]), ["s1.jpg"]);
    assert_eq!(s.r.kinds_seen(), ["profile", "highlights"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continues_a_highlights_backup_started_from_its_tab_by_itself_after_a_screen_backup_of_the_same_profile()
 {
    let s = screen_rig(profiles(vec![sample()])).await;
    let held = s.r.r.cdn.hold();
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_AND_HIGHLIGHTS)
            .await,
        StartResult::Ok
    );
    let job = s.jobs()[0].id.clone();
    s.screen.stop_backup().await;
    s.r.ended(&job).await;
    assert_eq!(
        s.screen
            .start_highlights_backup("sample.user", true, true)
            .await,
        StartResult::Ok
    );
    s.screen.stop_backup().await;
    assert_eq!(s.screen.continue_backup().await, StartResult::Ok);
    let running = s.backup().unwrap();
    assert_eq!(
        (running.kind, running.state),
        (BackupKind::Highlights, BackupState::Running)
    );
    assert_eq!(s.jobs().len(), 1);
    held.send_replace(true);
    let ended = s.backup_ends().await.unwrap();
    assert_eq!(
        (ended.kind, ended.state),
        (BackupKind::Highlights, BackupState::Finished)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_a_screen_backup_while_a_job_holds_the_lane() {
    let mut empty = ProfileSpec::new(person("53", "other.user"), vec![vec![]]);
    empty.profile.post_count = Some(0);
    let s = screen_rig(profiles(vec![sample(), empty])).await;
    // the job's profile page loads until the test lets it: the job holds the lane's turn, no backup running yet
    let (let_in, gate) = watch::channel(false);
    s.r.r.fake.tweaks().profile_gate_on = Some(Arc::new(move |username, _| {
        (username == "other.user").then(|| gate.clone())
    }));
    s.r.sign_in();
    let id =
        s.r.jobs
            .create(JobRequest::url("https://www.instagram.com/other.user/"))
            .id;
    until(|| s.opened().contains(&"other.user".to_string())).await;
    assert_eq!(s.opened(), ["other.user"]);
    assert!(!s.r.r.backups.is_running());
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_ONLY)
            .await,
        StartResult::failed(BACKUP_RUNNING)
    );
    assert_eq!(s.jobs().len(), 1);
    let_in.send_replace(true);
    assert_eq!(s.r.ended(&id).await.state, JobState::Done);
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_ONLY)
            .await,
        StartResult::Ok
    );
}

/// A job that reads as ended keeps no screen backup out: its end is told (to its listeners, the screens, an API
/// stream) before the lane passes its turn on, and whoever hears it, or reads the jobs then, may start the next
/// backup at once (the TS app, single-threaded, never showed that moment).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_reads_as_ended_keeps_no_screen_backup_out() {
    let mut empty = ProfileSpec::new(person("53", "other.user"), vec![vec![]]);
    empty.profile.post_count = Some(0);
    let s = screen_rig(profiles(vec![sample(), empty])).await;
    let (let_in, gate) = watch::channel(false);
    s.r.r.fake.tweaks().profile_gate_on = Some(Arc::new(move |username, _| {
        (username == "other.user").then(|| gate.clone())
    }));
    s.r.sign_in();
    let id =
        s.r.jobs
            .create(JobRequest::url("https://www.instagram.com/other.user/"))
            .id;
    until(|| s.opened().contains(&"other.user".to_string())).await;
    assert!(s.r.r.lane.busy());
    // as the job's end is told: whether it reads as ended, and whether a screen backup would be kept out
    let heard: Arc<Mutex<Option<(bool, bool)>>> = Arc::default();
    let _unsubscribe = s.r.jobs.subscribe(&id, {
        let (heard, jobs, lane, id) = (
            heard.clone(),
            s.r.jobs.clone(),
            s.r.r.lane.clone(),
            id.clone(),
        );
        move |event: &JobEvent| {
            if matches!(event.body, JobEventBody::End { .. }) {
                let ended = jobs.get(&id).is_some_and(|j| j.state.is_ended());
                *heard.lock().unwrap() = Some((ended, lane.busy()));
            }
        }
    });
    let_in.send_replace(true);
    assert_eq!(s.r.ended(&id).await.state, JobState::Done);
    assert_eq!(*heard.lock().unwrap(), Some((true, false)));
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_ONLY)
            .await,
        StartResult::Ok
    );
}

/// A screen job of sample.user (posts, then highlights) that has ended but whose end isn't told yet: it reads as
/// ended and still holds the lane's turn until the returned sender lets its end go on. The site also has
/// second.user (one post).
struct Parked {
    s: Screen,
    first: String,
    go: std::sync::mpsc::Sender<()>,
}

async fn parked_first_job() -> Parked {
    let second = ProfileSpec::new(person("55", "second.user"), vec![vec![photo("4")]]);
    let s = screen_rig(profiles(vec![sample(), second])).await;
    // the second page opened is the highlights part's: the first job waits between its parts until the test lets it
    let let_in = s.hold_profile_page(2);
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_AND_HIGHLIGHTS)
            .await,
        StartResult::Ok
    );
    let first = s.jobs()[0].id.clone();
    until(|| s.opened().len() >= 2).await;
    // the first job's end waits here, after it reads as ended and before its end is told and its turn passed on
    let parked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    // (dropping what subscribe returns keeps the listener)
    let _ = s.r.jobs.subscribe(&first, {
        let parked = parked.clone();
        move |event: &JobEvent| {
            if matches!(&event.body, JobEventBody::State { state } if state.is_ended()) {
                parked.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(20));
            }
        }
    });
    let_in.send_replace(true);
    until(|| parked.load(std::sync::atomic::Ordering::SeqCst)).await;
    assert!(s.r.jobs.get(&first).unwrap().state.is_ended());
    Parked { s, first, go }
}

/// A screen backup started while the last screen job's end is still being told: it waits for the lane's turn, runs,
/// and the late end of the old job tells the screen nothing over the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_screen_backup_started_while_the_last_ones_end_is_told_runs_after_it() {
    let Parked { s, first, go } = parked_first_job().await;
    let started = {
        let screen = s.screen.clone();
        tokio::spawn(async move {
            screen
                .start_profile_backup("second.user", &POSTS_ONLY)
                .await
        })
    };
    // not refused: its job is made, and waits for the turn the first job still holds
    until(|| s.jobs().len() == 2 || started.is_finished()).await;
    assert_eq!(s.jobs().len(), 2, "{:?}", s.jobs());
    assert!(!started.is_finished());
    go.send(()).unwrap();
    assert_eq!(started.await.unwrap(), StartResult::Ok);
    let second_id = s.jobs()[0].id.clone();
    assert_ne!(second_id, first);
    assert_eq!(s.r.ended(&second_id).await.state, JobState::Done);
    assert_eq!(s.r.ended(&first).await.state, JobState::Done);
    // the screen follows the second job to its end; the first one's late end told it nothing
    let last = s.screen.view().unwrap();
    assert_eq!(
        (last.username.as_str(), last.state),
        ("second.user", ScreenBackupState::Done)
    );
    assert_eq!(
        s.told().last().cloned().flatten().map(|v| v.username),
        Some("second.user".to_string())
    );
}

/// Two screen backups started at once in that moment: the first job reads as ended, so one of them gets through; its
/// fresh job waits in the lane, so the other is refused. Exactly one new job.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn two_screen_backups_started_while_the_last_ones_end_is_told_let_one_through() {
    let Parked { s, first, go } = parked_first_job().await;
    let start = |username: &'static str| {
        let screen = s.screen.clone();
        tokio::spawn(async move { screen.start_profile_backup(username, &POSTS_ONLY).await })
    };
    let (a, b) = (start("second.user"), start("sample.user"));
    // one is refused at once; the other's job is made and waits for the turn the first job still holds
    until(|| a.is_finished() || b.is_finished()).await;
    until(|| s.jobs().len() == 2).await;
    assert!(!(a.is_finished() && b.is_finished()));
    go.send(()).unwrap();
    let mut answers = vec![a.await.unwrap(), b.await.unwrap()];
    answers.sort_by_key(|answer| answer.is_ok());
    assert_eq!(
        answers,
        [StartResult::failed(BACKUP_RUNNING), StartResult::Ok]
    );
    let jobs = s.jobs();
    assert_eq!(jobs.len(), 2, "{jobs:?}");
    assert_eq!(s.r.ended(&jobs[0].id).await.state, JobState::Done);
    assert_eq!(s.r.ended(&first).await.state, JobState::Done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_a_screen_backup_with_nothing_to_save() {
    let s = screen_rig(profiles(vec![sample()])).await;
    let nothing = ProfileSaveOptions {
        posts: false,
        highlights: false,
        tagged: false,
        ..DEFAULT_SAVE_OPTIONS
    };
    let no_part = StartResult::failed("Pick at least one of posts, highlights and tagged posts.");
    assert_eq!(
        s.screen.start_profile_backup("sample.user", &nothing).await,
        no_part
    );
    // signed out, tagged posts can't be saved: ticked alone, there is nothing to save
    let tagged = ProfileSaveOptions {
        tagged: true,
        ..nothing
    };
    assert_eq!(
        s.screen.start_profile_backup("sample.user", &tagged).await,
        no_part
    );
    let no_kind = ProfileSaveOptions {
        photos: false,
        videos: false,
        ..DEFAULT_SAVE_OPTIONS
    };
    assert_eq!(
        s.screen.start_profile_backup("sample.user", &no_kind).await,
        StartResult::failed("Pick photos, videos or both.")
    );
    assert_eq!(
        s.screen
            .start_highlights_backup("sample.user", false, false)
            .await,
        StartResult::refused("Pick photos, videos or both.", StartReason::Error)
    );
    assert!(s.jobs().is_empty());
    assert!(s.opened().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_a_private_profiles_refusal() {
    let s = screen_rig(profiles(vec![shut_door()])).await;
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("shut.door", &POSTS_AND_HIGHLIGHTS)
            .await,
        StartResult::failed(PRIVATE)
    );
    let jobs = s.jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        (jobs[0].state, jobs[0].reason, jobs[0].error.as_deref()),
        (JobState::Failed, Some(JobReason::Private), Some(PRIVATE))
    );
    assert!(s.r.r.cdn.fetched().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lets_no_other_backup_in_between_a_screen_backups_parts() {
    let s = screen_rig(profiles(vec![sample()])).await;
    s.r.instagram.posts.lock().unwrap().clear();
    *s.r.collections.0.lock().unwrap() = Ok(Some(vec![collection("102", "Trips", 0, false)]));
    // the second page opened is the highlights part's: its start waits for it until the test lets it load
    let let_in = s.hold_profile_page(2);
    s.r.sign_in();
    s.r.saved.collections(true).await;
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_AND_HIGHLIGHTS)
            .await,
        StartResult::Ok
    );
    let job = s.jobs()[0].id.clone();
    until(|| s.opened().len() >= 2).await;
    // between the parts: the posts' backup finished, no backup runs
    let finished = s.backup().unwrap();
    assert_eq!(
        (finished.kind, finished.state),
        (BackupKind::Profile, BackupState::Finished)
    );
    assert!(!s.r.r.backups.is_running());
    assert_eq!(
        s.screen
            .start_highlights_backup("sample.user", true, true)
            .await,
        busy()
    );
    assert_eq!(s.screen.start_saved_backup("102").await, busy());
    assert_eq!(s.opened().len(), 2);
    let_in.send_replace(true);
    assert_eq!(s.r.ended(&job).await.state, JobState::Done);
    assert_eq!(s.r.kinds_seen(), ["profile", "highlights"]);
    // once it ended, they start
    assert_eq!(s.screen.start_saved_backup("102").await, StartResult::Ok);
    s.backup_ends().await;
    assert_eq!(
        s.screen
            .start_highlights_backup("sample.user", true, true)
            .await,
        StartResult::Ok
    );
    s.backup_ends().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn says_why_a_screen_backup_saved_nothing() {
    let s = screen_rig(profiles(vec![no_highlights()])).await;
    s.r.sign_in();
    let highlights_only = ProfileSaveOptions {
        posts: false,
        tagged: false,
        ..DEFAULT_SAVE_OPTIONS
    };
    assert_eq!(
        s.screen
            .start_profile_backup("no.highlights", &highlights_only)
            .await,
        StartResult::failed("This profile has no highlights.")
    );
    let jobs = s.jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, JobState::Done);
    assert_eq!(jobs[0].warnings, ["This profile has no highlights."]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn says_every_reason_a_screen_backup_saved_nothing() {
    let mut spec = no_highlights();
    spec.tagged = Ok(vec![vec![]]);
    let s = screen_rig(profiles(vec![spec])).await;
    s.r.sign_in();
    let no_posts = ProfileSaveOptions {
        posts: false,
        ..DEFAULT_SAVE_OPTIONS
    };
    assert_eq!(
        s.screen
            .start_profile_backup("no.highlights", &no_posts)
            .await,
        StartResult::failed("This profile has no highlights. This profile has no tagged posts.")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tells_the_screen_a_later_parts_warning_as_it_comes_and_the_backups_end_with_it() {
    let mut spec = sample();
    spec.tagged = Err(SavedErrorKind::BadAnswer);
    let s = screen_rig(profiles(vec![spec])).await;
    // the first page waits: the screen is told of its job before any backup of it runs
    let let_in = s.hold_profile_page(1);
    s.r.sign_in();
    let started = {
        let screen = s.screen.clone();
        tokio::spawn(async move {
            screen
                .start_profile_backup("sample.user", &POSTS_AND_TAGGED)
                .await
        })
    };
    until(|| !s.told().is_empty()).await;
    assert_eq!(
        s.told()[0],
        Some(view(
            "sample.user",
            ScreenBackupState::Running,
            &[],
            None,
            false
        ))
    );
    let_in.send_replace(true);
    assert_eq!(started.await.unwrap(), StartResult::Ok);
    let now = s.screen.view().unwrap();
    assert_eq!(
        (now.username.as_str(), now.state),
        ("sample.user", ScreenBackupState::Running)
    );
    let job = s.jobs()[0].id.clone();
    assert_eq!(s.r.ended(&job).await.state, JobState::Done);
    let unreadable = tagged_unreadable("sample.user");
    // the backup's plan isn't a warning for the screen: its confirmation showed it
    let ended = view(
        "sample.user",
        ScreenBackupState::Done,
        &[&unreadable],
        None,
        true,
    );
    assert_eq!(s.screen.view(), Some(ended.clone()));
    let told = s.told();
    assert!(told.contains(&Some(view(
        "sample.user",
        ScreenBackupState::Running,
        &[&unreadable],
        None,
        true
    ))));
    assert_eq!(told.last().unwrap(), &Some(ended));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forgets_the_screens_ended_backup_once_another_backup_starts() {
    let mut spec = sample();
    spec.tagged = Err(SavedErrorKind::BadAnswer);
    let s = screen_rig(profiles(vec![spec])).await;
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_AND_TAGGED)
            .await,
        StartResult::Ok
    );
    s.r.ended(&s.jobs()[0].id).await;
    assert_eq!(
        s.screen.view().map(|v| v.state),
        Some(ScreenBackupState::Done)
    );
    assert_eq!(
        s.screen
            .start_highlights_backup("sample.user", true, true)
            .await,
        StartResult::Ok
    );
    assert_eq!(s.screen.view(), None);
    assert_eq!(s.told().last().unwrap(), &None);
    s.backup_ends().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_the_screens_backup_failed_with_the_error_a_later_part_was_refused_with() {
    let mut spec = sample();
    spec.tagged = Err(SavedErrorKind::RateLimited);
    let s = screen_rig(profiles(vec![spec])).await;
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_AND_TAGGED)
            .await,
        StartResult::Ok
    );
    let job = s.r.ended(&s.jobs()[0].id).await;
    assert_eq!(
        (job.state, job.reason),
        (JobState::Failed, Some(JobReason::RateLimited))
    );
    // the posts' backup finished; the job didn't
    let backup = s.backup().unwrap();
    assert_eq!(
        (backup.kind, backup.state),
        (BackupKind::Profile, BackupState::Finished)
    );
    let failed = view(
        "sample.user",
        ScreenBackupState::Failed,
        &[],
        Some(SLOW_DOWN),
        true,
    );
    assert_eq!(s.screen.view(), Some(failed.clone()));
    assert_eq!(s.told().last().unwrap(), &Some(failed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tells_the_screen_whether_its_backup_ever_ran_and_keeps_continue_on_the_last_backup_that_did()
 {
    let s = screen_rig(profiles(vec![sample(), shut_door()])).await;
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_ONLY)
            .await,
        StartResult::Ok
    );
    s.r.ended(&s.jobs()[0].id).await;
    let done = s.screen.view().unwrap();
    assert_eq!(
        (done.username.as_str(), done.state, done.ran),
        ("sample.user", ScreenBackupState::Done, true)
    );
    let finished = s.backup().unwrap();
    assert_eq!(
        (finished.kind, finished.name.as_str(), finished.state),
        (BackupKind::Profile, "sample.user", BackupState::Finished)
    );
    // refused at its first part: nothing of it ran
    assert_eq!(
        s.screen
            .start_profile_backup("shut.door", &POSTS_ONLY)
            .await,
        StartResult::failed(PRIVATE)
    );
    assert_eq!(
        s.screen.view(),
        Some(view(
            "shut.door",
            ScreenBackupState::Failed,
            &[],
            Some(PRIVATE),
            false
        ))
    );
    assert_eq!(s.backup(), Some(finished));
    // Continue still goes to the backup the panel shows: profile sample.user's job again
    assert_eq!(s.screen.continue_backup().await, StartResult::Ok);
    let mine: Vec<String> = s
        .jobs()
        .into_iter()
        .filter(|j| j.url == PROFILE_URL)
        .map(|j| j.id)
        .collect();
    assert_eq!(mine.len(), 2);
    for id in &mine {
        s.r.ended(id).await;
    }
    let again = s.screen.view().unwrap();
    assert_eq!((again.username.as_str(), again.ran), ("sample.user", true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_a_screen_backup_between_its_parts() {
    let s = screen_rig(profiles(vec![sample()])).await;
    // the second page opened is the highlights part's: its start waits for it until the test lets it load
    let let_in = s.hold_profile_page(2);
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_AND_HIGHLIGHTS)
            .await,
        StartResult::Ok
    );
    let job = s.jobs()[0].id.clone();
    until(|| s.opened().len() >= 2).await;
    // between the parts: the posts' backup finished, the screen's backup goes on
    let finished = s.backup().unwrap();
    assert_eq!(
        (finished.kind, finished.state),
        (BackupKind::Profile, BackupState::Finished)
    );
    assert_eq!(
        s.screen.view().map(|v| v.state),
        Some(ScreenBackupState::Running)
    );
    // the highlights' run starts on a thread of its own: its stories wait, so none lands before it is stopped
    let held = s.r.r.cdn.hold();
    let stopped = {
        let screen = s.screen.clone();
        tokio::spawn(async move { screen.stop_backup().await })
    };
    until(|| {
        s.r.jobs
            .record(&job)
            .is_some_and(|r| r.cancel_token().is_cancelled())
    })
    .await;
    let_in.send_replace(true);
    stopped.await.unwrap();
    assert_eq!(s.r.ended(&job).await.state, JobState::Cancelled);
    assert_eq!(
        s.screen.view().map(|v| v.state),
        Some(ScreenBackupState::Cancelled)
    );
    let s1 =
        s.r.r
            .dl(&["Instagram", "sample.user", "Highlights", "s1.jpg"]);
    assert!(!Path::new(&s1).exists());
    // the panel offers Continue: the whole job again, every part
    assert_eq!(s.screen.continue_backup().await, StartResult::Ok);
    let again = s.jobs()[0].id.clone();
    assert_ne!(again, job);
    held.send_replace(true);
    assert_eq!(s.r.ended(&again).await.state, JobState::Done);
    assert_eq!(
        s.screen.view().map(|v| v.state),
        Some(ScreenBackupState::Done)
    );
    assert_eq!(s.files(&["sample.user", "Highlights"]), ["s1.jpg"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_one_job_for_two_continues_at_once() {
    let s = screen_rig(profiles(vec![sample()])).await;
    let held = s.r.r.cdn.hold();
    s.r.sign_in();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_ONLY)
            .await,
        StartResult::Ok
    );
    s.screen.stop_backup().await;
    // both park on the stopped job's end; one starts, the other hears a backup runs. Which one isn't fixed: that
    // end is told from the other worker, and may land between the join's polls of the two, so the second polled
    // can find it ended first and claim (the single-threaded TS always answers the first)
    let answers =
        futures_util::future::join(s.screen.continue_backup(), s.screen.continue_backup()).await;
    let mut got = [answers.0, answers.1];
    got.sort_by_key(|a| *a != StartResult::Ok);
    assert_eq!(got, [StartResult::Ok, StartResult::failed(BACKUP_RUNNING)]);
    assert_eq!(s.jobs().len(), 2);
    held.send_replace(true);
    assert_eq!(s.r.ended(&s.jobs()[0].id).await.state, JobState::Done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starts_one_job_for_two_continues_from_two_threads() {
    for _ in 0..10 {
        let s = screen_rig(profiles(vec![sample()])).await;
        let held = s.r.r.cdn.hold();
        s.r.sign_in();
        assert_eq!(
            s.screen
                .start_profile_backup("sample.user", &POSTS_ONLY)
                .await,
            StartResult::Ok
        );
        s.screen.stop_backup().await;
        let continues: Vec<_> = (0..2)
            .map(|_| {
                let screen = s.screen.clone();
                tokio::spawn(async move { screen.continue_backup().await })
            })
            .collect();
        let mut answers = Vec::new();
        for c in continues {
            answers.push(c.await.unwrap());
        }
        assert_eq!(
            answers.iter().filter(|a| a.is_ok()).count(),
            1,
            "{answers:?}"
        );
        assert_eq!(s.jobs().len(), 2);
        held.send_replace(true);
        assert_eq!(s.r.ended(&s.jobs()[0].id).await.state, JobState::Done);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waits_its_turn_while_the_screens_backup_runs_then_starts() {
    let other = ProfileSpec::new(
        InstagramProfile {
            post_count: Some(1),
            ..person("5100000000000000002", "other.user")
        },
        vec![vec![photo("4")]],
    );
    let s = screen_rig(profiles(vec![sample(), other])).await;
    let held = s.r.r.cdn.hold();
    s.r.sign_in();
    assert!(matches!(
        s.r.r.service.load("sample.user").await,
        ProfileResult::Profile { .. }
    ));
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_ONLY)
            .await,
        StartResult::Ok
    );
    let id =
        s.r.jobs
            .create(JobRequest::url("https://www.instagram.com/other.user/"))
            .id;
    // a negative check: a short settle, and the job still waits for the read slot
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s.r.jobs.get(&id).unwrap().state, JobState::Queued);
    assert_eq!(s.opened(), ["sample.user"]);
    held.send_replace(true);
    let job = s.r.ended(&id).await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.files, [s.r.dl(&["other.user", "4.jpg"])]);
    assert_eq!(s.opened(), ["sample.user", "other.user"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_and_tells_the_screen_of_a_job_that_ended_before_its_start_came_back() {
    let s = screen_rig(profiles(vec![sample()])).await;
    s.r.sign_in();
    s.r.r.pacer.hold();
    assert_eq!(
        s.screen
            .start_profile_backup("sample.user", &POSTS_ONLY)
            .await,
        StartResult::failed(SLOW_DOWN)
    );
    let failed = view(
        "sample.user",
        ScreenBackupState::Failed,
        &[],
        Some(SLOW_DOWN),
        false,
    );
    assert_eq!(s.screen.view(), Some(failed.clone()));
    assert_eq!(s.told().last().unwrap(), &Some(failed));
    assert!(!s.screen.goes_on());
}

#[test]
fn knows_the_account_of_a_profiles_backups() {
    assert_eq!(profile_account(Some("profile-5100")), Some("5100".into()));
    assert_eq!(profile_account(Some("highlights-1")), Some("1".into()));
    assert_eq!(profile_account(Some("tagged-x")), Some("x".into()));
    assert_eq!(profile_account(Some("102")), None);
    assert_eq!(profile_account(Some("profile-")), None);
    assert_eq!(profile_account(None), None);
}

#[test]
fn writes_the_screens_view_in_the_apps_json_shape() {
    let failed = view("u", ScreenBackupState::Failed, &[], Some("e"), false);
    assert_eq!(
        serde_json::to_value(&failed).unwrap(),
        json!({ "username": "u", "state": "failed", "warnings": [], "error": "e", "ran": false })
    );
    let done = view("u", ScreenBackupState::Done, &["w"], None, true);
    assert_eq!(
        serde_json::to_value(&done).unwrap(),
        json!({ "username": "u", "state": "done", "warnings": ["w"], "ran": true })
    );
}
