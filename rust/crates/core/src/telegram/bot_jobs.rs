//! The jobs the bot started (TS `telegram/bot-jobs.ts`): each has one message that shows its progress, then its final
//! words and a summary reply (edits don't make the phone notify). No files go to Telegram: only these texts.
//!
//! A job's events come from the app's threads; its listener only forwards them to the bot's events task
//! ([`super::bot`]), which hands them to [`JobFollower::hear`]. The follower's state sits behind a lock that is never
//! held across an await or while the state file is flushed (a job's entry goes into the state under it, so a start or
//! end heard right after finds the entry); what needs a message's id (its first send, the summary before the entry
//! leaves the state file) waits for it in a task of its own.
//!
//! A job counts as started (so a restart tells the owner not to send it again) once it saved a file, made progress,
//! or knows how many items it has (`progress.total`: a link's download is then in the app's list and resumes there;
//! a deliberate divergence from TS, which waited for the first byte).

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::FutureExt;
use indexmap::IndexMap;

use super::bot::Inner;
use super::outbox::SendOpts;
use super::panic_message;
use super::state::OpenJob;
use super::texts::{job_final_text, job_keyboard, job_summary, job_text};
use crate::jobs::job_record::Unsubscribe;
use crate::jobs::model::{Job, JobEvent, JobEventBody, JobKind, JobProgress};

/// A job's progress message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Message {
    /// Being sent.
    Sending,
    Sent(i64),
    /// It couldn't be sent.
    Unsent,
}

impl Message {
    fn id(self) -> Option<i64> {
        match self {
            Self::Sent(id) => Some(id),
            _ => None,
        }
    }
}

struct Followed {
    chat_id: i64,
    label: String,
    kind: JobKind,
    /// The latest the bot heard of the job.
    job: Job,
    /// Files that were already there.
    existing: u64,
    message: Message,
    ended: bool,
    /// It saved a file or made progress.
    started: bool,
    unsubscribe: Option<Unsubscribe>,
}

impl Followed {
    fn text(&self) -> String {
        if self.ended {
            job_final_text(&self.job, &self.label, self.existing)
        } else {
            job_text(&self.job, &self.label)
        }
    }
}

/// Progress that shows the job got under way.
fn made_progress(p: &JobProgress) -> bool {
    p.done > 0 || p.bytes.unwrap_or(0) > 0 || p.total.is_some()
}

/// A job that has saved a file or made progress; one that is queued, resolving or waiting for its turn hasn't.
fn has_started(job: &Job) -> bool {
    !job.files.is_empty() || made_progress(&job.progress)
}

/// The kind as the API names it (`file`, `instagramProfile`, …).
fn kind_name(kind: JobKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The jobs the bot follows, oldest first.
#[derive(Default)]
pub(super) struct JobFollower {
    followed: Mutex<IndexMap<String, Followed>>,
}

impl JobFollower {
    fn lock(&self) -> MutexGuard<'_, IndexMap<String, Followed>> {
        self.followed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Follows a job the bot just started; `message_id` is a message to take over (a prompt's), else one is sent.
    /// `started`: the state file says the job got under way before the bot restarted.
    pub(super) fn follow(
        &self,
        bot: &Arc<Inner>,
        chat_id: i64,
        created: Job,
        label: String,
        message_id: Option<i64>,
        started: bool,
    ) {
        let id = created.id.clone();
        let kind = created.kind;
        let (send, replaced) = {
            let mut followed = self.lock();
            // the job as it is now and every event after it: nothing in between is missed
            let (job, unsubscribe) = match bot.app.follow(&id, bot.listener()) {
                Some((job, unsubscribe)) => (job, Some(unsubscribe)),
                None => (created, None),
            };
            let mut f = Followed {
                chat_id,
                label,
                kind,
                started: started || has_started(&job),
                job,
                existing: 0,
                message: Message::Sending,
                ended: false,
                unsubscribe,
            };
            if f.job.state.is_ended() {
                // ended before it was followed: it concludes once its message is there
                f.ended = true;
                if let Some(unsubscribe) = f.unsubscribe.take() {
                    unsubscribe.unsubscribe();
                }
            } else if f.unsubscribe.is_none() {
                drop(followed);
                bot.log(&format!(
                    "job {id} is not in the app; the bot can't follow it"
                ));
                return;
            }
            let send = message_id.is_none().then(|| {
                let keyboard = (!f.ended).then(|| job_keyboard(&id));
                bot.send(
                    chat_id,
                    f.text(),
                    SendOpts {
                        keyboard,
                        reply_to: None,
                    },
                )
            });
            let replaced = followed.insert(id.clone(), f);
            (send, replaced)
        };
        if let Some(unsubscribe) = replaced.and_then(|old| old.unsubscribe) {
            unsubscribe.unsubscribe();
        }
        match send {
            None => self.attach(bot, &id, message_id),
            Some(send) => {
                let task = Arc::clone(bot);
                quietly(bot, async move {
                    let sent = send.await;
                    task.jobs.attach(&task, &id, sent);
                });
            }
        }
    }

    /// The bot's jobs that haven't ended, newest first, with their labels.
    pub(super) fn running(&self) -> Vec<(String, Job)> {
        self.lock()
            .values()
            .rev()
            .filter(|f| !f.ended)
            .map(|f| (f.label.clone(), f.job.clone()))
            .collect()
    }

    /// The bot stops: no more listening (the state file keeps the open messages for the next start).
    pub(super) fn stop(&self) {
        let followed = std::mem::take(&mut *self.lock());
        for (_, f) in followed {
            if let Some(unsubscribe) = f.unsubscribe {
                unsubscribe.unsubscribe();
            }
        }
    }

    /// A job's event, from the bot's events task.
    pub(super) fn hear(&self, bot: &Arc<Inner>, event: &JobEvent) {
        if bot.is_stopped() {
            return;
        }
        let mut started = None;
        let mut concluded = None;
        let mut unsubscribe = None;
        {
            let mut followed = self.lock();
            let Some(f) = followed.get_mut(&event.job_id) else {
                return;
            };
            if f.ended {
                return;
            }
            match &event.body {
                JobEventBody::Job { job } => {
                    f.job = (**job).clone();
                    if has_started(&f.job) {
                        started = start(f);
                    }
                }
                JobEventBody::State { state } => {
                    // an ended state comes with its `end`, which finishes the message
                    if state.is_ended() {
                        return;
                    }
                    f.job.state = *state;
                }
                JobEventBody::Progress { progress } => {
                    f.job.progress = progress.clone();
                    if made_progress(progress) {
                        started = start(f);
                    }
                }
                JobEventBody::File { existing, .. } => {
                    if *existing == Some(true) {
                        f.existing += 1;
                    }
                    started = start(f);
                }
                JobEventBody::End { job } => {
                    f.job = (**job).clone();
                    f.ended = true;
                    unsubscribe = f.unsubscribe.take();
                    if f.message != Message::Sending {
                        concluded = followed.shift_remove(&event.job_id);
                    }
                }
                JobEventBody::Post { .. } | JobEventBody::Warning { .. } => return,
            }
            if let Some(f) = followed.get(&event.job_id)
                && !matches!(
                    event.body,
                    JobEventBody::File { .. } | JobEventBody::End { .. }
                )
            {
                show(bot, f, false);
            }
        }
        if let Some(unsubscribe) = unsubscribe {
            unsubscribe.unsubscribe();
        }
        if let Some(id) = started {
            bot.job_started(&id);
        }
        if let Some(f) = concluded {
            conclude(bot, f);
        }
    }

    /// Its message is there (or couldn't be sent).
    fn attach(&self, bot: &Arc<Inner>, id: &str, message_id: Option<i64>) {
        if bot.is_stopped() {
            return;
        }
        let concluded = {
            let mut followed = self.lock();
            let Some(f) = followed.get_mut(id) else {
                return;
            };
            f.message = message_id.map_or(Message::Unsent, Message::Sent);
            if let Some(message_id) = message_id {
                // in the state before the lock goes: a start or end heard from here on finds the entry to mark
                bot.job_opened(OpenJob {
                    job_id: id.to_string(),
                    chat_id: f.chat_id,
                    message_id,
                    kind: kind_name(f.kind),
                    label: f.label.clone(),
                    ended: false,
                    started: f.started,
                });
            }
            if f.ended {
                followed.shift_remove(id)
            } else {
                // a prompt turning into the job's message changes at once
                show(bot, f, true);
                None
            }
        };
        if let Some(f) = concluded {
            conclude(bot, f);
        }
    }
}

/// The job got under way: the state file hears of it once, if the job has its message by then (else `attach` tells).
fn start(f: &mut Followed) -> Option<String> {
    if f.started {
        return None;
    }
    f.started = true;
    f.message.id().map(|_| f.job.id.clone())
}

fn show(bot: &Inner, f: &Followed, now: bool) {
    if let Some(message_id) = f.message.id() {
        drop(bot.edit(
            f.chat_id,
            message_id,
            job_text(&f.job, &f.label),
            Some(job_keyboard(&f.job.id)),
            now,
        ));
    }
}

/// The final words on its message, then a summary as a new message (edits don't make the phone notify); the job
/// leaves the state file once the summary went.
fn conclude(bot: &Arc<Inner>, f: Followed) {
    let id = f.job.id.clone();
    let message_id = f.message.id();
    if let Some(message_id) = message_id {
        bot.job_ended(&id);
        drop(bot.edit(
            f.chat_id,
            message_id,
            job_final_text(&f.job, &f.label, f.existing),
            None,
            true,
        ));
    }
    let summary = bot.send(
        f.chat_id,
        job_summary(&f.job, &f.label, f.existing),
        SendOpts {
            keyboard: None,
            reply_to: message_id,
        },
    );
    let task = Arc::clone(bot);
    quietly(bot, async move {
        let bot = task;
        let sent = summary.await;
        // stopped before the summary went: the state file keeps the job, marked ended, so the next start takes the
        // Stop button off its message in case the final edit didn't go out either (it sends no summary of its own)
        if sent.is_none() && bot.is_stopped() {
            return;
        }
        if message_id.is_some() {
            bot.job_closed(&id);
        }
    });
}

/// Runs work in a task of its own; a panic in it is logged (TS: a failure is logged rather than left unhandled).
fn quietly(bot: &Arc<Inner>, work: impl Future<Output = ()> + Send + 'static) {
    let bot = Arc::clone(bot);
    tokio::spawn(async move {
        if let Err(panic) = AssertUnwindSafe(work).catch_unwind().await {
            bot.log(&format!(
                "following a job failed: {}",
                panic_message(&*panic)
            ));
        }
    });
}
