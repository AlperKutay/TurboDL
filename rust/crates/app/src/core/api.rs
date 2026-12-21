//! `AppCore`'s half of the local jobs API (TS `controller.ts`: `runJob`, `apiHandlers`, `instagramApiAccount`, and
//! the `api.json` write of `startBridge`). The bridge's `BridgeAdapter` serves the routes through these.
//!
//! # Jobs
//!
//! One registry runs every job: the API's, a profile list's and the screens' profile backups. Its runner is
//! [`run_job`], TS `runJob`: Instagram's links as Instagram jobs, Instagram's other pages refused, anything else as a
//! web job (a file, a page's video, a stream), at most [`WEB_JOB_SLOTS`] of them probing or asking yt-dlp at once. A
//! post list (`postsOnly`) of a link that isn't Instagram's is refused before anything is fetched: the web job would
//! download it. The API's jobs get no follower of the app's own: a post list waits for a client to follow it.
//!
//! Jobs are created on the bridge's connection tasks (runtime tasks), never under a lock of the app's.
//!
//! # Instagram
//!
//! Login is the app's sign-in window, then the account as the app shows it; logout is the app's own sign-out (the
//! profile pages opened with the session are let go). Info names the account only as far as the app already knows
//! it: nothing is asked of Instagram for it. A profile read goes through a page of its own, never the Profiles
//! screen's.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;
use turbodl_core::api::{
    API_VERSION, ApiFileWrite, ApiInfo, InstagramLoginResult, ParsedListRequest, api_features,
    write_api_file,
};
use turbodl_core::consts::APP_ID;
use turbodl_core::engine::http::{EngineError, Headers, HttpClient};
use turbodl_core::engine::probe::probe_cancellable;
use turbodl_core::instagram::links::parse_instagram_link;
use turbodl_core::instagram::profile_info::ProfileInfo;
use turbodl_core::instagram::profile_list::ProfileListView;
use turbodl_core::jobs::gate::Gate;
use turbodl_core::jobs::instagram_job::{InstagramJobDeps, run_instagram_job};
use turbodl_core::jobs::job_record::{JobListener, JobOutcome, JobRecord, Unsubscribe};
use turbodl_core::jobs::model::{Job, JobReason, JobRequest};
use turbodl_core::jobs::posts_job::POSTS_UNSUPPORTED;
use turbodl_core::jobs::registry::{Jobs, JobsOptions};
use turbodl_core::jobs::web_job::{WebJobDeps, run_web_job};
use turbodl_core::manager::DownloadManager;
use turbodl_core::media::resolve::stream_options;
use turbodl_core::media::tools::ToolManager;
use turbodl_core::media::ytdlp_process::{MediaInfoOptions, YtdlpCommand, fetch_media_info};

use super::instagram::read;
use super::{AppCore, PROBE_TIMEOUT, QUITTING, lock};
use crate::controller::{category_dir, is_instagram_page};
use crate::settings_io::SharedSettings;

/// File, page and stream jobs probing or asking yt-dlp at once, at most (TS `WEB_JOB_SLOTS`).
pub(crate) const WEB_JOB_SLOTS: usize = 3;
/// TS `runJob`: what a job of an Instagram page TurboDL doesn't read answers.
const NOT_INSTAGRAM: &str =
    "TurboDL opens Instagram posts, reels, stories, highlights, profiles and Saved.";

/// TS `runJob`: does one job, by its link.
/// A job asked for while the app quits or once it is gone: ended `failed`/`error` "TurboDL is quitting." at once,
/// kept nowhere. The client gets it with 201, but a later `GET /v1/jobs/<id>` answers 404.
pub(crate) fn quitting_job(request: JobRequest) -> Job {
    let jobs = Jobs::new(JobsOptions::new(Arc::new(|job: JobRecord| {
        async move { job.end(JobOutcome::failed(JobReason::Error, QUITTING)) }.boxed()
    })));
    jobs.create(request)
}

pub(crate) async fn run_job(job: JobRecord, instagram: InstagramJobDeps, web: WebJobDeps) {
    let url = job.request().url.clone();
    let link = parse_instagram_link(&url);
    let posts_only = job
        .request()
        .options
        .as_ref()
        .is_some_and(|o| o.posts_only == Some(true));
    // a post list never reaches the web job, which would download the link
    if link.is_none() && posts_only {
        return job.end(JobOutcome::failed(
            JobReason::Unsupported,
            POSTS_UNSUPPORTED,
        ));
    }
    if let Some(link) = link {
        return run_instagram_job(job, link, instagram).await;
    }
    if is_instagram_page(&url) {
        return job.end(JobOutcome::failed(JobReason::Unsupported, NOT_INSTAGRAM));
    }
    run_web_job(job, web).await;
}

/// What the web jobs are made with (TS `runJob`'s `runWebJob` deps): the app's probe (15 s, no headers), yt-dlp
/// once the tools are there, the playlists read by TurboDL, the categories' folders under the base folder as it is
/// when the job asks, and the web jobs' shared places.
pub(crate) struct WebParts {
    pub manager: Arc<DownloadManager>,
    pub client: HttpClient,
    pub tools: ToolManager,
    pub ytdlp_command: Option<YtdlpCommand>,
    pub settings: SharedSettings,
    /// The app's quit: yt-dlp (and getting the tools) stop with it as with the job's cancel.
    pub quitting: CancellationToken,
}

pub(crate) fn web_job_deps(parts: WebParts) -> WebJobDeps {
    let WebParts {
        manager,
        client,
        tools,
        ytdlp_command,
        settings,
        quitting,
    } = parts;
    WebJobDeps {
        manager,
        probe: Arc::new({
            let client = client.clone();
            move |url, cancel| {
                let client = client.clone();
                async move {
                    probe_cancellable(&client, &url, &Headers::new(), PROBE_TIMEOUT, &cancel).await
                }
                .boxed()
            }
        }),
        media_info: Arc::new(move |url, cancel| {
            let (tools, command, quitting) =
                (tools.clone(), ytdlp_command.clone(), quitting.clone());
            async move { media_info(&tools, command, &url, &cancel, &quitting).await }.boxed()
        }),
        stream_options: Arc::new(move |kind, url| {
            let client = client.clone();
            async move { stream_options(&client, kind, &url, &Headers::new()).await }.boxed()
        }),
        category_dir: Arc::new(move |category| category_dir(&lock(&settings).base_dir, category)),
        slots: Gate::new(WEB_JOB_SLOTS),
    }
}

/// `yt-dlp -J` for a page, the tools made ready first; called off by the job's cancel or by the quit (`Aborted`
/// either way: the web job tells them apart and ends a quit's as stopped). A failure to get the tools is its
/// message, as yt-dlp's would be.
async fn media_info(
    tools: &ToolManager,
    command: Option<YtdlpCommand>,
    url: &str,
    cancel: &CancellationToken,
    quitting: &CancellationToken,
) -> Result<serde_json::Value, EngineError> {
    // either one calls it off
    let either = cancel.child_token();
    let watch = tokio::spawn({
        let (either, quitting) = (either.clone(), quitting.clone());
        async move {
            tokio::select! {
                () = quitting.cancelled() => either.cancel(),
                () = either.cancelled() => {}
            }
        }
    });
    let info = async {
        let paths = tokio::select! {
            biased;
            () = either.cancelled() => return Err(EngineError::Aborted),
            paths = tools.ensure() => paths.map_err(EngineError::Other)?,
        };
        let options = MediaInfoOptions {
            command,
            ..MediaInfoOptions::default()
        };
        fetch_media_info(&paths, url, &BTreeMap::new(), &options, &either).await
    }
    .await;
    watch.abort();
    info
}

impl AppCore {
    /// The token `api.json` holds, which the API asks for (read or made before the bridge first listened).
    pub fn api_token(&self) -> String {
        self.api_token.clone()
    }

    /// TS `startBridge`'s write: `api.json` with the bridge's port, or no port and why. A failure is only said on
    /// stderr: clients can't find the app without the file, but the app itself still works.
    pub(super) async fn write_api_file(&self, port: Option<u16>, error: Option<String>) {
        let write = ApiFileWrite {
            user_data_dir: self.data_dir.clone(),
            version: self.version.clone(),
            port,
            error,
            launch: self.launch.clone(),
            token: Some(self.api_token.clone()),
        };
        let written = self
            .blocking(move || write_api_file(&write).map_err(|err| err.to_string()))
            .await
            .and_then(|written| written);
        if let Err(err) = written {
            eprintln!("Could not write api.json: {err}");
        }
    }

    /// `GET /v1/info`: the app, its API, the Instagram account as far as the app already knows it, and what this
    /// version can do.
    pub async fn api_info(&self) -> ApiInfo {
        let signed_in = read(&self.instagram.session).signed_in();
        let username = if signed_in {
            // may read Saved's file: off the runtime's threads
            let saved = self.instagram.saved.clone();
            self.blocking(move || saved.known_username())
                .await
                .ok()
                .flatten()
                .filter(|name| !name.is_empty())
        } else {
            None
        };
        ApiInfo {
            app: APP_ID.to_string(),
            version: self.version.clone(),
            api: API_VERSION,
            instagram: InstagramLoginResult {
                signed_in,
                username,
            },
            features: api_features(true),
        }
    }

    /// Starts a job for the request (already checked by the API); its runner runs up to its first wait here, so this
    /// is called from runtime tasks only, under no lock of the app's.
    /// TS `jobs.create`; once the quit began (the bridge closes last) the job ends at once instead
    /// ([`quitting_job`]), so nothing runs against the stopping manager.
    pub fn create_job(&self, request: JobRequest) -> Job {
        if self.quitting.is_cancelled() {
            return quitting_job(request);
        }
        self.instagram.jobs.create(request)
    }

    /// Every job kept, newest first: the API's, a list's profiles and the screens' profile backups.
    pub fn jobs(&self) -> Vec<Job> {
        self.instagram.jobs.list()
    }

    pub fn job(&self, id: &str) -> Option<Job> {
        self.instagram.jobs.get(id)
    }

    /// The job right after its cancel; None: no such job.
    pub fn cancel_job(&self, id: &str) -> Option<Job> {
        self.instagram.jobs.cancel(id)
    }

    /// The job as it is now and every event after it, nothing missed; None: no such job. Following a post list is
    /// what lets it start.
    pub fn follow_job(&self, id: &str, listener: JobListener) -> Option<(Job, Unsubscribe)> {
        let record = self.instagram.jobs.record(id)?;
        Some(record.follow(move |event| listener(event)))
    }

    /// TS `instagramLogin`: the app's sign-in window, then the account as the app shows it. `Err` when no window
    /// could be opened (no browser) or the app quits meanwhile. The route answers an `Err` as TS answers a login that
    /// throws: 500 with its text, so `turbodl instagram login` with no Chrome or Edge exits 5 (the Electron app always
    /// had its own window, so TS never met this case).
    pub async fn instagram_login(&self) -> Result<InstagramLoginResult, String> {
        self.instagram_sign_in(None).await?;
        let account = self.instagram_account().await;
        Ok(InstagramLoginResult {
            signed_in: account.signed_in,
            username: account
                .username
                .filter(|name| account.signed_in && !name.is_empty()),
        })
    }

    /// One profile as its own page shows it, for a client (`username` already checked): read once through a page of
    /// its own in the jobs' read slot and the account's pace, leaving the Profiles screen and its open profile alone.
    /// Called off as the app quits.
    pub async fn instagram_profile(&self, username: &str) -> ProfileInfo {
        let quit = ProfileInfo::Failed {
            message: QUITTING.to_string(),
        };
        self.until_quit(self.instagram.profiles.read_profile(username), quit)
            .await
    }

    /// The profile list, or None when there is none.
    pub fn profile_list(&self) -> Option<ProfileListView> {
        self.instagram.lists.view()
    }

    /// TS `beginProfileList` for the API: the client's list as it sent it (its options as given; tagged posts only
    /// with a session), its names checked again. Nothing of it is remembered for the screen's next list.
    pub async fn begin_profile_list(&self, request: ParsedListRequest) -> Result<(), String> {
        let signed_in = read(&self.instagram.session).signed_in();
        self.instagram.lists.begin(request, signed_in)
    }
}
