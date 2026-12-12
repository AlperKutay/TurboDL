//! A profile list in the app (TS `test/controller.test.ts` "profile lists", the cases about the list rather than
//! IPC, the settings it remembers or the .txt it reads): its rows run as ordinary profile jobs over the jobs rig, its
//! file `instagram-profile-list.json` in the rig's user data folder.

mod instagram_jobs_rig;
mod instagram_profiles_rig;

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use instagram_jobs_rig::{JobsRig, jobs_rig, until};
use instagram_profiles_rig::{ProfileSpec, Site, items, profiles, story};
use serde_json::{Value, json};
use tokio::sync::watch;
use turbodl_core::instagram::backup::{BackupKind, BackupState};
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::options::{DEFAULT_SAVE_OPTIONS, ProfileSaveOptions};
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, ListWait, ProfileListRow, ProfileListView,
};
use turbodl_core::instagram::saved::SavedPost;
use turbodl_core::jobs::job_record::JobClock;
use turbodl_core::jobs::list_jobs::{LIST_FILE, ListDeps, ProfileListFile, continue_problem};
use turbodl_core::jobs::model::{JobReason, JobRequest, JobState};
use turbodl_core::jobs::profile_lists::{ListStart, ProfileLists};
use turbodl_core::jobs::screen_job::{ScreenBackupView, ScreenBackups, ScreenBackupsDeps};

const POSTS_ONLY: ProfileSaveOptions = ProfileSaveOptions {
    highlights: false,
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};
const POSTS_AND_HIGHLIGHTS: ProfileSaveOptions = ProfileSaveOptions {
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};
const NOTHING: ProfileSaveOptions = ProfileSaveOptions {
    posts: false,
    highlights: false,
    tagged: false,
    ..DEFAULT_SAVE_OPTIONS
};
const FINISHED_NOTE: &str = "Profile list finished: 2 backed up, 0 skipped.";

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

/// sample.user: posts 1, 2 and 3 on two pages
fn sample() -> ProfileSpec {
    ProfileSpec::new(
        person("5100000000000000001", "sample.user"),
        vec![vec![photo("1"), photo("2")], vec![photo("3")]],
    )
}

/// other.user: posts 1 and 3
fn other() -> ProfileSpec {
    ProfileSpec::new(
        person("53", "other.user"),
        vec![vec![photo("1"), photo("3")]],
    )
}

type Told = Arc<Mutex<Vec<Option<ProfileListView>>>>;

struct ListRig {
    r: JobsRig,
    lists: ProfileLists,
    file: Arc<ProfileListFile>,
    told: Told,
    notes: Arc<Mutex<Vec<String>>>,
}

fn list_file(r: &JobsRig) -> PathBuf {
    r.r.user_data.join(LIST_FILE)
}

/// The list over the jobs rig, from what its file holds (`stored`, written first) as the app starts.
async fn list_rig(site: Site, stored: Option<&str>) -> ListRig {
    list_rig_at(site, stored, None).await
}

/// As `list_rig`, its clock `now` (the system's when None).
async fn list_rig_at(site: Site, stored: Option<&str>, now: Option<JobClock>) -> ListRig {
    let r = jobs_rig(site).await;
    // the profile's one highlight shows story s1
    r.r.fake.show("17900000000000002", items(vec![story("s1")]));
    if let Some(text) = stored {
        fs::write(list_file(&r), text).unwrap();
    }
    let file = Arc::new(ProfileListFile::new(&r.r.user_data));
    let told: Told = Arc::default();
    let notes: Arc<Mutex<Vec<String>>> = Arc::default();
    let lists = ProfileLists::new(Arc::new(ListDeps {
        jobs: r.jobs.clone(),
        file: file.clone(),
        profiles: r.r.service.clone(),
        now,
        on_change: Arc::new({
            let told = told.clone();
            move |list: Option<&ProfileListView>| told.lock().unwrap().push(list.cloned())
        }),
        notify: Arc::new({
            let notes = notes.clone();
            move |text: &str| notes.lock().unwrap().push(text.into())
        }),
    }));
    ListRig {
        r,
        lists,
        file,
        told,
        notes,
    }
}

fn list(usernames: &[&str], options: ProfileSaveOptions) -> ListStart {
    ListStart {
        name: "friends.txt".into(),
        usernames: usernames.iter().map(|s| s.to_string()).collect(),
        options,
        wait: ListWait { min: 0, max: 0 },
    }
}

fn row(username: &str, state: ListRowState) -> ProfileListRow {
    ProfileListRow {
        username: username.into(),
        state,
        note: None,
        files: None,
        fetched: None,
    }
}

fn done_row(username: &str, files: u64, fetched: u64) -> ProfileListRow {
    ProfileListRow {
        files: Some(files),
        fetched: Some(fetched),
        ..row(username, ListRowState::Done)
    }
}

impl ListRig {
    fn view(&self) -> Option<ProfileListView> {
        self.lists.view()
    }

    /// The list once it no longer goes on by itself.
    async fn list_ends(&self) -> ProfileListView {
        until(|| {
            self.view().is_some_and(|l| {
                !matches!(
                    l.state,
                    ListState::Running | ListState::Waiting | ListState::SlowedDown
                )
            })
        })
        .await;
        self.view().unwrap()
    }

    fn told(&self) -> Vec<Option<ProfileListView>> {
        self.told.lock().unwrap().clone()
    }

    fn notes(&self) -> Vec<String> {
        self.notes.lock().unwrap().clone()
    }

    fn jobs(&self) -> Vec<(String, JobState)> {
        self.r
            .jobs
            .list()
            .into_iter()
            .map(|j| (j.url, j.state))
            .collect()
    }

    fn files(&self, parts: &[&str]) -> Vec<String> {
        let mut all = vec!["Instagram"];
        all.extend_from_slice(parts);
        self.r.r.files(&all)
    }

    fn stored(&self) -> Option<Value> {
        let text = fs::read_to_string(list_file(&self.r)).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }
}

fn jobs(list: &[(&str, JobState)]) -> Vec<(String, JobState)> {
    list.iter().map(|(u, s)| (u.to_string(), *s)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_a_list_of_two_profiles_through_profile_jobs_and_finishes() {
    let l = list_rig(profiles(vec![sample(), other()]), None).await;
    l.r.sign_in();
    // the names as Instagram's addresses have them
    assert_eq!(
        l.lists
            .begin(list(&["Sample.User", "@other.user"], POSTS_ONLY), true),
        Ok(())
    );
    let view = l.list_ends().await;
    assert_eq!(
        view,
        ProfileListView {
            name: "friends.txt".into(),
            rows: vec![
                // files: what the Profiles list says each one's backups saved; fetched: this run's new files
                done_row("sample.user", 3, 3),
                done_row("other.user", 2, 2),
            ],
            index: 2,
            state: ListState::Finished,
            next_at: None,
            message: None,
            options: POSTS_ONLY,
            wait: ListWait { min: 0, max: 0 },
            progress: None,
        }
    );
    assert_eq!(l.files(&["sample.user"]), ["1.jpg", "2.jpg", "3.jpg"]);
    assert_eq!(l.files(&["other.user"]), ["1.jpg", "3.jpg"]);
    let mut saved: Vec<(String, usize)> =
        l.r.r
            .service
            .profiles_list()
            .into_iter()
            .map(|p| (p.username, p.saved))
            .collect();
    saved.sort();
    assert_eq!(
        saved,
        [("other.user".to_string(), 2), ("sample.user".into(), 3)]
    );
    // ordinary profile jobs, one per profile
    assert_eq!(
        l.jobs(),
        jobs(&[
            ("https://www.instagram.com/other.user/", JobState::Done),
            ("https://www.instagram.com/sample.user/", JobState::Done),
        ])
    );
    assert_eq!(l.notes(), [FINISHED_NOTE]);
    assert_eq!(l.view(), Some(view.clone()));
    // every change told
    let told = l.told();
    let first = told[0].as_ref().unwrap();
    assert_eq!(
        (first.name.as_str(), first.state, first.index),
        ("friends.txt", ListState::Running, 0)
    );
    let row_states: Vec<String> = told
        .iter()
        .flatten()
        .map(|l| {
            l.rows
                .iter()
                .map(|r| {
                    serde_json::to_value(r.state)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert!(row_states.contains(&"running waiting".to_string()));
    assert!(row_states.contains(&"done running".to_string()));
    assert_eq!(told.last().unwrap().as_ref(), Some(&view));
    // the list's last change is written when the app quits
    l.file.flush().unwrap();
    assert_eq!(l.stored(), Some(serde_json::to_value(&view).unwrap()));

    // files already in place count as saved, not as fetched: its ledger forgotten, its files kept
    l.r.r.service.remove("5100000000000000001").unwrap();
    assert_eq!(l.lists.close(), Ok(()));
    assert_eq!(
        l.lists.begin(list(&["sample.user"], POSTS_ONLY), true),
        Ok(())
    );
    let again = l.list_ends().await;
    assert_eq!(
        (again.state, again.rows),
        (ListState::Finished, vec![done_row("sample.user", 3, 0)])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_the_list_when_its_running_backup_is_stopped_from_the_screen() {
    let l = list_rig(profiles(vec![sample(), other()]), None).await;
    let held = l.r.r.cdn.hold();
    l.r.sign_in();
    assert_eq!(
        l.lists
            .begin(list(&["sample.user", "other.user"], POSTS_ONLY), true),
        Ok(())
    );
    until(|| l.r.r.backups.is_running()).await;
    let running = l.r.r.backups.view().unwrap();
    assert_eq!(
        (running.kind, running.name.as_str(), running.state),
        (BackupKind::Profile, "sample.user", BackupState::Running)
    );
    l.r.r.backups.stop().await;
    let view = l.list_ends().await;
    assert_eq!(
        (view.state, view.index, view.rows),
        (
            ListState::Stopped,
            0,
            vec![
                row("sample.user", ListRowState::Waiting),
                row("other.user", ListRowState::Waiting)
            ]
        )
    );
    let stopped = l.r.jobs.list();
    assert_eq!(stopped.len(), 1);
    assert_eq!(
        (stopped[0].state, stopped[0].reason),
        (JobState::Cancelled, Some(JobReason::Stopped))
    );
    assert!(l.notes().is_empty());
    // Continue goes on from that profile
    held.send_replace(true);
    assert_eq!(l.lists.continue_list(None), Ok(()));
    let view = l.list_ends().await;
    assert_eq!(
        (view.state, view.rows),
        (
            ListState::Finished,
            vec![done_row("sample.user", 3, 3), done_row("other.user", 2, 2)]
        )
    );
    assert_eq!(l.r.jobs.list().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lists_stop_stops_it_between_a_profiles_parts_the_screens_stop_doesnt() {
    let l = list_rig(profiles(vec![sample(), other()]), None).await;
    // the second page opened is the highlights part's: its start waits for it until the test lets it load
    let (let_in, gate) = watch::channel(false);
    l.r.r.fake.tweaks().profile_gate_on = Some(Arc::new(move |_, number| {
        (number >= 2).then(|| gate.clone())
    }));
    l.r.sign_in();
    assert_eq!(
        l.lists.begin(
            list(&["sample.user", "other.user"], POSTS_AND_HIGHLIGHTS),
            true
        ),
        Ok(())
    );
    until(|| l.r.r.fake.opened().len() >= 2).await;
    // between the parts: the posts' backup finished, no backup runs
    let between = l.r.r.backups.view().unwrap();
    assert_eq!(
        (between.kind, between.state),
        (BackupKind::Profile, BackupState::Finished)
    );
    let job = l.r.jobs.list()[0].id.clone();
    assert_eq!(l.r.jobs.get(&job).unwrap().state, JobState::Running);
    // the screen's Stop: nothing of the screen's goes on
    let screen = ScreenBackups::new(ScreenBackupsDeps {
        jobs: l.r.jobs.clone(),
        backups: l.r.r.backups.clone(),
        lane: l.r.r.lane.clone(),
        session: l.r.r.session.clone(),
        profiles: l.r.r.service.clone(),
        saved: l.r.saved.clone(),
        tell: Arc::new(|_: Option<&ScreenBackupView>| {}),
    });
    screen.stop_backup().await;
    assert_eq!(l.r.jobs.get(&job).unwrap().state, JobState::Running);
    let view = l.view().unwrap();
    assert_eq!((view.state, view.index), (ListState::Running, 0));
    // the list's
    let stopped = l.lists.stop();
    let_in.send_replace(true);
    tokio::time::timeout(Duration::from_secs(20), stopped)
        .await
        .expect("the list stopped");
    assert_eq!(l.r.ended(&job).await.state, JobState::Cancelled);
    let view = l.view().unwrap();
    assert_eq!(
        (view.state, view.index, view.rows),
        (
            ListState::Stopped,
            0,
            vec![
                row("sample.user", ListRowState::Waiting),
                row("other.user", ListRowState::Waiting)
            ]
        )
    );
    assert!(
        !l.r.r
            .dl(&["Instagram", "sample.user", "Highlights", "s1.jpg"])
            .exists()
    );
    assert_eq!(l.r.jobs.list().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shows_a_list_kept_from_before_a_restart_as_stopped_runs_it_on_when_continued_and_forgets_it_with_its_file_on_close()
 {
    let stored = json!({
        "name": "friends.txt",
        "rows": [
            { "username": "sample.user", "state": "done", "files": 3, "fetched": 3 },
            { "username": "other.user", "state": "running" },
        ],
        "index": 1,
        "state": "running",
        "progress": { "done": 1, "total": 2 },
        "options": POSTS_ONLY,
        "wait": { "min": 0, "max": 0 },
    });
    let l = list_rig(profiles(vec![sample(), other()]), Some(&stored.to_string())).await;
    l.r.sign_in();
    assert_eq!(
        l.view(),
        Some(ProfileListView {
            name: "friends.txt".into(),
            rows: vec![
                done_row("sample.user", 3, 3),
                row("other.user", ListRowState::Waiting)
            ],
            index: 1,
            state: ListState::Stopped,
            next_at: None,
            message: None,
            options: POSTS_ONLY,
            wait: ListWait { min: 0, max: 0 },
            progress: None,
        })
    );
    // nothing runs by itself
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(l.r.jobs.list().is_empty());
    assert_eq!(l.lists.close(), Ok(()));
    assert_eq!(l.view(), None);
    assert_eq!(l.told(), [None]);
    assert!(!list_file(&l.r).exists());

    assert_eq!(
        l.lists.begin(list(&["other.user"], POSTS_ONLY), true),
        Ok(())
    );
    let view = l.list_ends().await;
    assert_eq!(
        (view.state, view.rows),
        (ListState::Finished, vec![done_row("other.user", 2, 2)])
    );
    assert_eq!(
        l.lists.continue_list(None),
        Err("The list has finished.".to_string())
    );
    assert_eq!(l.lists.close(), Ok(()));
    // the deletion holds: no write still pending brings the file back
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!list_file(&l.r).exists());
    assert_eq!(l.told().last().unwrap(), &None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn counts_a_profile_whose_backup_couldnt_save_some_posts_as_backed_up_saying_so() {
    let l = list_rig(profiles(vec![sample(), other()]), None).await;
    *l.r.r.cdn.fails_ending.lock().unwrap() = Some("/2.jpg".into());
    l.r.sign_in();
    assert_eq!(
        l.lists
            .begin(list(&["sample.user", "other.user"], POSTS_ONLY), true),
        Ok(())
    );
    let view = l.list_ends().await;
    assert_eq!(
        (view.state, view.rows),
        (
            ListState::Finished,
            vec![
                ProfileListRow {
                    note: Some(
                        "1 post couldn't be saved; it's tried again on the next run.".into()
                    ),
                    ..done_row("sample.user", 2, 2)
                },
                done_row("other.user", 2, 2),
            ]
        )
    );
    assert_eq!(l.notes(), [FINISHED_NOTE]);
    // the profile's own job ends as a single backup's does
    assert_eq!(
        l.jobs(),
        jobs(&[
            ("https://www.instagram.com/other.user/", JobState::Done),
            ("https://www.instagram.com/sample.user/", JobState::Failed),
        ])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doesnt_continue_a_list_of_tagged_posts_alone_without_a_session() {
    let stored = json!({
        "name": "friends.txt",
        "rows": [{ "username": "sample.user", "state": "waiting" }],
        "index": 0,
        "state": "stopped",
        "options": ProfileSaveOptions { tagged: true, ..NOTHING },
        "wait": { "min": 0, "max": 0 },
    });
    let l = list_rig(profiles(vec![sample()]), Some(&stored.to_string())).await;
    let signed_in = || l.r.r.session.read().unwrap().signed_in();
    let problem = |list: &ProfileListView| continue_problem(list, signed_in());
    assert_eq!(
        l.lists.continue_list(Some(&problem)),
        Err("Pick at least one of posts, highlights and tagged posts.".to_string())
    );
    assert_eq!(l.view().unwrap().state, ListState::Stopped);
    assert!(l.r.jobs.list().is_empty());
    // signed in, it goes on
    l.r.sign_in();
    assert_eq!(l.lists.continue_list(Some(&problem)), Ok(()));
    let view = l.list_ends().await;
    assert_eq!(
        (view.state, view.rows[0].state),
        (ListState::Finished, ListRowState::Done)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_with_no_list_when_its_file_is_broken_or_doesnt_hold_a_list() {
    let not_a_list =
        json!({ "name": "friends.txt", "rows": "sample.user", "index": 0, "state": "stopped" })
            .to_string();
    for text in ["{ not json", not_a_list.as_str(), "null"] {
        let l = list_rig(profiles(vec![sample()]), Some(text)).await;
        assert_eq!(l.view(), None, "{text}");
        assert_eq!(
            l.lists.continue_list(None),
            Err("There is no list.".to_string())
        );
        // only a file that isn't JSON is kept aside, as any store's
        let bak = l.r.r.user_data.join(format!("{LIST_FILE}.bak"));
        assert_eq!(bak.exists(), text == "{ not json", "{text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_the_list_first_when_the_app_quits_the_profile_it_was_at_runs_again_on_continue() {
    let l = list_rig(profiles(vec![sample(), other()]), None).await;
    let _held = l.r.r.cdn.hold();
    l.r.sign_in();
    // a backup of another job runs; the list's first profile waits its turn
    let first = l.r.jobs.create(JobRequest {
        options: Some(turbodl_core::instagram::options::save_job_options(
            &POSTS_ONLY,
        )),
        ..JobRequest::url("https://www.instagram.com/sample.user/")
    });
    until(|| l.r.r.backups.is_running()).await;
    assert_eq!(
        l.lists
            .begin(list(&["other.user", "sample.user"], POSTS_ONLY), true),
        Ok(())
    );
    until(|| l.r.jobs.list().len() == 2).await;
    let view = l.view().unwrap();
    assert_eq!(
        (
            view.state,
            view.index,
            view.rows[0].state,
            view.rows[1].state
        ),
        (
            ListState::Running,
            0,
            ListRowState::Running,
            ListRowState::Waiting
        )
    );
    // the app quits: the list stops (a while at most), then its file is written
    tokio::time::timeout(Duration::from_secs(3), l.lists.stop())
        .await
        .expect("the list stopped");
    l.file.flush().unwrap();
    let stored = l.stored().unwrap();
    assert_eq!(
        (&stored["state"], &stored["index"], &stored["rows"]),
        (
            &json!("stopped"),
            &json!(0),
            &json!([
                { "username": "other.user", "state": "waiting" },
                { "username": "sample.user", "state": "waiting" },
            ])
        )
    );
    // no backup of the list's started while the app quit
    assert!(!l.r.r.fake.opened().contains(&"other.user".to_string()));
    assert_eq!(l.r.jobs.get(&first.id).unwrap().state, JobState::Running);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_the_time_from_the_apps_clock() {
    // saved with a time to go on at far ahead: brought back to 15 minutes from the app's now
    let stored = json!({
        "name": "friends.txt",
        "rows": [{ "username": "sample.user", "state": "waiting" }],
        "index": 0,
        "state": "waiting",
        "nextAt": 9_000_000_000_000_i64,
        "options": POSTS_ONLY,
        "wait": { "min": 0, "max": 0 },
    });
    let now: JobClock = Arc::new(|| 1_000_000);
    let l = list_rig_at(
        profiles(vec![sample()]),
        Some(&stored.to_string()),
        Some(now),
    )
    .await;
    let view = l.view().unwrap();
    assert_eq!(
        (view.state, view.next_at),
        (ListState::Stopped, Some(1_000_000 + 15 * 60_000))
    );
}
