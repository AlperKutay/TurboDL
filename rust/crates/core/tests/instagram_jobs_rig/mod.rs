//! The app around Instagram's jobs (TS `test/fixtures/instagram-app.ts` and the controller's wiring of
//! `runInstagramJob`): the profiles rig's pages, pace, read slot and backup slot, plus the Saved service over a fake
//! Instagram (TS `savedGet`), a download manager whose downloads are real HTTP ones from a local server, and the jobs.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::{EngineError, Headers, HttpClient};
use turbodl_core::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use turbodl_core::instagram::links::parse_instagram_link;
use turbodl_core::instagram::media::{InstagramItem, InstagramMediaKind};
use turbodl_core::instagram::pacer::PaceClock;
use turbodl_core::instagram::profile_pages::ProfilePages;
use turbodl_core::instagram::saved::SavedCollection;
use turbodl_core::instagram::saved_client::{HttpAnswer, HttpGet};
use turbodl_core::instagram::saved_service::{CollectionsSource, SavedService, SavedServiceDeps};
use turbodl_core::jobs::instagram_job::{InstagramJobDeps, run_instagram_job};
use turbodl_core::jobs::job_record::{JobOutcome, JobRecord};
use turbodl_core::jobs::model::{Job, JobEvent, JobReason, JobRequest};
use turbodl_core::jobs::registry::{Jobs, JobsOptions};
use turbodl_core::manager::{DownloadManager, ManagerOptions};
use turbodl_core::model::{BrowserCookie, StateFile};
use turbodl_core::settings::Settings;
use turbodl_core::store::JsonStore;
use turbodl_testkit::{FileSpec, TestServer};

use crate::instagram_profiles_rig::{Fake, Rig, Site, rig};

pub const AGENT: &str = "TestAgent/1";

/// Instagram's REST answers for Saved: the account is sample.user, every feed answers `posts` on one page; the
/// account's name answers `username_status` (TS `savedGet`).
pub struct FakeInstagram {
    pub posts: Mutex<Vec<Value>>,
    pub username_status: AtomicU16,
    /// every feed asked for
    pub feeds: Mutex<Vec<String>>,
}

#[async_trait]
impl HttpGet for FakeInstagram {
    async fn get(
        &self,
        url: &str,
        _headers: &Headers,
        _cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        if url.ends_with("/web_form_data/") {
            let body = json!({ "form_data": { "username": "sample.user" }, "status": "ok" });
            return Ok(HttpAnswer {
                status: self.username_status.load(Ordering::SeqCst),
                body: body.to_string(),
            });
        }
        if url.contains("/feed/") {
            self.feeds.lock().unwrap().push(url.to_string());
        }
        let items: Vec<Value> = self
            .posts
            .lock()
            .unwrap()
            .iter()
            .map(|m| json!({ "media": m }))
            .collect();
        let body = json!({ "items": items, "more_available": false, "status": "ok" });
        Ok(HttpAnswer {
            status: 200,
            body: body.to_string(),
        })
    }
}

/// The saved page's collections: what it is told (`Err`: the page couldn't be opened).
pub struct FakeCollections(pub Mutex<Result<Option<Vec<SavedCollection>>, String>>);

#[async_trait]
impl CollectionsSource for FakeCollections {
    async fn collections(
        &self,
        _username: &str,
        _cookies: Vec<BrowserCookie>,
    ) -> Result<Option<Vec<SavedCollection>>, String> {
        self.0.lock().unwrap().clone()
    }
}

/// A saved post of one picture, `https://cdn.example/<pk>.jpg` (TS `media`).
pub fn media(pk: &str) -> Value {
    json!({
        "pk": pk,
        "code": format!("C{pk}"),
        "image_versions2": { "candidates": [{ "url": format!("https://cdn.example/{pk}.jpg"), "width": 640, "height": 640 }] },
    })
}

pub fn collection(id: &str, name: &str, count: i64, is_all: bool) -> SavedCollection {
    SavedCollection {
        id: id.into(),
        name: name.into(),
        count: Some(count),
        cover: None,
        is_all,
    }
}

/// All, Trips and Food (TS `COLLECTIONS`).
pub fn collections() -> Vec<SavedCollection> {
    vec![
        collection("100", "All posts", 40, true),
        collection("102", "Trips", 2, false),
        collection("103", "Food", 12, false),
    ]
}

pub struct JobsRig {
    pub r: Rig,
    pub jobs: Jobs,
    pub deps: InstagramJobDeps,
    pub saved: SavedService,
    pub instagram: Arc<FakeInstagram>,
    pub collections: Arc<FakeCollections>,
    pub manager: Arc<DownloadManager>,
    pub server: TestServer,
    /// every link page a job loaded, timed
    pub reads: Arc<Reads>,
}

/// The link pages jobs load, on the rig's clock: when each started and ended, and the most loading at once.
#[derive(Default)]
pub struct Reads {
    /// ms each load takes
    pub takes: AtomicU64,
    times: Mutex<Vec<(u64, u64)>>,
    loading: AtomicUsize,
    pub most: AtomicUsize,
}

impl Reads {
    fn start(&self, now: u64) -> usize {
        let loading = self.loading.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(loading, Ordering::SeqCst);
        let mut times = self.times.lock().unwrap();
        times.push((now, now));
        times.len() - 1
    }

    fn end(&self, at: usize, now: u64) {
        self.loading.fetch_sub(1, Ordering::SeqCst);
        self.times.lock().unwrap()[at].1 = now;
    }

    /// (start, end) of each load, in the order they started.
    pub fn times(&self) -> Vec<(u64, u64)> {
        self.times.lock().unwrap().clone()
    }
}

/// The jobs over `site`, signed out; a local server serves `/ig/a.jpg`, `b` and `c` (300 bytes each).
pub async fn jobs_rig(site: Site) -> JobsRig {
    let r = rig(site);
    let server = TestServer::start().await;
    for id in ["a", "b", "c"] {
        server.set_file(
            &format!("/ig/{id}.jpg"),
            FileSpec {
                content_type: Some("image/jpeg".into()),
                ..FileSpec::new(vec![1u8; 300])
            },
        );
    }
    let settings = {
        let downloads = r.downloads.clone();
        let by_account = r.by_account.clone();
        Arc::new(move || Settings {
            instagram_by_account: by_account.load(Ordering::SeqCst),
            base_dir: downloads.to_string_lossy().into_owned(),
            ..Settings::defaults(&downloads)
        })
    };
    let manager = {
        let store = Arc::new(JsonStore::<StateFile>::new(
            r.user_data.join("state.json"),
            Duration::from_millis(20),
        ));
        let settings = settings.clone();
        let mut opts = ManagerOptions::new(
            store,
            Arc::new(move || settings()),
            Arc::new(|record| {
                let opts = HttpTaskOptions {
                    retry_base: Duration::from_millis(10),
                    idle_timeout: Duration::from_secs(5),
                    ..HttpTaskOptions::new(Arc::new(|| 2))
                };
                Arc::new(HttpDownloadTask::new(record, opts, HttpClient::new()))
                    as Arc<dyn TaskHandle>
            }),
        );
        opts.tick = Duration::from_millis(20);
        let manager = DownloadManager::new(opts);
        manager.init().unwrap();
        Arc::new(manager)
    };
    let instagram = Arc::new(FakeInstagram {
        posts: Mutex::new(vec![media("1"), media("2")]),
        username_status: AtomicU16::new(200),
        feeds: Mutex::default(),
    });
    let collections = Arc::new(FakeCollections(Mutex::new(Ok(Some(collections())))));
    let saved = SavedService::new(SavedServiceDeps {
        session: r.session.clone(),
        writer: Default::default(),
        agent: AGENT.into(),
        get: Box::new(SharedGet(instagram.clone())),
        collections: collections.clone(),
        sign_out: Arc::new(|| async {}.boxed()),
        user_data_dir: r.user_data.clone(),
        base_dir: Arc::new({
            let downloads = r.downloads.clone();
            move || downloads.clone()
        }),
        pacer: r.pacer.clone(),
        backups: r.backups.clone(),
    });
    let fake: Fake = r.fake.clone();
    let session = r.session.clone();
    let reads = Arc::new(Reads::default());
    let deps = InstagramJobDeps {
        session: r.session.clone(),
        find: Arc::new({
            let (reads, clock) = (reads.clone(), r.clock.clone());
            move |link, cancel| {
                let (fake, reads, clock) = (fake.clone(), reads.clone(), clock.clone());
                let cookies = session.read().unwrap().cookies();
                async move {
                    // each page's load, timed on the rig's clock: another could start meanwhile, were the reads
                    // not one at a time
                    let at = reads.start(clock.now());
                    tokio::task::yield_now().await;
                    let takes = reads.takes.load(Ordering::SeqCst);
                    if takes > 0 {
                        clock.wait(takes, None).await;
                    }
                    reads.end(at, clock.now());
                    fake.find(&link, cookies, Some(&cancel)).await
                }
                .boxed()
            }
        }),
        profiles: r.service.clone(),
        saved: saved.clone(),
        backups: r.backups.clone(),
        pacer: r.pacer.clone(),
        lane: r.lane.clone(),
        manager: manager.clone(),
        settings,
        agent: AGENT.into(),
    };
    let jobs = {
        let deps = deps.clone();
        Jobs::new(JobsOptions::new(Arc::new(move |job: JobRecord| {
            let deps = deps.clone();
            async move {
                match parse_instagram_link(&job.request().url) {
                    Some(link) => run_instagram_job(job, link, deps).await,
                    None => job.end(JobOutcome::failed(JobReason::Unsupported, "Not Instagram.")),
                }
            }
            .boxed()
        })))
    };
    JobsRig {
        r,
        jobs,
        deps,
        saved,
        instagram,
        collections,
        manager,
        server,
        reads,
    }
}

/// The fake Instagram, shared with the test.
struct SharedGet(Arc<FakeInstagram>);

#[async_trait]
impl HttpGet for SharedGet {
    async fn get(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        self.0.get(url, headers, cancel).await
    }
}

impl JobsRig {
    /// Runs a job to its end.
    pub async fn run(&self, request: JobRequest) -> Job {
        let id = self.jobs.create(request).id;
        self.ended(&id).await
    }

    pub async fn run_url(&self, url: &str) -> Job {
        self.run(JobRequest::url(url)).await
    }

    /// The job once it has ended (or a panic after 20 s).
    pub async fn ended(&self, id: &str) -> Job {
        tokio::time::timeout(Duration::from_secs(20), self.jobs.ended(id).unwrap())
            .await
            .unwrap_or_else(|_| panic!("the job didn't end: {:?}", self.jobs.get(id)))
    }

    /// Every event of the job, from before its runner started.
    pub fn create_followed(&self, request: JobRequest) -> (String, Arc<Mutex<Vec<JobEvent>>>) {
        let events: Arc<Mutex<Vec<JobEvent>>> = Arc::default();
        let (job, unsubscribe) = self.jobs.create_followed(request, {
            let events = events.clone();
            move |e: &JobEvent| events.lock().unwrap().push(e.clone())
        });
        drop(unsubscribe);
        (job.id, events)
    }

    pub fn sign_in(&self) {
        self.r.sign_in();
    }

    /// A downloads path under `Instagram`, as the job lists it.
    pub fn dl(&self, parts: &[&str]) -> String {
        let mut path: PathBuf = self.r.downloads.join("Instagram");
        for part in parts {
            path = path.join(part);
        }
        path.to_string_lossy().into_owned()
    }

    /// A picture on the local server, `/ig/<id>.jpg`, its media id `id`.
    pub fn item(&self, id: &str, owner: &str) -> InstagramItem {
        InstagramItem {
            kind: InstagramMediaKind::Image,
            url: self.server.url(&format!("/ig/{id}.jpg")),
            width: None,
            height: None,
            duration: None,
            thumbnail: None,
            media_id: Some(id.into()),
            shared: None,
            owner: Some(owner.into()),
        }
    }

    /// The kinds of the backups the screens were told of, each once, in order.
    pub fn kinds_seen(&self) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        for view in self.r.views.lock().unwrap().iter() {
            let kind = serde_json::to_value(view.kind)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string();
            if !seen.contains(&kind) {
                seen.push(kind);
            }
        }
        seen
    }

    /// The headers the manager keeps for its first download.
    pub fn first_download_headers(&self) -> BTreeMap<String, String> {
        let id = self.manager.list()[0].record.id.clone();
        self.manager.get(&id).unwrap().headers
    }
}

pub fn sorted(mut list: Vec<String>) -> Vec<String> {
    list.sort();
    list
}

/// Waits for `check` to hold, a bounded while.
pub async fn until(check: impl Fn() -> bool) {
    for _ in 0..1000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(check(), "timed out");
}
