//! What the bound chat asks for (TS `telegram/bot-owner.ts`): its messages (commands, profile names, links, a .txt
//! list) and its button presses (prompts, Stop, the list's buttons). Every press is answered, with a toast only when
//! it is refused or fails.
//!
//! Messages and edits are queued, never waited for here, as TS `void`s them; what needs a sent message's id, and the
//! download of a .txt, runs in a task of its own, so neither the poll loop nor `stop()` waits on Telegram.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use futures_util::FutureExt;

use super::bot::{BotClock, BotLink, HandleError, OwnerHandler};
use super::bot_api::TelegramErrorKind;
use super::gate::OwnerUpdate;
use super::intent::{Command, Intent, read_intent};
use super::outbox::SendOpts;
use super::panic_message;
use super::prompts::{
    ListPrompt, PressOutcome, ProfilePrompt, Prompt, Prompts, prompt_keyboard, prompt_text,
};
use super::texts::{
    CANCELLED, EXPIRED, FILE_NOT_RECEIVED, HELP, LIST_TOO_LARGE, LabeledJob, NO_LIST,
    NOTHING_RUNNING, SAVED_REFUSED, SEND_SOMETHING, STOP_WHAT, StatusInfo, clip, job_label,
    list_keyboard, list_text, not_started_text, show_list_keyboard, status_text, stop_keyboard,
};
use crate::instagram::options::{effective_save_options, profile_url, save_job_options};
use crate::instagram::profile_list::{ListState, ProfileListView, list_names, parse_profile_list};
use crate::jobs::model::JobRequest;
use crate::jobs::profile_lists::{ListStart, UNFINISHED};

/// The largest .txt list the bot reads, as the app's own list requests.
const LIST_FILE_MAX: u64 = 1024 * 1024;
/// Telegram shows at most 200 characters of a button's answer.
const TOAST_MAX: usize = 200;

/// The list goes on by itself: running, waiting for its next profile, or slowed down.
pub fn is_active(list: Option<&ProfileListView>) -> bool {
    list.is_some_and(|l| {
        matches!(
            l.state,
            ListState::Running | ListState::Waiting | ListState::SlowedDown
        )
    })
}

/// The owner handling the bot runs unless it is given another (TS `OwnerHandler`).
pub struct BotOwner {
    /// Shared with the work that outlives an update (a .txt read opens its list prompt once it is in).
    prompts: Arc<Mutex<Prompts>>,
}

impl BotOwner {
    /// Its prompts live by the bot's clock.
    pub fn new(clock: Arc<dyn BotClock>) -> Self {
        Self {
            prompts: Arc::new(Mutex::new(Prompts::new(move || clock.now()))),
        }
    }
}

fn lock(prompts: &Mutex<Prompts>) -> MutexGuard<'_, Prompts> {
    prompts.lock().unwrap_or_else(|e| e.into_inner())
}

/// A message to the chat, nobody waiting for it.
fn say(bot: &BotLink, chat_id: i64, text: impl Into<String>) {
    drop(bot.send(chat_id, text, SendOpts::default()));
}

/// Runs work without holding up the poll loop or `stop()`; a failure (or a panic) is logged as `<what> failed: …`.
fn detach(
    bot: &BotLink,
    what: String,
    work: impl Future<Output = Result<(), String>> + Send + 'static,
) {
    let bot = bot.clone();
    tokio::spawn(async move {
        let err = match AssertUnwindSafe(work).catch_unwind().await {
            Ok(Ok(())) => return,
            Ok(Err(err)) => err,
            Err(panic) => panic_message(&*panic),
        };
        bot.log(&format!("{what} failed: {err}"));
    });
}

/// Stops the app's list; done whenever the list has stopped, which may take a while.
fn stop_list(bot: &BotLink) {
    detach(bot, "stopping the list".into(), {
        let bot = bot.clone();
        async move {
            bot.app().stop_list().await;
            Ok(())
        }
    });
}

#[async_trait]
impl OwnerHandler for BotOwner {
    async fn handle(&mut self, update: OwnerUpdate, bot: &BotLink) -> Result<(), HandleError> {
        let message = match update {
            OwnerUpdate::Press {
                id,
                chat_id,
                message_id,
                data,
            } => {
                self.on_press(&id, chat_id, message_id, &data, bot).await;
                return Ok(());
            }
            OwnerUpdate::Message(message) => message,
        };
        let chat_id = message.chat.id;
        match read_intent(&message) {
            Intent::Command { name } => self.command(chat_id, name, bot).await,
            Intent::Profile { name } => self.open_profile(chat_id, &name, bot).await,
            Intent::Names { names } => match list_names(&names) {
                Err(error) => say(bot, chat_id, error),
                Ok(names) => {
                    open_list(
                        &self.prompts,
                        chat_id,
                        "Telegram list",
                        names,
                        Vec::new(),
                        bot,
                    )
                    .await
                }
            },
            Intent::Links { urls, saved } => start_links(chat_id, &urls, saved, bot),
            Intent::Document {
                file_id,
                file_name,
                size,
            } => {
                let what = format!("reading {file_name}");
                let work = read_list(
                    self.prompts.clone(),
                    chat_id,
                    file_id,
                    file_name,
                    size,
                    bot.clone(),
                );
                detach(bot, what, work);
            }
            Intent::OtherFile => say(bot, chat_id, SEND_SOMETHING),
            Intent::Unknown => say(bot, chat_id, HELP),
        }
        Ok(())
    }
}

impl BotOwner {
    async fn command(&self, chat_id: i64, name: Command, bot: &BotLink) {
        match name {
            Command::Start | Command::Help => say(bot, chat_id, HELP),
            Command::Status => {
                let info = bot.app().info().await;
                if bot.is_stopped() {
                    return;
                }
                let running = bot.running_jobs();
                let jobs: Vec<LabeledJob> = running
                    .iter()
                    .map(|(label, job)| LabeledJob { label, job })
                    .collect();
                let list = bot.app().list();
                let text = status_text(&StatusInfo {
                    version: &info.version,
                    instagram: &info.instagram,
                    jobs: &jobs,
                    list: list.as_ref(),
                });
                say(bot, chat_id, text);
            }
            Command::Stop => {
                let running = bot.running_jobs();
                let jobs: Vec<LabeledJob> = running
                    .iter()
                    .map(|(label, job)| LabeledJob { label, job })
                    .collect();
                match stop_keyboard(&jobs, is_active(bot.app().list().as_ref())) {
                    Some(keyboard) => drop(bot.send(
                        chat_id,
                        STOP_WHAT,
                        SendOpts {
                            keyboard: Some(keyboard),
                            reply_to: None,
                        },
                    )),
                    None => say(bot, chat_id, NOTHING_RUNNING),
                }
            }
            Command::List => {
                if !show_list(chat_id, bot) {
                    say(bot, chat_id, NO_LIST);
                }
            }
        }
    }

    async fn open_profile(&self, chat_id: i64, name: &str, bot: &BotLink) {
        let instagram = bot.app().info().await.instagram;
        if bot.is_stopped() {
            return;
        }
        let save = bot.app().defaults().save;
        let prompt = Prompt::Profile(lock(&self.prompts).open_profile(
            name,
            &save,
            instagram.signed_in,
            instagram.username.as_deref(),
        ));
        send_prompt(chat_id, &prompt, bot);
    }

    /// Every press is answered, so the phone stops waiting; with a toast only when it is refused or fails.
    async fn on_press(&self, id: &str, chat_id: i64, message_id: i64, data: &str, bot: &BotLink) {
        // a panic fails the press as an error does: its words are the toast
        let pressed = AssertUnwindSafe(self.pressed(chat_id, message_id, data, bot))
            .catch_unwind()
            .await
            .unwrap_or_else(|panic| Err(panic_message(&*panic)));
        let toast = match pressed {
            Ok(toast) => toast,
            Err(err) => {
                let toast = bot.scrub(&err);
                bot.log(&format!("button {data} failed: {toast}"));
                Some(toast)
            }
        };
        if bot.is_stopped() {
            return;
        }
        let toast = toast.map(|t| clip(&t, TOAST_MAX));
        let answered = bot
            .api()
            .answer_callback_query(id, toast.as_deref(), Some(&bot.cancel()))
            .await;
        if let Err(err) = answered
            && !bot.is_stopped()
        {
            bot.log(&format!("could not answer a button: {err}"));
        }
    }

    /// What a button does; the toast when it is refused, or why it failed.
    async fn pressed(
        &self,
        chat_id: i64,
        message_id: i64,
        data: &str,
        bot: &BotLink,
    ) -> Result<Option<String>, String> {
        if data.starts_with("p:") {
            return self.press_prompt(chat_id, message_id, data, bot).await;
        }
        if let Some(job_id) = data.strip_prefix("s:") {
            bot.app().cancel_job(job_id);
            return Ok(None);
        }
        Ok(match data {
            "sa" => {
                for (_, job) in bot.running_jobs() {
                    bot.app().cancel_job(&job.id);
                }
                if is_active(bot.app().list().as_ref()) {
                    stop_list(bot);
                }
                None
            }
            "sl" => {
                stop_list(bot);
                None
            }
            "lc" => bot.app().continue_list().await.err(),
            "lx" => bot.app().close_list().await.err(),
            "lv" => (!show_list(chat_id, bot)).then(|| NO_LIST.to_string()),
            _ => Some(EXPIRED.to_string()),
        })
    }

    async fn press_prompt(
        &self,
        chat_id: i64,
        message_id: i64,
        data: &str,
        bot: &BotLink,
    ) -> Result<Option<String>, String> {
        let out = lock(&self.prompts).press(data);
        match out {
            PressOutcome::Expired => Ok(Some(EXPIRED.to_string())),
            PressOutcome::Refused { toast } => Ok(Some(toast)),
            PressOutcome::Changed(prompt) => {
                drop(bot.edit(
                    chat_id,
                    message_id,
                    prompt_text(&prompt),
                    Some(prompt_keyboard(&prompt)),
                    true,
                ));
                Ok(None)
            }
            PressOutcome::Cancel(_) => {
                drop(bot.edit(chat_id, message_id, CANCELLED, None, true));
                Ok(None)
            }
            PressOutcome::Start(Prompt::Profile(p)) => {
                start_profile(chat_id, message_id, &p, bot)?;
                Ok(None)
            }
            PressOutcome::Start(Prompt::List(p)) => {
                start_list(chat_id, message_id, p, bot).await;
                Ok(None)
            }
        }
    }
}

fn send_prompt(chat_id: i64, prompt: &Prompt, bot: &BotLink) {
    drop(bot.send(
        chat_id,
        prompt_text(prompt),
        SendOpts {
            keyboard: Some(prompt_keyboard(prompt)),
            reply_to: None,
        },
    ));
}

async fn open_list(
    prompts: &Mutex<Prompts>,
    chat_id: i64,
    list_name: &str,
    usernames: Vec<String>,
    skipped: Vec<String>,
    bot: &BotLink,
) {
    let instagram = bot.app().info().await.instagram;
    if bot.is_stopped() {
        return;
    }
    let defaults = bot.app().defaults();
    let prompt = Prompt::List(lock(prompts).open_list(
        list_name,
        usernames,
        skipped,
        &defaults.save,
        defaults.wait,
        instagram.signed_in,
        instagram.username.as_deref(),
    ));
    send_prompt(chat_id, &prompt, bot);
}

/// `name` without a `.txt` at its end (any case).
fn without_txt(name: &str) -> &str {
    let cut = name.len().saturating_sub(4);
    match name.get(cut..) {
        Some(end) if name.len() >= 4 && end.eq_ignore_ascii_case(".txt") => &name[..cut],
        _ => name,
    }
}

/// A .txt of profiles, read as the app reads its own lists.
async fn read_list(
    prompts: Arc<Mutex<Prompts>>,
    chat_id: i64,
    file_id: String,
    file_name: String,
    size: Option<u64>,
    bot: BotLink,
) -> Result<(), String> {
    if size.is_some_and(|size| size > LIST_FILE_MAX) {
        say(&bot, chat_id, LIST_TOO_LARGE);
        return Ok(());
    }
    let cancel = bot.cancel();
    let downloaded = tokio::select! {
        downloaded = bot.api().download_document(&file_id, LIST_FILE_MAX) => downloaded,
        // the bot stopped meanwhile
        _ = cancel.cancelled() => return Ok(()),
    };
    let bytes = match downloaded {
        Ok(bytes) => bytes,
        Err(err) => {
            if bot.is_stopped() {
                return Ok(());
            }
            let too_large = err.kind == TelegramErrorKind::TooLarge;
            if !too_large {
                bot.log(&format!("could not get {file_name}: {err}"));
            }
            say(
                &bot,
                chat_id,
                if too_large {
                    LIST_TOO_LARGE
                } else {
                    FILE_NOT_RECEIVED
                },
            );
            return Ok(());
        }
    };
    if bot.is_stopped() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&bytes);
    let parsed = parse_profile_list(text.strip_prefix('\u{feff}').unwrap_or(&text));
    // no names, or more than a list holds: the app's own words
    let names = match list_names(&parsed.usernames) {
        Ok(names) => names,
        Err(error) => {
            say(&bot, chat_id, error);
            return Ok(());
        }
    };
    let skipped = parsed.invalid.into_iter().map(|line| line.text).collect();
    open_list(
        &prompts,
        chat_id,
        without_txt(&file_name),
        names,
        skipped,
        &bot,
    )
    .await;
    Ok(())
}

fn start_links(chat_id: i64, urls: &[String], saved: usize, bot: &BotLink) {
    if saved > 0 {
        say(bot, chat_id, SAVED_REFUSED);
    }
    for url in urls {
        match bot.app().create_job(JobRequest::url(url)) {
            Err(err) => say(bot, chat_id, not_started_text(url, &bot.scrub(&err))),
            Ok(job) => {
                let label = job_label(&job.url, job.kind);
                bot.follow_job(chat_id, job, label, None);
            }
        }
    }
}

/// Sends the list message anew; it becomes the one the bot follows. False when there is no list.
fn show_list(chat_id: i64, bot: &BotLink) -> bool {
    let Some(list) = bot.app().list() else {
        return false;
    };
    let sent = bot.send(
        chat_id,
        list_text(&list, bot.now()),
        SendOpts {
            keyboard: Some(list_keyboard(&list)),
            reply_to: None,
        },
    );
    let task = bot.clone();
    detach(bot, "showing the list".into(), async move {
        let Some(message_id) = sent.await else {
            return Ok(());
        };
        if task.is_stopped() {
            return Ok(());
        }
        let active = is_active(task.app().list().as_ref());
        task.list_opened(chat_id, message_id, active);
        Ok(())
    });
    true
}

/// The profile backup; the prompt message becomes the job's message.
fn start_profile(
    chat_id: i64,
    message_id: i64,
    p: &ProfilePrompt,
    bot: &BotLink,
) -> Result<(), String> {
    let job = bot.app().create_job(JobRequest {
        url: profile_url(&p.name),
        options: Some(save_job_options(&effective_save_options(
            &p.options,
            p.signed_in,
        ))),
        ..JobRequest::default()
    })?;
    let label = job_label(&job.url, job.kind);
    bot.follow_job(chat_id, job, label, Some(message_id));
    Ok(())
}

/// The profile list; the prompt message becomes the list message, or says why the list didn't start.
async fn start_list(chat_id: i64, message_id: i64, p: ListPrompt, bot: &BotLink) {
    let result = bot
        .app()
        .start_list(ListStart {
            name: p.list_name,
            usernames: p.usernames,
            options: effective_save_options(&p.options, p.signed_in),
            wait: p.wait,
        })
        .await;
    if bot.is_stopped() {
        return;
    }
    if let Err(error) = result {
        let keyboard = (error == UNFINISHED).then(show_list_keyboard);
        drop(bot.edit(chat_id, message_id, error, keyboard, true));
        return;
    }
    let Some(list) = bot.app().list() else {
        return;
    };
    bot.list_opened(chat_id, message_id, is_active(Some(&list)));
    drop(bot.edit(
        chat_id,
        message_id,
        list_text(&list, bot.now()),
        Some(list_keyboard(&list)),
        true,
    ));
}
