//! A posts-only job (TS `jobs/posts-job.ts`): a profile's posts, or one post, sent as `post` events as they are read,
//! saving nothing. The profile service takes the read slot and the pace itself, so it is called directly. Nothing is
//! read before a client follows the job's events (no post can be sent unseen), and a list nobody follows is stopped.
//!
//! Every follower counts, in-app ones too (as the TS counts every `subscribe`): nothing in the app follows a posts
//! job, which would keep a list nobody reads running.

use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior};

use super::instagram_job::{InstagramJobDeps, POST_SIGN_IN_ONLY, SIGN_IN_TO_READ, fail};
use super::job_record::{JobOutcome, JobRecord};
use super::model::JobReason;
use crate::api::since_seconds;
use crate::instagram::links::InstagramLink;
use crate::instagram::pacer::SLOW_DOWN;
use crate::instagram::post_list::{ListReason, PostListOptions, PostListOutcome, PostRead};
use crate::instagram::profile_reads::kind_of;
use crate::instagram::saved::SavedErrorKind;

/// How long a list runs with no client following its events before it is stopped.
pub const UNFOLLOWED: Duration = Duration::from_secs(60);
pub const POSTS_UNSUPPORTED: &str = "Post lists take profile, post and reel links.";
const NOBODY_FOLLOWING: &str = "Nobody followed the list for 60 s; it was stopped.";
/// A post link whose page showed nothing: as for profiles, a slow page must not read as one that doesn't exist.
const NOTHING_SHOWN: &str =
    "Instagram showed nothing at this link; it may not exist, or the page was too slow.";

/// What a posts-only job reads.
enum Wanted {
    Profile(String),
    Post(String),
}

/// Runs a posts-only job: profile and post links only; `unfollowed` is how long it runs with nobody following
/// ([`UNFOLLOWED`] in the app).
pub async fn run_posts_job(
    job: JobRecord,
    link: InstagramLink,
    deps: InstagramJobDeps,
    unfollowed: Duration,
) {
    let wanted = match link {
        InstagramLink::Profile { username } => Wanted::Profile(username),
        InstagramLink::Post { code } => Wanted::Post(code),
        _ => {
            return job.end(JobOutcome::failed(
                JobReason::Unsupported,
                POSTS_UNSUPPORTED,
            ));
        }
    };
    if deps.pacer.held() {
        return fail(&job, &deps, JobReason::RateLimited, SLOW_DOWN);
    }
    let watching = watch_followers(&job, unfollowed);
    let work = async {
        // running while it waits, where the no-follower rule watches it
        job.start();
        job.followed().await;
        if job.cancel_token().is_cancelled() {
            return job.end(JobOutcome::cancelled());
        }
        match &wanted {
            Wanted::Profile(username) => list_profile(&job, username, &deps).await,
            Wanted::Post(code) => one_post(&job, code, &deps).await,
        }
    };
    tokio::pin!(watching, work);
    tokio::select! {
        () = &mut work => {}
        // the job was cancelled: its work ends now, cancelled
        () = &mut watching => work.await,
    }
}

fn job_reason(reason: ListReason) -> JobReason {
    match reason {
        ListReason::Private => JobReason::Private,
        ListReason::NotFound => JobReason::NotFound,
        ListReason::SignInRequired => JobReason::SignInRequired,
        ListReason::RateLimited => JobReason::RateLimited,
        ListReason::Error => JobReason::Error,
    }
}

async fn list_profile(job: &JobRecord, username: &str, deps: &InstagramJobDeps) {
    let options = job.request().options.clone().unwrap_or_default();
    let outcome = deps
        .profiles
        .list_posts(
            username,
            PostListOptions {
                since: options.since.as_deref().and_then(since_seconds),
                limit: options.limit.map(|limit| limit as usize),
                known: options.known.unwrap_or_default().into_iter().collect(),
                cancel: job.cancel_token().clone(),
                on_post: Box::new({
                    let job = job.clone();
                    move |post| job.post(post)
                }),
            },
        )
        .await;
    let (sign_in_only, empty) = match outcome {
        PostListOutcome::Cancelled => return job.end(JobOutcome::cancelled()),
        PostListOutcome::Refused { error, reason } => {
            return fail(job, deps, job_reason(reason), &error);
        }
        PostListOutcome::Done {
            sign_in_only,
            empty,
        } => (sign_in_only, empty),
    };
    // clients see the posts left out in `failedItems`
    for _ in 0..empty {
        job.fail_item();
    }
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
    if empty > 0 {
        job.warn(&if empty == 1 {
            "1 post showed nothing and was skipped.".to_string()
        } else {
            format!("{empty} posts showed nothing and were skipped.")
        });
    }
    job.end(JobOutcome::Done {
        limited: sign_in_only > 0,
    });
}

async fn one_post(job: &JobRecord, code: &str, deps: &InstagramJobDeps) {
    let cancel = job.cancel_token();
    let read = match deps.profiles.read_post_info(code, cancel).await {
        Ok(read) => read,
        Err(err) => {
            if cancel.is_cancelled() {
                return job.end(JobOutcome::cancelled());
            }
            return match kind_of(&err) {
                Some(SavedErrorKind::RateLimited) => {
                    fail(job, deps, JobReason::RateLimited, SLOW_DOWN)
                }
                Some(SavedErrorKind::SignedOut) => {
                    fail(job, deps, JobReason::SignInRequired, SIGN_IN_TO_READ)
                }
                // what the TS throws ends the job failed with its text, "no browser" too
                _ => fail(job, deps, JobReason::Error, &err.to_string()),
            };
        }
    };
    if cancel.is_cancelled() {
        return job.end(JobOutcome::cancelled());
    }
    match read {
        PostRead::Nothing => fail(job, deps, JobReason::Error, NOTHING_SHOWN),
        PostRead::SignInOnly => fail(job, deps, JobReason::SignInRequired, POST_SIGN_IN_ONLY),
        PostRead::Post(post) => {
            job.post(post);
            job.end(JobOutcome::done());
        }
    }
}

/// Stops the job like a cancel once nobody has followed it for `unfollowed`, then returns; it looks every quarter of
/// that (1 ms to 1 s), the first time a quarter after it starts.
async fn watch_followers(job: &JobRecord, unfollowed: Duration) {
    let quarter = (unfollowed.as_millis() / 4).clamp(1, 1000);
    let every = Duration::from_millis(quarter as u64);
    let mut last_followed = Instant::now();
    let mut ticks = tokio::time::interval_at(Instant::now() + every, every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if job.followers() > 0 {
            last_followed = Instant::now();
        } else if last_followed.elapsed() >= unfollowed {
            job.warn(NOBODY_FOLLOWING);
            job.cancel();
            return;
        }
    }
}
