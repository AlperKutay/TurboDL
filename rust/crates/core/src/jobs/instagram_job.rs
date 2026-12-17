//! Runs an Instagram link as a job (TS `jobs/instagram-job.ts`), into the app's Instagram folders: a post's, story's
//! or highlight's items, a profile's backups (posts and highlights, signed out too; tagged posts, signed in), Saved's
//! collections. Every page it reads waits for the jobs' read slot and the account's pace; nothing is asked while
//! Instagram's slow-down holds. A posts-only job (the API's post lists) sends a profile's posts or one post instead,
//! saving nothing ([`run_posts_job`]).
//!
//! "No browser" (`driver::NO_BROWSER`) reaches a job three ways, and each ends it with that text: a link's page that
//! couldn't be opened, a backup run that ended with it, and Saved's collections page that couldn't be opened when the
//! collections known already don't hold what the job asks for. A page that failed to open for any other reason reads
//! as one that showed nothing, as in the services.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use super::backup_follower::BackupFollower;
use super::follow_downloads::{FollowOutcome, follow_downloads};
use super::job_record::{JobOutcome, JobRecord};
use super::model::JobReason;
use super::posts_job::{UNFOLLOWED, run_posts_job};
use super::registry::panic_text;
use crate::format::format_bytes;
use crate::instagram::agent::Agent;
use crate::instagram::backup::{BackupState, BackupView};
use crate::instagram::backups::{BackupPlan, Backups, StartReason, StartResult};
use crate::instagram::driver::{CANCELLED, NO_BROWSER};
use crate::instagram::finder::FindOutcome;
use crate::instagram::folders::instagram_folder;
use crate::instagram::item_download::{ItemTarget, item_download};
use crate::instagram::lane::{InstagramLane, LaneBackup, slowed_down};
use crate::instagram::links::InstagramLink;
use crate::instagram::media::{InstagramItem, InstagramMediaKind};
use crate::instagram::options::{JobOptions, TAGGED_AVAILABLE, media_kinds};
use crate::instagram::pacer::{InstagramPacer, SLOW_DOWN};
use crate::instagram::profile_service::{NO_HIGHLIGHTS, NO_TAGGED, ProfileService};
use crate::instagram::saved::SavedCollection;
use crate::instagram::saved_service::{CollectionsResult, SavedService, SharedSession};
use crate::manager::{DownloadManager, Mode};
use crate::settings::Settings;

/// A profile list matches a job's warnings against the plan's words; exported here as the TS does.
pub use crate::instagram::texts::is_plan_warning;

const IGNORED: &str =
    "Instagram downloads go to TurboDL's Instagram folders; dir and name are ignored.";
pub const SIGN_IN_TO_READ: &str = "Sign in to Instagram to read this link.";
pub const POST_SIGN_IN_ONLY: &str = "Instagram shows this post only to signed-in visitors.";
const SHOWED_NOTHING: &str = "Instagram showed nothing at this link.";
const TAGGED_NEEDS_SESSION: &str = "Tagged posts need a sign-in to Instagram; they weren't saved.";
const TAGGED_UNAVAILABLE: &str =
    "Tagged posts aren't available in this version; they weren't saved.";
const SIGN_IN_TO_SAVED: &str = "Sign in to Instagram to back up Saved.";
const NO_OWN_COLLECTIONS: &str = "There are no collections of your own to back up.";
const STOPPED: &str = "The backup was stopped in TurboDL.";
const SIGNED_OUT: &str = "Instagram signed TurboDL out. Sign in to Instagram again.";
const BACKUP_FAILED: &str = "The backup failed.";

/// A link's items, read from its page with the session's cookies.
pub type LinkFind =
    Arc<dyn Fn(InstagramLink, CancellationToken) -> BoxFuture<'static, FindOutcome> + Send + Sync>;

/// What an Instagram job needs from the app.
#[derive(Clone)]
pub struct InstagramJobDeps {
    pub session: SharedSession,
    pub find: LinkFind,
    pub profiles: ProfileService,
    pub saved: SavedService,
    pub backups: Backups,
    pub pacer: Arc<InstagramPacer>,
    pub lane: InstagramLane,
    pub manager: Arc<DownloadManager>,
    pub settings: Arc<dyn Fn() -> Settings + Send + Sync>,
    /// The user agent the CDN gets.
    pub agent: Agent,
}

impl InstagramJobDeps {
    fn signed_in(&self) -> bool {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .signed_in()
    }
}

/// What a start called off in the lane answers (the lane reads it as cancelled).
fn called_off() -> StartResult {
    StartResult::refused(CANCELLED, StartReason::Error)
}

/// Runs an Instagram link as a job: a post's, story's or highlight's items, a profile's backups, Saved's collections.
pub async fn run_instagram_job(job: JobRecord, link: InstagramLink, deps: InstagramJobDeps) {
    let posts_only = job
        .request()
        .options
        .as_ref()
        .is_some_and(|o| o.posts_only == Some(true));
    if posts_only {
        return run_posts_job(job, link, deps, UNFOLLOWED).await;
    }
    if deps.pacer.held() {
        return fail(&job, &deps, JobReason::RateLimited, SLOW_DOWN);
    }
    let request = job.request();
    let given = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.is_empty());
    if given(&request.dir) || given(&request.name) {
        job.warn(IGNORED);
    }
    match link {
        InstagramLink::Profile { username } => profile_job(&job, &username, &deps).await,
        InstagramLink::Saved { .. } => saved_job(&job, &deps).await,
        link => link_job(&job, link, &deps).await,
    }
}

/// A post's, reel's, story's or highlight's items, into the folders the app's picker uses.
async fn link_job(job: &JobRecord, link: InstagramLink, deps: &InstagramJobDeps) {
    job.start();
    // stories show only to signed-in visitors: no page is loaded for nothing
    if matches!(link, InstagramLink::Story { .. }) && !deps.signed_in() {
        return fail(job, deps, JobReason::SignInRequired, SIGN_IN_TO_READ);
    }
    let find = deps.find.clone();
    let (asked, cancel) = (link.clone(), job.cancel_token().clone());
    let Some(outcome) = paced(job, deps, move || find(asked, cancel)).await else {
        return;
    };
    let items = match outcome {
        FindOutcome::SignInOnly => {
            return fail(job, deps, JobReason::SignInRequired, POST_SIGN_IN_ONLY);
        }
        FindOutcome::SignedOut { .. } if !deps.signed_in() => {
            // without a session, a page landing on sign-in is Instagram's login wall for this computer: a slow-down
            deps.pacer.hold();
            return fail(job, deps, JobReason::RateLimited, SLOW_DOWN);
        }
        FindOutcome::SignedOut { .. } => {
            return fail(job, deps, JobReason::SignInRequired, SIGN_IN_TO_READ);
        }
        FindOutcome::Failed(message) if message == NO_BROWSER => {
            return fail(job, deps, JobReason::Error, &message);
        }
        FindOutcome::Nothing | FindOutcome::Failed(_) => {
            return fail(job, deps, JobReason::NotFound, SHOWED_NOTHING);
        }
        FindOutcome::Items { items, .. } => items,
    };
    let (fallback, highlight) = match &link {
        InstagramLink::Post { code } => (code.clone(), false),
        InstagramLink::Story { username, item } => {
            (item.clone().unwrap_or_else(|| username.clone()), false)
        }
        InstagramLink::Highlight { id } => (id.clone(), true),
        InstagramLink::Profile { .. } | InstagramLink::Saved { .. } => {
            unreachable!("profiles and Saved have jobs of their own")
        }
    };
    let base_dir = PathBuf::from((deps.settings)().base_dir);
    let where_to = Where {
        default_dir: instagram_folder(&base_dir),
        highlight,
        fallback,
    };
    if save_items(job, deps, &items, where_to).await {
        job.end(JobOutcome::done());
    }
}

/// What a profile job's options ask of a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileParts {
    pub posts: bool,
    pub highlights: bool,
    pub tagged: bool,
    pub kinds: Vec<InstagramMediaKind>,
}

/// What a profile job's options ask of a profile: its posts, highlights and tagged posts, and the media kinds to
/// save.
pub fn profile_parts(o: &JobOptions) -> ProfileParts {
    let highlights_only = o.highlights_only == Some(true);
    ProfileParts {
        posts: !highlights_only && o.posts != Some(false),
        highlights: highlights_only || o.highlights == Some(true),
        tagged: o.tagged == Some(true),
        kinds: media_kinds(o.photos != Some(false), o.videos != Some(false)),
    }
}

/// How one backup of a job came out.
enum Part {
    /// It finished: how many posts it couldn't save.
    Missed(u64),
    /// It didn't start.
    Refused {
        error: String,
        reason: Option<StartReason>,
    },
    /// The job has ended (as the backup did, or cancelled).
    Ended,
}

type Start<'a> = &'a (dyn Fn() -> BoxFuture<'static, StartResult> + Send + Sync);

/// A profile: the parts asked for in turn: its posts' backup, its highlights', its tagged posts'. Posts and
/// highlights work without a session; tagged posts need one, and are skipped with a warning without it (the job ends
/// limited).
async fn profile_job(job: &JobRecord, username: &str, deps: &InstagramJobDeps) {
    let profiles = &deps.profiles;
    let parts = profile_parts(
        job.request()
            .options
            .as_ref()
            .unwrap_or(&JobOptions::default()),
    );
    let kinds = parts.kinds.clone();
    let mut sign_in_only = 0;
    let mut missed_posts = 0;
    if parts.posts {
        let start = || profiles.start_backup(username, &kinds);
        let plan = plan_told(job, {
            let (profiles, username) = (profiles.clone(), username.to_string());
            move || profiles.plan(&username)
        });
        match backup(job, deps, &start, Some(plan), Some(&mut sign_in_only)).await {
            Part::Ended => return,
            Part::Refused { error, reason } => return refused(job, deps, &error, reason),
            Part::Missed(missed) => missed_posts = missed,
        }
    }
    let mut missed_highlights = 0;
    if parts.highlights {
        let start = || profiles.start_highlights_backup(username, &kinds);
        match backup(job, deps, &start, None, None).await {
            Part::Ended => return,
            Part::Missed(missed) => missed_highlights = missed,
            Part::Refused {
                reason: Some(StartReason::Empty),
                ..
            } => job.warn(NO_HIGHLIGHTS),
            Part::Refused { error, reason } => return refused(job, deps, &error, reason),
        }
    }
    let mut missed_tagged = 0;
    // the tagged part was left out (no session, or tagged posts unavailable): the job is done, but limited
    let mut skipped_tagged = false;
    if parts.tagged && (!TAGGED_AVAILABLE || !deps.signed_in()) {
        job.warn(if TAGGED_AVAILABLE {
            TAGGED_NEEDS_SESSION
        } else {
            TAGGED_UNAVAILABLE
        });
        skipped_tagged = true;
    } else if parts.tagged {
        let start = || profiles.start_tagged_backup(username, &kinds);
        match backup(job, deps, &start, None, None).await {
            Part::Ended => return,
            Part::Missed(missed) => missed_tagged = missed,
            // neither is a sign-in matter: the job is done, with the warning
            Part::Refused {
                reason: Some(StartReason::Empty),
                ..
            } => job.warn(NO_TAGGED),
            Part::Refused {
                error,
                reason: Some(StartReason::Unreadable),
            } => job.warn(&error),
            Part::Refused { error, reason } => return refused(job, deps, &error, reason),
        }
    }
    complete(
        job,
        &[
            (missed_posts, "post"),
            (missed_highlights, "highlight"),
            (missed_tagged, "tagged post"),
        ],
        sign_in_only,
        skipped_tagged,
    );
}

/// The posts' plan, told as a warning once the backup runs (it reads the ledger and the disk: off the runtime's
/// threads).
fn plan_told(
    job: &JobRecord,
    plan: impl FnOnce() -> BackupPlan + Send + 'static,
) -> BoxFuture<'static, Result<(), String>> {
    let job = job.clone();
    async move {
        match tokio::task::spawn_blocking(plan).await {
            Ok(plan) => {
                job.warn(&plan_warning(&plan));
                Ok(())
            }
            // the TS `profiles.plan` throws into the runner, which ends the job failed with its message
            Err(failed) if failed.is_panic() => Err(panic_text(&*failed.into_panic())),
            Err(failed) => Err(failed.to_string()),
        }
    }
    .boxed()
}

/// What told once the backup runs came to: false when it failed, the job ended failed with its error (the TS
/// runner's throw).
async fn started(job: &JobRecord, started: Option<BoxFuture<'static, Result<(), String>>>) -> bool {
    match started {
        Some(started) => match started.await {
            Ok(()) => true,
            Err(error) => {
                job.end(JobOutcome::failed(JobReason::Error, error));
                false
            }
        },
        None => true,
    }
}

/// Saved: the account's own collections picked by name (or all of them), backed up one after another.
async fn saved_job(job: &JobRecord, deps: &InstagramJobDeps) {
    if !deps.signed_in() {
        return fail(job, deps, JobReason::SignInRequired, SIGN_IN_TO_SAVED);
    }
    // the list comes from the account's saved page: a page read like any other
    let saved = deps.saved.clone();
    let Some(list) = paced(
        job,
        deps,
        move || async move { saved.collections(true).await },
    )
    .await
    else {
        return;
    };
    let (list, unopened) = match list {
        CollectionsResult::SignedOut => {
            return fail(job, deps, JobReason::SignInRequired, SIGN_IN_TO_SAVED);
        }
        CollectionsResult::List { list, error } => (list, error),
    };
    // a slow-down while it was read is answered with the list the app already had: nothing is backed up from that
    if deps.pacer.held() {
        return fail(job, deps, JobReason::RateLimited, SLOW_DOWN);
    }
    // the list couldn't be read: no browser, or Instagram's error. What was known already is all there is
    let missing = |reason: JobReason, error: String| match &unopened {
        Some(why) => fail(job, deps, JobReason::Error, why),
        None => fail(job, deps, reason, &error),
    };
    let own: Vec<SavedCollection> = list.into_iter().filter(|c| !c.is_all).collect();
    if own.is_empty() {
        return missing(JobReason::NotFound, NO_OWN_COLLECTIONS.to_string());
    }
    let options = job.request().options.clone().unwrap_or_default();
    let names = options.collections.unwrap_or_default();
    let all = options.all_collections == Some(true);
    // never by accident: a collection may hold thousands of posts
    if !all && names.is_empty() {
        let yours: Vec<String> = own.iter().map(described).collect();
        let error = format!(
            "Pick the collections to back up by name, or take them all. Your collections: {}.",
            yours.join(", ")
        );
        return fail(job, deps, JobReason::Error, &error);
    }
    let mut picked: Vec<SavedCollection> = if all { own.clone() } else { Vec::new() };
    for name in if all { &[][..] } else { &names[..] } {
        let wanted = name.to_lowercase();
        let Some(found) = own
            .iter()
            .find(|c| c.name.to_lowercase() == wanted || c.id == *name)
        else {
            return missing(
                JobReason::NotFound,
                format!("No collection named \"{name}\"."),
            );
        };
        if !picked.iter().any(|p| p.id == found.id) {
            picked.push(found.clone());
        }
    }
    let mut missed = 0;
    for collection in picked {
        let start = || deps.saved.start_backup(&collection.id);
        match backup(job, deps, &start, None, None).await {
            Part::Ended => return,
            Part::Refused { error, reason } => return refused(job, deps, &error, reason),
            Part::Missed(n) => missed += n,
        }
    }
    complete(job, &[(missed, "post")], 0, false);
}

/// One backup of the job in the lane's turn, its start a page read in the jobs' read slot, followed to its end.
async fn backup(
    job: &JobRecord,
    deps: &InstagramJobDeps,
    start: Start<'_>,
    started: Option<BoxFuture<'static, Result<(), String>>>,
    sign_in_only: Option<&mut u64>,
) -> Part {
    let (lane, pacer) = (&deps.lane, &deps.pacer);
    let follower = BackupFollower::new(job.clone(), deps.backups.clone());
    let cancel = job.cancel_token();
    let result = lane
        .backup(job.lane_job(), || {
            let follower = &follower;
            async move {
                // starting loads the profile's page (or the collection's first page soon after)
                let read = lane.read(Some(cancel), || async {
                    if pacer.held() {
                        return slowed_down();
                    }
                    pacer.pace(Some(cancel)).await;
                    if pacer.held() {
                        return slowed_down();
                    }
                    if cancel.is_cancelled() {
                        return called_off();
                    }
                    follower.listen();
                    let answer = start().await;
                    if answer.is_ok() {
                        // A window the TS doesn't have (one thread there): between `Backups::start` answering Ok and
                        // this bind, the service still keeps the run's page and writes the Profiles list's file. Were
                        // the job's run to end in that window and another backup (a screen's) start in the slot,
                        // `bind` would take the other run's target and settling: the job would follow that run, end
                        // as it ends, and lose its own run's last view. Closing it needs `Backups::start` to hand back
                        // the run it started, through every service's start: not done here.
                        follower.bind();
                    } else {
                        follower.close();
                    }
                    answer
                });
                // cancelled while it waited for the read slot
                read.await.unwrap_or_else(|_| called_off())
            }
        })
        .await;
    match result {
        LaneBackup::Cancelled => {
            job.end(JobOutcome::cancelled());
            Part::Ended
        }
        LaneBackup::Answer(StartResult::Refused { error, reason }) => {
            Part::Refused { error, reason }
        }
        LaneBackup::Answer(StartResult::Ok) => {
            // running before anything the backup reported is told
            job.start();
            follower.claim();
            if !self::started(job, started).await {
                return Part::Ended;
            }
            let view = follower.settled().await;
            finished(job, deps, view.as_ref(), sign_in_only)
        }
    }
}

/// How the job's backup ended: once finished, how many posts it couldn't save; `Ended` once the job has ended as the
/// backup did.
fn finished(
    job: &JobRecord,
    deps: &InstagramJobDeps,
    view: Option<&BackupView>,
    sign_in_only: Option<&mut u64>,
) -> Part {
    let Some(view) = view else {
        fail(job, deps, JobReason::Error, BACKUP_FAILED);
        return Part::Ended;
    };
    match view.state {
        BackupState::Finished => {
            if let Some(warning) = &view.warning {
                job.warn(warning);
            }
            if let Some(count) = sign_in_only {
                *count += view.sign_in_only.unwrap_or(0);
            }
            return Part::Missed(view.failed);
        }
        BackupState::Stopped => job.end(if job.cancelled_by_client() {
            JobOutcome::cancelled()
        } else {
            JobOutcome::stopped(STOPPED)
        }),
        BackupState::SignedOut => fail(job, deps, JobReason::SignInRequired, SIGNED_OUT),
        BackupState::RateLimited => fail(job, deps, JobReason::RateLimited, SLOW_DOWN),
        BackupState::Failed | BackupState::Running => fail(
            job,
            deps,
            JobReason::Error,
            view.error.as_deref().unwrap_or(BACKUP_FAILED),
        ),
    }
    Part::Ended
}

/// A page a job reads, or why nothing was asked.
enum PageRead<T> {
    Read(T),
    Held,
    CalledOff,
}

/// One page a job reads: in the jobs' read slot (one page at a time, 3–6 s apart), in the account's pace, never
/// while Instagram's slow-down holds. `None` once the job has ended (cancelled, or slowed down).
async fn paced<T, F, Fut>(job: &JobRecord, deps: &InstagramJobDeps, read: F) -> Option<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    let (lane, pacer) = (&deps.lane, &deps.pacer);
    let cancel = job.cancel_token();
    let answer = lane
        .read(Some(cancel), || async {
            if pacer.held() {
                return PageRead::Held;
            }
            pacer.pace(Some(cancel)).await;
            if pacer.held() {
                return PageRead::Held;
            }
            if cancel.is_cancelled() {
                return PageRead::CalledOff;
            }
            PageRead::Read(read().await)
        })
        .await
        // cancelled while it waited for the read slot
        .unwrap_or(PageRead::CalledOff);
    match answer {
        PageRead::Held => {
            fail(job, deps, JobReason::RateLimited, SLOW_DOWN);
            None
        }
        PageRead::Read(read) if !cancel.is_cancelled() => Some(read),
        PageRead::Read(_) | PageRead::CalledOff => {
            job.end(JobOutcome::cancelled());
            None
        }
    }
}

/// Done when every part saved everything; otherwise failed, naming what is missing (counted in `missed_items`: a list
/// takes such a profile as backed up, with this warning), its saved files still listed. Posts shown only to signed-in
/// visitors are named in a warning either way; alone, they leave it done, but limited, as a part left out does.
fn complete(job: &JobRecord, missed: &[(u64, &str)], sign_in_only: u64, limited: bool) {
    let parts: Vec<String> = missed
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, unit)| counted(*count, unit))
        .collect();
    if sign_in_only > 0 {
        let posts = if sign_in_only == 1 {
            "1 post is".to_string()
        } else {
            format!("{sign_in_only} posts are")
        };
        job.warn(&format!(
            "{posts} shown only to signed-in visitors; sign in to save them."
        ));
    }
    if parts.is_empty() {
        return job.end(JobOutcome::Done {
            limited: sign_in_only > 0 || limited,
        });
    }
    let total: u64 = missed.iter().map(|(count, _)| count).sum();
    job.end(JobOutcome::Failed {
        reason: JobReason::Error,
        error: format!(
            "{} couldn't be saved; {} tried again on the next run.",
            parts.join(" and "),
            if total == 1 { "it's" } else { "they're" }
        ),
        missed_items: Some(total),
    });
}

/// "1 post", "3 posts".
fn counted(count: u64, unit: &str) -> String {
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// Where a link's items go.
struct Where {
    default_dir: PathBuf,
    highlight: bool,
    fallback: String,
}

/// Items as single links save them: one already at its place is reported (`existing`), the rest downloaded now and
/// followed. False once the job has ended without them.
async fn save_items(
    job: &JobRecord,
    deps: &InstagramJobDeps,
    items: &[InstagramItem],
    where_to: Where,
) -> bool {
    let settings = (deps.settings)();
    let target = ItemTarget {
        default_dir: where_to.default_dir,
        base_dir: PathBuf::from(&settings.base_dir),
        by_account: settings.instagram_by_account,
        highlight: where_to.highlight,
        fallback: where_to.fallback,
        page_url: job.request().url.clone(),
        agent: deps.agent.get().await,
    };
    let mut ids = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let download = item_download(item, index, &target);
        let file = Path::new(&download.dir).join(&download.filename);
        if file.exists() {
            job.file(&file, Some(true));
        } else {
            ids.push(deps.manager.add(download, Mode::Now).id);
        }
    }
    if ids.is_empty() {
        return true;
    }
    match follow_downloads(&deps.manager, &ids, job).await {
        FollowOutcome::Completed => return true,
        FollowOutcome::Error(message) => fail(job, deps, JobReason::Error, &message),
        FollowOutcome::Stopped(message) => job.end(JobOutcome::stopped(message)),
        FollowOutcome::Cancelled => job.end(JobOutcome::cancelled()),
    }
    false
}

/// A backup that didn't start ends the job with its reason ("busy" and "empty" are errors for a job; so is
/// "unreadable", which only the tagged part answers, and it warns of it instead).
fn refused(job: &JobRecord, deps: &InstagramJobDeps, error: &str, reason: Option<StartReason>) {
    let reason = match reason {
        Some(StartReason::SignInRequired) => JobReason::SignInRequired,
        Some(StartReason::Private) => JobReason::Private,
        Some(StartReason::RateLimited) => JobReason::RateLimited,
        Some(
            StartReason::Busy | StartReason::Empty | StartReason::Unreadable | StartReason::Error,
        )
        | None => JobReason::Error,
    };
    fail(job, deps, reason, error);
}

/// Ends the job failed; Instagram's slow-down ends the jobs waiting in the lane with it.
pub fn fail(job: &JobRecord, deps: &InstagramJobDeps, reason: JobReason, error: &str) {
    if reason == JobReason::RateLimited {
        deps.lane.slow_down();
    }
    job.end(JobOutcome::failed(reason, error));
}

/// The backup's plan as a warning: how many posts, how large, the free space, an earlier backup it continues.
pub fn plan_warning(plan: &BackupPlan) -> String {
    let mut parts = vec![match plan.count {
        Some(count) => format!("Backing up {count} posts"),
        None => "Backing up every post".to_string(),
    }];
    if let Some(bytes) = plan.bytes {
        parts.push(format!("about {}", format_bytes(Some(bytes))));
    }
    if let Some(free) = plan.free_bytes {
        parts.push(format!(
            "{} free on the drive",
            format_bytes(Some(free as f64))
        ));
    }
    let resumes = if plan.resumes {
        "; it continues an earlier backup"
    } else {
        ""
    };
    format!("{}{resumes}.", parts.join(", "))
}

/// `<name> (<count> posts)`, for the list a Saved job answers when no collection was picked.
fn described(collection: &SavedCollection) -> String {
    match collection.count {
        Some(count) => format!("{} ({count} posts)", collection.name),
        None => collection.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::model::{JobKind, JobRequest, JobState};

    fn job() -> JobRecord {
        JobRecord::new(
            "j1",
            JobRequest::url("https://www.instagram.com/sample.user/"),
            JobKind::InstagramProfile,
            Arc::new(|| 0),
        )
    }

    fn plan() -> BackupPlan {
        BackupPlan {
            count: Some(3),
            bytes: None,
            free_bytes: None,
            large: false,
            resumes: false,
        }
    }

    #[tokio::test]
    async fn tells_the_posts_plan_once_the_backup_runs() {
        let job = job();
        assert!(started(&job, Some(plan_told(&job, plan))).await);
        assert_eq!(job.view().warnings, ["Backing up 3 posts."]);
        assert!(!job.is_ended());
    }

    #[tokio::test]
    async fn ends_the_job_failed_when_its_plan_cant_be_read_as_the_ts_runners_throw_does() {
        let job = job();
        let told = plan_told(&job, || -> BackupPlan { panic!("The disk is gone.") });
        assert!(!started(&job, Some(told)).await);
        let view = job.view();
        assert_eq!(
            (view.state, view.reason, view.error.as_deref()),
            (
                JobState::Failed,
                Some(JobReason::Error),
                Some("The disk is gone.")
            )
        );
    }
}
