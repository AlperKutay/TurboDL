//! The scheduler inside `AppCore` (`controller.ts`): a cycle started by the clock runs the
//! "Download later" downloads, and once they are done the after-all action counts down and runs
//! through the injected power runner (a recorder here: nothing ever sleeps or shuts the machine
//! down), or asks the app to quit. Also the countdown in the snapshot and its events,
//! `cancel_countdown`, settings changes turning the scheduler on and off, and the quit stopping
//! a running countdown.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, TimeZone};
use serde_json::{Value, json};
use turbodl_app::core::{AppCore, AppPaths, CoreEvent, Events, NoOpener, StartOptions};
use turbodl_app::pending::DownloadDecision;
use turbodl_app::power::{PowerAction, RecordingPowerRunner};
use turbodl_core::manager::Mode;
use turbodl_core::model::{AfterAllAction, CountdownState, DownloadStatus};
use turbodl_testkit::{FileSpec, TestServer};

fn at(h: u32, m: u32, s: u32) -> DateTime<Local> {
    Local.with_ymd_and_hms(2026, 10, 12, h, m, s).unwrap()
}

struct Fixture {
    root: tempfile::TempDir,
    core: Arc<AppCore>,
    events: Events,
    power: Arc<RecordingPowerRunner>,
    now: Arc<Mutex<DateTime<Local>>>,
    server: TestServer,
}

/// A core whose scheduler reads `now` (01:59 to begin with), checks it every 30 ms and counts
/// down `countdown` seconds; settings.json holds `scheduler`.
async fn start(scheduler: Value, countdown: u32) -> Fixture {
    start_every(scheduler, countdown, Duration::from_millis(30)).await
}

/// [`start`] with the scheduler checking its clock every `interval`.
async fn start_every(scheduler: Value, countdown: u32, interval: Duration) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("user");
    std::fs::create_dir_all(&data).unwrap();
    let settings = json!({
        "baseDir": root.path().join("dl").to_string_lossy(),
        "scheduler": scheduler,
    });
    std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
    let now = Arc::new(Mutex::new(at(1, 59, 0)));
    let power = Arc::new(RecordingPowerRunner::default());
    let core = AppCore::start(
        AppPaths {
            data_dir: data,
            downloads_dir: root.path().join("Downloads"),
        },
        StartOptions {
            port: Some(0),
            save_debounce: Duration::from_millis(50),
            opener: Arc::new(NoOpener),
            power: power.clone(),
            scheduler_clock: Some({
                let now = now.clone();
                Arc::new(move || *now.lock().unwrap())
            }),
            scheduler_interval: interval,
            countdown_seconds: Some(countdown),
            ..StartOptions::default()
        },
    )
    .await
    .unwrap();
    let events = core.subscribe();
    let server = TestServer::start().await;
    server.set_file(
        "/files/a.zip",
        FileSpec {
            content_type: Some("application/zip".into()),
            ..FileSpec::new(vec![7u8; 2000])
        },
    );
    Fixture {
        root,
        core,
        events,
        power,
        now,
        server,
    }
}

impl Fixture {
    /// Adds a.zip with "Download later"; its id.
    async fn add_later(&mut self) -> String {
        self.core
            .add_url(self.server.url("/files/a.zip"))
            .await
            .unwrap();
        let pending = self
            .event(|e| match e {
                CoreEvent::PendingOpened(id) => Some(id),
                _ => None,
            })
            .await;
        let item = self.core.get_pending(&pending).unwrap().item;
        self.core
            .confirm_download(
                &pending,
                DownloadDecision {
                    filename: item.filename,
                    dir: item.dir,
                    mode: Mode::Later,
                },
            )
            .unwrap();
        let id = self.core.snapshot().downloads[0].record.id.clone();
        assert_eq!(self.status(&id), Some(DownloadStatus::Scheduled));
        id
    }

    fn set_clock(&self, now: DateTime<Local>) {
        *self.now.lock().unwrap() = now;
    }

    fn status(&self, id: &str) -> Option<DownloadStatus> {
        self.core
            .snapshot()
            .downloads
            .into_iter()
            .find(|d| d.record.id == id)
            .map(|d| d.record.status)
    }

    /// The next event `pick` accepts, within 10 s.
    async fn event<T>(&mut self, mut pick: impl FnMut(CoreEvent) -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(event)) => {
                    if let Some(found) = pick(event) {
                        return found;
                    }
                }
                Ok(None) => panic!("events ended"),
                Err(_) => panic!("no matching event within 10 s"),
            }
        }
    }

    async fn countdown(&mut self) -> Option<CountdownState> {
        self.event(|e| match e {
            CoreEvent::Countdown(state) => Some(state),
            _ => None,
        })
        .await
    }

    /// Runs a cycle: a.zip is added for later, the clock passes 02:00 and the download finishes.
    async fn run_cycle(&mut self) -> String {
        let id = self.add_later().await;
        self.set_clock(at(2, 0, 30));
        wait_until(|| self.status(&id) == Some(DownloadStatus::Completed)).await;
        id
    }
}

async fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "not within 10 s");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn enabled(after_all: &str) -> Value {
    json!({ "enabled": true, "startTime": "02:00", "stopTime": null, "afterAll": after_all })
}

#[tokio::test(flavor = "multi_thread")]
async fn after_all_sleep_counts_down_then_runs_the_power_action() {
    let mut f = start(enabled("sleep"), 2).await;
    assert_eq!(f.core.snapshot().countdown, None);
    f.run_cycle().await;
    let first = CountdownState {
        action: AfterAllAction::Sleep,
        seconds_left: 2,
    };
    assert_eq!(f.countdown().await, Some(first));
    assert_eq!(f.core.snapshot().countdown, Some(first));
    assert!(
        f.power.actions().is_empty(),
        "not before the countdown ends"
    );
    assert_eq!(
        f.countdown().await,
        Some(CountdownState {
            seconds_left: 1,
            ..first
        })
    );
    assert_eq!(f.countdown().await, None);
    wait_until(|| !f.power.actions().is_empty()).await;
    assert_eq!(f.power.actions(), vec![PowerAction::Sleep]);
    assert_eq!(f.core.snapshot().countdown, None);
    assert!(!f.core.quit_requested(), "sleep is not a quit");
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn after_all_quit_asks_the_app_to_quit_and_runs_no_power_action() {
    let mut f = start(enabled("quit"), 1).await;
    let quit = f.core.quit_request();
    let id = f.run_cycle().await;
    assert_eq!(
        f.countdown().await,
        Some(CountdownState {
            action: AfterAllAction::Quit,
            seconds_left: 1,
        })
    );
    tokio::time::timeout(Duration::from_secs(10), quit)
        .await
        .expect("no quit request");
    assert!(f.core.quit_requested());
    assert!(f.power.actions().is_empty());
    // the app's quit path: state.json written, the download in it as completed
    f.core.shutdown().await.unwrap();
    let state = std::fs::read_to_string(f.root.path().join("user/state.json")).unwrap();
    let state: Value = serde_json::from_str(&state).unwrap();
    let saved = state["downloads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == id.as_str())
        .unwrap();
    assert_eq!(saved["status"], "completed");
}

impl Fixture {
    /// Waits for `Countdown(None)`, past any step before it.
    async fn countdown_ended(&mut self) {
        self.event(|e| matches!(e, CoreEvent::Countdown(None)).then_some(()))
            .await;
    }

    /// No countdown step comes for 1.2 s (a running one would tick every second).
    async fn no_more_countdown(&mut self) {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let steps: Vec<CoreEvent> = std::iter::from_fn(|| self.events.try_recv())
            .filter(|e| matches!(e, CoreEvent::Countdown(Some(_))))
            .collect();
        assert!(steps.is_empty(), "{steps:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_countdown_stops_it_and_nothing_runs() {
    let mut f = start(enabled("shutdown"), 60).await;
    f.run_cycle().await;
    assert!(f.countdown().await.is_some());
    f.core.cancel_countdown();
    f.countdown_ended().await;
    assert_eq!(f.core.snapshot().countdown, None);
    f.no_more_countdown().await;
    assert!(f.power.actions().is_empty());
    assert!(!f.core.quit_requested());
    f.core.shutdown().await.unwrap();
}

/// A download the user starts during the countdown is not cut off by the after-all action.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_started_during_the_countdown_finishes_before_the_power_action() {
    let mut f = start(enabled("shutdown"), 2).await;
    f.run_cycle().await;
    assert!(f.countdown().await.is_some());
    // about 4 s long: past the end of the countdown that is running
    f.server.set_file(
        "/files/slow.zip",
        FileSpec {
            ranges: false,
            throttle_bytes_per_sec: Some(25_000),
            ..FileSpec::new(vec![7u8; 100_000])
        },
    );
    f.core
        .add_url(f.server.url("/files/slow.zip"))
        .await
        .unwrap();
    let pending = f
        .event(|e| match e {
            CoreEvent::PendingOpened(id) => Some(id),
            _ => None,
        })
        .await;
    let item = f.core.get_pending(&pending).unwrap().item;
    f.core
        .confirm_download(
            &pending,
            DownloadDecision {
                filename: item.filename,
                dir: item.dir,
                mode: Mode::Now,
            },
        )
        .unwrap();
    let id = f
        .core
        .snapshot()
        .downloads
        .into_iter()
        .find(|d| d.record.filename == "slow.zip")
        .unwrap()
        .record
        .id;
    f.countdown_ended().await;
    assert!(f.power.actions().is_empty(), "called off, not run");
    wait_until(|| f.status(&id) == Some(DownloadStatus::Completed)).await;
    assert!(f.power.actions().is_empty());
    // then the whole countdown again
    assert_eq!(f.countdown().await.map(|c| c.seconds_left), Some(2));
    wait_until(|| !f.power.actions().is_empty()).await;
    assert_eq!(f.power.actions(), vec![PowerAction::Shutdown]);
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_stops_a_running_countdown() {
    let mut f = start(enabled("shutdown"), 60).await;
    f.run_cycle().await;
    assert!(f.countdown().await.is_some());
    f.core.shutdown().await.unwrap();
    f.countdown_ended().await;
    assert_eq!(f.core.snapshot().countdown, None);
    f.no_more_countdown().await;
    assert!(f.power.actions().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn after_all_none_has_no_countdown() {
    let mut f = start(enabled("none"), 1).await;
    f.run_cycle().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let countdowns: Vec<CoreEvent> = std::iter::from_fn(|| f.events.try_recv())
        .filter(|e| matches!(e, CoreEvent::Countdown(_)))
        .collect();
    assert!(countdowns.is_empty(), "{countdowns:?}");
    assert_eq!(f.core.snapshot().countdown, None);
    f.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_the_scheduler_on_in_settings_starts_it() {
    let mut f = start(
        json!({ "enabled": false, "startTime": "02:00", "afterAll": "sleep" }),
        1,
    )
    .await;
    let id = f.add_later().await;
    // off: the start time passes and nothing starts
    f.set_clock(at(2, 0, 30));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(f.status(&id), Some(DownloadStatus::Scheduled));

    f.core
        .update_settings(json!({ "scheduler": { "enabled": true, "startTime": "02:05" } }))
        .await;
    f.set_clock(at(2, 5, 10));
    wait_until(|| f.status(&id) == Some(DownloadStatus::Completed)).await;
    assert!(f.countdown().await.is_some());
    f.core.cancel_countdown();

    // off again: the next day's start time passes and the new scheduled download waits
    f.core
        .update_settings(json!({ "scheduler": { "enabled": false } }))
        .await;
    let second = f.add_later_again().await;
    f.set_clock(at(2, 5, 0) + chrono::Duration::days(1));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(f.status(&second), Some(DownloadStatus::Scheduled));
    f.core.shutdown().await.unwrap();
}

impl Fixture {
    /// A second "Download later" of the same file (the first is completed, so not a known link).
    async fn add_later_again(&mut self) -> String {
        let before: Vec<String> = self
            .core
            .snapshot()
            .downloads
            .into_iter()
            .map(|d| d.record.id)
            .collect();
        self.core
            .add_url(self.server.url("/files/a.zip"))
            .await
            .unwrap();
        let pending = self
            .event(|e| match e {
                CoreEvent::PendingOpened(id) => Some(id),
                _ => None,
            })
            .await;
        let item = self.core.get_pending(&pending).unwrap().item;
        self.core
            .confirm_download(
                &pending,
                DownloadDecision {
                    filename: "b.zip".into(),
                    dir: item.dir,
                    mode: Mode::Later,
                },
            )
            .unwrap();
        self.core
            .snapshot()
            .downloads
            .into_iter()
            .map(|d| d.record.id)
            .find(|id| !before.contains(id))
            .unwrap()
    }
}

/// TS reads the scheduler settings live and never restarts the scheduler: saving them while the
/// countdown runs leaves it running.
#[tokio::test(flavor = "multi_thread")]
async fn saving_scheduler_settings_leaves_a_running_countdown() {
    let mut f = start(enabled("shutdown"), 60).await;
    f.run_cycle().await;
    assert!(f.countdown().await.is_some());
    f.core
        .update_settings(json!({ "scheduler": { "startTime": "03:00", "stopTime": "06:00" } }))
        .await;
    // it goes on counting
    let next = f
        .event(|e| match e {
            CoreEvent::Countdown(state) => Some(state),
            _ => None,
        })
        .await;
    assert!(
        next.is_some_and(|s| s.seconds_left < 60),
        "cancelled: {next:?}"
    );
    assert!(f.core.snapshot().countdown.is_some());
    f.core.shutdown().await.unwrap();
    assert!(f.power.actions().is_empty());
}

/// A start time that passed just before a save is still seen at the next tick (the save doesn't
/// move the scheduler's last check to now).
#[tokio::test(flavor = "multi_thread")]
async fn a_start_time_just_before_a_save_still_fires() {
    let mut f = start_every(enabled("none"), 1, Duration::from_millis(600)).await;
    let id = f.add_later().await;
    f.set_clock(at(1, 59, 58));
    // a tick at 01:59:58
    tokio::time::sleep(Duration::from_millis(700)).await;
    f.set_clock(at(2, 0, 1));
    f.core
        .update_settings(json!({ "scheduler": { "afterAll": "quit" } }))
        .await;
    wait_until(|| f.status(&id) != Some(DownloadStatus::Scheduled)).await;
    f.core.shutdown().await.unwrap();
}
