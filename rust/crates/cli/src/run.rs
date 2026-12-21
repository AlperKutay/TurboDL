//! One `turbodl` command line, run (TS `cli/main.ts`): what the process hands it, and the exit code it ends with. It
//! never panics on the app's answers and never exits the process itself.
//!
//! - Jobs are followed together through their event streams. The first Ctrl+C cancels them and keeps following to
//!   their ends; a second gives up at once (130). A stream that closes before its job's end is followed again once,
//!   on the port `api.json` names within 5 s (a port change in the app's Settings), except for `posts`, whose stream
//!   holds no replay of the posts sent while it was cut.
//! - A profile list (`get --from-file`) is read every 2 s, a line per profile as it ends; Ctrl+C stops the list (the
//!   app keeps it, to continue).
//! - `telegram …` changes the app's bot through the API; the token is read as a secret and never printed. `token`
//!   waits up to 15 s while the bot connects; `pair` waits for the chat with no limit. Ctrl+C ends either (130).

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::try_join_all;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use turbodl_core::api::{ListOptions, ListRequest};
use turbodl_core::instagram::json::js_trim;
use turbodl_core::instagram::options::JobOptions;
use turbodl_core::instagram::profile_info::ProfileInfo;
use turbodl_core::instagram::profile_list::{
    ListRowState, ListState, PROFILE_LIST_MAX, ProfileListView, parse_profile_list,
};
use turbodl_core::jobs::model::{Job, JobRequest};
use turbodl_core::telegram::types::{PAIRING_MS, TelegramState, TelegramStatus};

use crate::args::{
    Command, InstagramAction, JobsCommand, ListCommand, TelegramAction, help, parse_args,
};
use crate::client::{ApiClient, ApiError, Pinger, TelegramPairingAnswer};
use crate::discover::{CONNECT_TIMEOUT_MS, ConnectDeps, Connection, Ping, connect, read_api_file};
use crate::exit::{EXIT, JobEnd, combine_exit, exit_code_of_end, list_exit_code};
use crate::output::{Output, OutputOptions, js_prefix};
use crate::seams::{Clock, Interrupts, Listening, ReadFile, ReadSecret, Spawn};
use crate::secret::SecretError;
use crate::wire::Received;

/// What the command needs from the process it runs in. Nothing has a default: a test names every part of the world
/// the command touches.
pub struct Cli {
    pub argv: Vec<String>,
    /// The folder relative paths are read against.
    pub cwd: PathBuf,
    pub stdout: Box<dyn Write + Send>,
    pub stderr: Box<dyn Write + Send>,
    /// stderr is a terminal.
    pub tty: bool,
    /// The terminal's width, when it says.
    pub columns: Option<usize>,
    /// Printed by `--version`.
    pub version: String,
    /// The app's data folder, which holds `api.json`.
    pub user_data: PathBuf,
    /// Starts the app when it isn't running.
    pub spawn: Box<Spawn>,
    pub clock: Arc<dyn Clock>,
    pub interrupts: Interrupts,
    /// Reads a `--from-file` list.
    pub read_file: Box<ReadFile>,
    /// Reads the bot token; None: the command can't ask for one.
    pub read_secret: Option<Arc<ReadSecret>>,
}

const QUIT: &str = "TurboDL quit.";
const NO_PROFILE_READS: &str = "This TurboDL can't read profiles. Update TurboDL.";
/// How long a cut stream waits for api.json to name an app that answers: a port change cuts streams, then rewrites
/// the file.
const RECONNECT_MS: u64 = 5000;
const POLL_MS: u64 = 250;
/// How often a followed profile list is read.
const LIST_POLL_MS: u64 = 2000;
/// The most characters the API takes for a list's name.
const LIST_NAME_MAX: usize = 255;
/// How long a command that ends waits for the cancels and the stop it sent on their own.
const SETTLE_MS: u64 = 1000;
/// How often the Telegram bot is read while a token connects, and how long that is waited for.
const TELEGRAM_CONNECT_POLL_MS: u64 = 500;
const TELEGRAM_CONNECT_MAX_MS: u64 = 15_000;
/// How often it is read while a pairing waits.
const TELEGRAM_PAIR_POLL_MS: u64 = 2000;

/// Why a command stopped short: the API (exit 5) or anything else (exit 1).
enum Failure {
    Api(ApiError),
    Other(String),
}

impl From<ApiError> for Failure {
    fn from(err: ApiError) -> Self {
        Self::Api(err)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What a connected command works with.
struct Ctx {
    out: Arc<Output>,
    dir: PathBuf,
    clock: Arc<dyn Clock>,
    interrupts: Interrupts,
    /// Replaced when a followed stream finds the app on another port.
    client: Mutex<ApiClient>,
    pinger: Arc<Pinger>,
    /// Cancels sent on their own, which the command lets finish (briefly) before it ends.
    sends: Mutex<Vec<JoinHandle<()>>>,
    read_secret: Option<Arc<ReadSecret>>,
}

impl Ctx {
    /// Waits, at most [`SETTLE_MS`], for the cancels still on their way: a command that gives up at a second Ctrl+C
    /// must not end the process under a cancel the first one sent (the TS ended only once its requests were done).
    async fn settle(&self) {
        let sends = std::mem::take(&mut *lock(&self.sends));
        let _ = tokio::time::timeout(
            Duration::from_millis(SETTLE_MS),
            futures_util::future::join_all(sends),
        )
        .await;
    }

    fn client(&self) -> ApiClient {
        lock(&self.client).clone()
    }

    fn set_client(&self, c: Connection) {
        *lock(&self.client) = ApiClient::new(c);
    }
}

/// The app named by api.json once it answers, within 5 s; no new start. None at once when `gave_up()`.
async fn find_app(ctx: &Ctx, gave_up: impl Fn() -> bool) -> Option<Connection> {
    let start = ctx.clock.now();
    loop {
        if let Some(file) = read_api_file(&ctx.dir)
            && let Some(port) = file.port
        {
            let c = Connection {
                port,
                token: file.token,
            };
            if ctx.pinger.ping(&c).await {
                return Some(c);
            }
        }
        if gave_up() || ctx.clock.now().saturating_sub(start) >= RECONNECT_MS {
            return None;
        }
        ctx.clock.sleep(POLL_MS).await;
    }
}

// --- following jobs ---

struct Followed {
    id: String,
    /// This command cancelled it (Ctrl+C).
    cancelled_here: bool,
}

#[derive(Default)]
struct Following {
    followed: Vec<Followed>,
    presses: u32,
    quit_shown: bool,
}

/// How a followed stream ended.
enum StreamEnd {
    /// The job at its `end`.
    Ended(JobEnd),
    /// The stream closed first.
    Closed,
    /// The app doesn't know the job.
    Unknown,
}

/// Cancels a followed job; the cancel is sent on its own, as the TS sends it without waiting.
fn send_cancel(ctx: &Ctx, f: &mut Followed) {
    f.cancelled_here = true;
    let client = ctx.client();
    let id = f.id.clone();
    let send = tokio::spawn(async move {
        let _ = client.cancel(&id).await;
    });
    lock(&ctx.sends).push(send);
}

/// Follows jobs to their end together; Ctrl+C cancels them, a second Ctrl+C gives up at once. A stream that closes
/// before the end is followed again once, on the port api.json names, unless `reconnects` is false.
struct Follower {
    ctx: Arc<Ctx>,
    reconnects: bool,
    state: Arc<Mutex<Following>>,
    /// A second Ctrl+C, or the command is over.
    stop: CancellationToken,
    _listening: Listening,
}

impl Follower {
    fn new(ctx: Arc<Ctx>, reconnects: bool) -> Self {
        let state = Arc::new(Mutex::new(Following::default()));
        let stop = CancellationToken::new();
        let listening = ctx.interrupts.on({
            let (ctx, state, stop) = (ctx.clone(), state.clone(), stop.clone());
            move || {
                let mut s = lock(&state);
                s.presses += 1;
                if s.presses == 1 {
                    for f in &mut s.followed {
                        send_cancel(&ctx, f);
                    }
                } else {
                    stop.cancel();
                }
            }
        });
        Self {
            ctx,
            reconnects,
            state,
            stop,
            _listening: listening,
        }
    }

    /// Ctrl+C was pressed.
    fn interrupted(&self) -> bool {
        lock(&self.state).presses > 0
    }

    /// Follows one more job; after a Ctrl+C it is cancelled at once.
    fn add(&self, id: &str) {
        let mut s = lock(&self.state);
        if s.followed.iter().any(|f| f.id == id) {
            return;
        }
        s.followed.push(Followed {
            id: id.to_string(),
            cancelled_here: false,
        });
        if s.presses > 0
            && let Some(f) = s.followed.last_mut()
        {
            send_cancel(&self.ctx, f);
        }
    }

    fn cancelled_here(&self, id: &str) -> bool {
        lock(&self.state)
            .followed
            .iter()
            .any(|f| f.id == id && f.cancelled_here)
    }

    /// The combined exit code once every job ended, or 130 at a second Ctrl+C.
    async fn run(&self) -> Result<i32, Failure> {
        let ids: Vec<String> = lock(&self.state)
            .followed
            .iter()
            .map(|f| f.id.clone())
            .collect();
        if ids.is_empty() {
            return Ok(if self.interrupted() {
                EXIT.interrupted
            } else {
                EXIT.ok
            });
        }
        let all = try_join_all(ids.iter().map(|id| self.one(id)));
        tokio::select! {
            biased;
            () = self.stop.cancelled() => Ok(EXIT.interrupted),
            codes = all => Ok(combine_exit(&codes?)),
        }
    }

    async fn one(&self, id: &str) -> Result<i32, Failure> {
        let mut end = self.stream(id).await?;
        if let StreamEnd::Unknown = end {
            self.ctx.out.error(&format!("No job {id}."));
            return Ok(EXIT.failed);
        }
        if let StreamEnd::Closed = end
            && !self.stop.is_cancelled()
            && self.reconnects
        {
            // once: the app may have moved to another port; the stream replays the job first
            if let Some(c) = find_app(&self.ctx, || self.stop.is_cancelled()).await {
                self.ctx.set_client(c);
                // a Ctrl+C while the stream was cut sent its cancel to the old port
                {
                    let mut s = lock(&self.state);
                    if let Some(f) = s.followed.iter_mut().find(|f| f.id == id)
                        && f.cancelled_here
                    {
                        send_cancel(&self.ctx, f);
                    }
                }
                end = self.stream(id).await?;
            }
        }
        if let StreamEnd::Ended(job) = end {
            return Ok(exit_code_of_end(&job, self.cancelled_here(id)));
        }
        if !self.stop.is_cancelled() {
            let first = !std::mem::replace(&mut lock(&self.state).quit_shown, true);
            if first {
                self.ctx.out.error(QUIT);
            }
        }
        Ok(EXIT.unreachable)
    }

    async fn stream(&self, id: &str) -> Result<StreamEnd, Failure> {
        let mut events = match self.ctx.client().events(id).await {
            Ok(events) => events,
            Err(err) if err.status == 404 => return Ok(StreamEnd::Unknown),
            Err(_) => return Ok(StreamEnd::Closed),
        };
        while let Some(line) = events.next().await.map_err(Failure::Other)? {
            if self.stop.is_cancelled() {
                return Ok(StreamEnd::Closed);
            }
            self.ctx.out.event(&line);
            if let Some(end) = line.end {
                return Ok(StreamEnd::Ended(end));
            }
        }
        Ok(StreamEnd::Closed)
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        // lets go of every stream still followed
        self.stop.cancel();
    }
}

// --- following a profile list ---

/// The list as one read found it.
enum ListRead {
    /// The app's list; None when there is none (closed in the app).
    List(Option<Received<ProfileListView>>),
    /// The app is gone and api.json names none that answers.
    Quit,
}

type StopAnswer = Option<Received<ProfileListView>>;

#[derive(Default)]
struct Listing {
    presses: u32,
    /// The app has the list: a Ctrl+C now stops it.
    started: bool,
    /// A Ctrl+C sent the stop.
    stop_sent: bool,
    /// The stop's answer: the list as it stopped, or None when the stop didn't get through.
    stopping: Option<JoinHandle<StopAnswer>>,
    /// Ends the wait between two reads early.
    pausing: Option<CancellationToken>,
}

/// Sends the stop once; its answer is awaited later.
fn send_stop(ctx: &Ctx, s: &mut Listing) {
    if s.stop_sent {
        return;
    }
    s.stop_sent = true;
    let client = ctx.client();
    s.stopping = Some(tokio::spawn(async move {
        client.stop_list().await.ok().flatten()
    }));
}

/// Follows the profile list this command starts until it no longer goes on by itself, a line per profile as it
/// ends. Ctrl+C stops the list (the app keeps it, to continue), a second Ctrl+C gives up at once. A list read that
/// finds the app gone looks for it again once, on the port api.json names.
struct ListFollower {
    ctx: Arc<Ctx>,
    state: Arc<Mutex<Listing>>,
    give_up: CancellationToken,
    _listening: Listening,
}

impl ListFollower {
    fn new(ctx: Arc<Ctx>) -> Self {
        let state = Arc::new(Mutex::new(Listing::default()));
        let give_up = CancellationToken::new();
        let listening = ctx.interrupts.on({
            let (ctx, state, give_up) = (ctx.clone(), state.clone(), give_up.clone());
            move || {
                let mut s = lock(&state);
                s.presses += 1;
                if s.presses > 1 {
                    give_up.cancel();
                    return;
                }
                if s.started {
                    send_stop(&ctx, &mut s);
                }
                if let Some(pausing) = &s.pausing {
                    pausing.cancel();
                }
            }
        });
        Self {
            ctx,
            state,
            give_up,
            _listening: listening,
        }
    }

    /// The exit code once the list stopped going on, or 130 at a second Ctrl+C.
    async fn run(&self, request: ListRequest) -> Result<i32, Failure> {
        let code = tokio::select! {
            biased;
            () = self.give_up.cancelled() => Ok(EXIT.interrupted),
            code = self.follow(request) => code,
        };
        // a stop on its way when the command gave up: let it finish, briefly
        let stopping = lock(&self.state).stopping.take();
        if let Some(stopping) = stopping {
            let _ = tokio::time::timeout(Duration::from_millis(SETTLE_MS), stopping).await;
        }
        code
    }

    async fn follow(&self, request: ListRequest) -> Result<i32, Failure> {
        let out = &self.ctx.out;
        let mut list = match self.ctx.client().start_list(&request).await {
            Ok(list) => ListRead::List(list),
            // 409: another list is unfinished; 400: the app won't start this one (e.g. tagged posts only, signed out)
            Err(err) if err.status == 409 => {
                out.error(&err.message);
                return Ok(EXIT.failed);
            }
            Err(err) if err.status == 400 => {
                out.error(&format!("TurboDL refused the list: {}", err.message));
                return Ok(EXIT.usage);
            }
            Err(err) => return Err(err.into()),
        };
        {
            let mut s = lock(&self.state);
            s.started = true;
            if s.presses > 0 {
                send_stop(&self.ctx, &mut s);
            }
        }
        let mut printed: HashSet<String> = HashSet::new();
        let mut stop_answered = false;
        loop {
            let view = match &list {
                ListRead::Quit => {
                    out.error(QUIT);
                    return Ok(EXIT.unreachable);
                }
                ListRead::List(None) => {
                    out.error("The list was closed in TurboDL.");
                    return Ok(EXIT.stopped);
                }
                ListRead::List(Some(view)) => view,
            };
            for row in view.rows() {
                let ended = matches!(
                    row.value.state,
                    ListRowState::Done | ListRowState::Skipped | ListRowState::Failed
                );
                if ended && printed.insert(row.value.username.clone()) {
                    out.list_row(&row);
                }
            }
            if !matches!(
                view.value.state,
                ListState::Running | ListState::Waiting | ListState::SlowedDown
            ) {
                out.list_end(view);
                let stopped_here = lock(&self.state).stop_sent;
                return Ok(list_exit_code(&view.value, stopped_here));
            }
            if let Some(stopping) = self.stop_to_answer(&mut stop_answered) {
                let stopped = match stopping {
                    Some(handle) => handle.await.ok().flatten(),
                    None => None,
                };
                list = match stopped {
                    Some(view) => ListRead::List(Some(view)),
                    None => self.read().await?,
                };
                continue;
            }
            self.pause().await;
            // a Ctrl+C during the wait: the stop's answer comes next
            if lock(&self.state).stop_sent && !stop_answered {
                continue;
            }
            list = self.read().await?;
        }
    }

    /// The stop a Ctrl+C sent, once, when its answer hasn't been read yet.
    fn stop_to_answer(&self, answered: &mut bool) -> Option<Option<JoinHandle<StopAnswer>>> {
        let mut s = lock(&self.state);
        if !s.stop_sent || *answered {
            return None;
        }
        *answered = true;
        Some(s.stopping.take())
    }

    /// The wait between two reads of the list; a Ctrl+C ends it.
    async fn pause(&self) {
        let pausing = CancellationToken::new();
        lock(&self.state).pausing = Some(pausing.clone());
        tokio::select! {
            () = self.ctx.clock.sleep(LIST_POLL_MS) => {}
            () = pausing.cancelled() => {}
        }
        lock(&self.state).pausing = None;
    }

    /// The app's list; Quit when the app is gone and api.json names none that answers.
    async fn read(&self) -> Result<ListRead, Failure> {
        match self.ctx.client().current_list().await {
            Ok(list) => return Ok(ListRead::List(list)),
            Err(err) if err.status != 0 => return Err(err.into()),
            Err(_) => {}
        }
        // once: the app may have moved to another port
        let Some(c) = find_app(&self.ctx, || self.give_up.is_cancelled()).await else {
            return Ok(ListRead::Quit);
        };
        self.ctx.set_client(c);
        // a Ctrl+C while the app was away sent its stop to the old port
        let pressed = lock(&self.state).presses > 0;
        if pressed {
            let _ = self.ctx.client().stop_list().await;
        }
        match self.ctx.client().current_list().await {
            Ok(list) => Ok(ListRead::List(list)),
            Err(err) if err.status == 0 => Ok(ListRead::Quit),
            Err(err) => Err(err.into()),
        }
    }
}

// --- the commands ---

/// `1000` as `toLocaleString("en-US")` writes it: `1,000`.
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// The file's profiles, or the exit code once it said why there are none to back up; lines that aren't profiles
/// are warned about.
fn read_profiles(read_file: &ReadFile, out: &Output, file: &Path) -> Result<Vec<String>, i32> {
    let Ok(text) = read_file(file) else {
        out.error(&format!("Couldn't read {}.", file.display()));
        return Err(EXIT.usage);
    };
    let list = parse_profile_list(&text);
    for line in &list.invalid {
        out.warning(&format!(
            "Line {} isn't a profile: {}",
            line.line, line.text
        ));
    }
    if list.too_many {
        out.error(&format!(
            "A list can hold at most {} profiles.",
            grouped(PROFILE_LIST_MAX)
        ));
        return Err(EXIT.usage);
    }
    if list.usernames.is_empty() {
        out.error("The file holds no profiles.");
        return Err(EXIT.usage);
    }
    Ok(list.usernames)
}

/// What starts the list: every option spelled out, and the file's name for the app's panel.
fn list_request(cmd: &ListCommand, profiles: Vec<String>) -> ListRequest {
    let o = cmd.options;
    let name = cmd
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    ListRequest {
        profiles,
        options: Some(ListOptions {
            posts: Some(o.posts),
            highlights: Some(o.highlights),
            tagged: Some(o.tagged),
            photos: Some(o.photos),
            videos: Some(o.videos),
        }),
        wait: Some(cmd.wait),
        name: Some(js_prefix(&name, LIST_NAME_MAX).to_string()),
    }
}

fn request_for(cmd: &JobsCommand, url: &str) -> JobRequest {
    JobRequest {
        url: url.to_string(),
        dir: cmd.dir.clone(),
        name: cmd.name.clone(),
        options: (cmd.options != JobOptions::default()).then(|| cmd.options.clone()),
    }
}

/// One job per link, in order; a refused link cancels the jobs already made and gives the exit code instead.
async fn create_jobs(
    ctx: &Ctx,
    cmd: &JobsCommand,
    follower: Option<&Follower>,
) -> Result<Vec<Received<Job>>, i32> {
    let mut jobs: Vec<Received<Job>> = Vec::new();
    for url in &cmd.urls {
        if follower.is_some_and(Follower::interrupted) {
            break;
        }
        match ctx.client().create_job(&request_for(cmd, url)).await {
            Ok(job) => {
                if let Some(f) = follower {
                    f.add(&job.value.id);
                }
                jobs.push(job);
            }
            Err(err) => {
                let client = ctx.client();
                futures_util::future::join_all(jobs.iter().map(|j| client.cancel(&j.value.id)))
                    .await;
                let refused = err.status == 400;
                ctx.out.error(&if refused {
                    format!("TurboDL refused {url}: {}", err.message)
                } else {
                    err.message
                });
                return Err(if refused {
                    EXIT.usage
                } else {
                    EXIT.unreachable
                });
            }
        }
    }
    Ok(jobs)
}

/// Starts the links' jobs and follows them.
async fn get(ctx: &Arc<Ctx>, cmd: &JobsCommand, reconnects: bool) -> Result<i32, Failure> {
    let follower = Follower::new(ctx.clone(), reconnects);
    if let Err(code) = create_jobs(ctx, cmd, Some(&follower)).await {
        return Ok(code);
    }
    follower.run().await
}

async fn command(ctx: &Arc<Ctx>, cmd: Command) -> Result<i32, Failure> {
    let out = &ctx.out;
    let client = ctx.client();
    match cmd {
        Command::Get(cmd) => get(ctx, &cmd, true).await,
        Command::Posts {
            url,
            since,
            limit,
            json,
        } => {
            let options = JobOptions {
                posts_only: Some(true),
                since,
                limit,
                ..JobOptions::default()
            };
            let cmd = JobsCommand {
                urls: vec![url],
                dir: None,
                name: None,
                options,
                json,
            };
            // no reconnect: the stream sends only live events after the job's snapshot, so posts sent while it was
            // cut are gone
            get(ctx, &cmd, false).await
        }
        Command::Wait { ids, .. } => {
            let follower = Follower::new(ctx.clone(), true);
            for id in &ids {
                follower.add(id);
            }
            follower.run().await
        }
        Command::Add(cmd) => match create_jobs(ctx, &cmd, None).await {
            Err(code) => Ok(code),
            Ok(jobs) => {
                for job in &jobs {
                    out.added(job);
                }
                Ok(EXIT.ok)
            }
        },
        Command::List { .. } => {
            out.list(&client.jobs().await?);
            Ok(EXIT.ok)
        }
        Command::Status { id, .. } => match client.job(&id).await? {
            Some(job) => {
                out.job(&job);
                Ok(EXIT.ok)
            }
            None => {
                out.error(&format!("No job {id}."));
                Ok(EXIT.failed)
            }
        },
        Command::Cancel { ids, .. } => {
            let mut code = EXIT.ok;
            for id in &ids {
                match client.cancel(id).await? {
                    Some(job) => out.job(&job),
                    None => {
                        out.error(&format!("No job {id}."));
                        code = EXIT.failed;
                    }
                }
            }
            Ok(code)
        }
        Command::Instagram { action, .. } => match action {
            InstagramAction::Login => {
                let result = client.instagram_login().await?;
                out.instagram(&result);
                Ok(if result.signed_in {
                    EXIT.ok
                } else {
                    EXIT.sign_in
                })
            }
            InstagramAction::Logout => {
                client.instagram_logout().await?;
                out.instagram(&turbodl_core::api::InstagramLoginResult {
                    signed_in: false,
                    username: None,
                });
                Ok(EXIT.ok)
            }
            InstagramAction::Status => {
                out.instagram(&client.info().await?.instagram);
                Ok(EXIT.ok)
            }
        },
        Command::InstagramProfile { username, .. } => instagram_profile(ctx, &username).await,
        Command::Telegram { action, json } => telegram(ctx, action, json).await,
        // answered before the app is looked for: reaching here is a mistake of this program, said out loud
        Command::ProfileList(_) | Command::Help | Command::Version => Err(Failure::Other(format!(
            "turbodl can't run {cmd:?} as an app command."
        ))),
    }
}

/// `instagram profile`: the app's answer, its code by its type; something that isn't a profile is a usage mistake.
async fn instagram_profile(ctx: &Ctx, typed: &str) -> Result<i32, Failure> {
    let answer = match ctx.client().instagram_profile(typed).await {
        Ok(answer) => answer,
        Err(err) if err.status == 400 => {
            ctx.out.error(&err.message);
            return Ok(EXIT.usage);
        }
        // an app from before profile reads
        Err(err) if err.status == 404 => {
            ctx.out.error(NO_PROFILE_READS);
            return Ok(EXIT.failed);
        }
        Err(err) => return Err(err.into()),
    };
    ctx.out.profile(&answer);
    Ok(match answer.value {
        ProfileInfo::Profile { .. } => EXIT.ok,
        ProfileInfo::SignedOut => EXIT.sign_in,
        ProfileInfo::RateLimited => EXIT.rate_limited,
        ProfileInfo::Failed { .. } => EXIT.failed,
    })
}

// --- the Telegram bot ---

/// Waits and reads the bot's status until `done` holds of it, the wait ran out (`max_ms`), or Ctrl+C; None on
/// Ctrl+C. `each` sees every status read while the wait goes on.
async fn poll_telegram(
    ctx: &Ctx,
    every: u64,
    done: impl Fn(&TelegramStatus) -> bool,
    max_ms: Option<u64>,
    interrupted: &CancellationToken,
    mut each: impl FnMut(&TelegramStatus),
) -> Result<Option<Received<TelegramStatus>>, Failure> {
    let start = ctx.clock.now();
    loop {
        tokio::select! {
            biased;
            () = interrupted.cancelled() => {}
            () = ctx.clock.sleep(every) => {}
        }
        if interrupted.is_cancelled() {
            return Ok(None);
        }
        let status = ctx.client().telegram().await?;
        let waited = ctx.clock.now().saturating_sub(start);
        if done(&status.value) || max_ms.is_some_and(|max| waited >= max) {
            return Ok(Some(status));
        }
        each(&status.value);
    }
}

/// The token is there but Telegram refused it, or it couldn't be read: no pairing can go through.
fn bad_token(s: &TelegramStatus) -> bool {
    matches!(
        s.state,
        TelegramState::TokenRejected | TelegramState::TokenUnreadable
    )
}

/// `turbodl telegram …`: the token goes only to the app's token route, so nothing here can print it. The app's own
/// refusal (400, "Save the bot token first.") is a failed command, not an unreachable app.
async fn telegram(ctx: &Ctx, action: TelegramAction, json: bool) -> Result<i32, Failure> {
    let interrupted = CancellationToken::new();
    let _listening = ctx.interrupts.on({
        let interrupted = interrupted.clone();
        move || interrupted.cancel()
    });
    match telegram_action(ctx, action, json, &interrupted).await {
        Err(Failure::Api(err)) if err.status == 400 => {
            ctx.out.error(&err.message);
            Ok(EXIT.failed)
        }
        other => other,
    }
}

async fn telegram_action(
    ctx: &Ctx,
    action: TelegramAction,
    json: bool,
    interrupted: &CancellationToken,
) -> Result<i32, Failure> {
    let (out, client) = (&ctx.out, ctx.client());
    let status = match action {
        TelegramAction::Status => client.telegram().await?,
        TelegramAction::On | TelegramAction::Off => {
            client
                .set_telegram_enabled(action == TelegramAction::On)
                .await?
        }
        TelegramAction::Unpair => client.set_telegram_chat(None).await?,
        TelegramAction::Chat(id) => client.set_telegram_chat(Some(id)).await?,
        TelegramAction::Token => return telegram_token(ctx, interrupted).await,
        TelegramAction::Pair => return telegram_pair(ctx, json, interrupted).await,
    };
    out.telegram(&status);
    Ok(EXIT.ok)
}

/// `telegram token`: reads it, sets it, waits while the bot connects (at most 15 s), and exits 0 only once it is
/// connected (so on a fresh profile, where the bot is off until a chat pairs, it exits 1 with a hint).
async fn telegram_token(ctx: &Ctx, interrupted: &CancellationToken) -> Result<i32, Failure> {
    let out = &ctx.out;
    let Some(read_secret) = ctx.read_secret.clone() else {
        out.error("This terminal can't ask for the token. Pipe it on stdin.");
        return Ok(EXIT.usage);
    };
    // a piped token is read to its end: Ctrl+C meanwhile ends the command (on a terminal, it reaches the reader)
    let read = tokio::select! {
        biased;
        () = interrupted.cancelled() => return Ok(EXIT.interrupted),
        read = read_secret("Bot token: ") => read,
    };
    let token = match read {
        Ok(token) => token,
        Err(SecretError::Interrupted) => return Ok(EXIT.interrupted),
        Err(SecretError::Failed(why)) => return Err(Failure::Other(why)),
    };
    let token = js_trim(&token);
    if token.is_empty() {
        out.error("No token given.");
        return Ok(EXIT.usage);
    }
    let mut status = ctx.client().set_telegram_token(Some(token)).await?;
    if status.value.state == TelegramState::Connecting {
        let settled = poll_telegram(
            ctx,
            TELEGRAM_CONNECT_POLL_MS,
            |s| s.state != TelegramState::Connecting,
            Some(TELEGRAM_CONNECT_MAX_MS),
            interrupted,
            |_| {},
        )
        .await?;
        let Some(settled) = settled else {
            return Ok(EXIT.interrupted);
        };
        status = settled;
    }
    out.telegram(&status);
    if status.value.state == TelegramState::Off {
        // on a fresh profile the bot is off until a chat is paired, and pairing turns it on
        out.notice(if status.value.chat_id.is_none() {
            "Token saved. Pair your chat with: turbodl telegram pair"
        } else {
            "Token saved; the bot is off. Turn it on with: turbodl telegram on"
        });
    }
    Ok(if status.value.state == TelegramState::Ok {
        EXIT.ok
    } else {
        EXIT.failed
    })
}

/// `telegram pair`: prints the code, then waits (no limit) until a chat pairs, the token turns out bad, or the code
/// is gone; a conflict or a lost connection may pass.
async fn telegram_pair(
    ctx: &Ctx,
    json: bool,
    interrupted: &CancellationToken,
) -> Result<i32, Failure> {
    let out = &ctx.out;
    let pairing = ctx.client().pair_telegram().await?;
    out.pairing(&pairing);
    // a bot that was off starts for the pairing, so its @name may come only once it has reached Telegram
    let mut named = pairing.bot.is_some();
    let name_arrived = |s: &TelegramStatus| {
        let Some(bot) = s.bot.as_deref().filter(|bot| !bot.is_empty()) else {
            return;
        };
        if named {
            return;
        }
        named = true;
        out.pairing(&TelegramPairingAnswer {
            bot: Some(bot.to_string()),
            ..pairing.clone()
        });
    };
    // the app stamps a successful pairing; a code that is gone without a stamp newer than this code was cancelled (a
    // restart, a new token, the bot turned off, another code) or ran out. A re-pair from the bound chat leaves the id
    // as it was.
    let expires_at = pairing.expires_at;
    let issued_at = expires_at - PAIRING_MS;
    let paired =
        |s: &TelegramStatus| s.paired_at.is_some_and(|at| at >= issued_at) && s.chat_id.is_some();
    let ran_out = || ctx.clock.epoch_ms() >= expires_at;
    let ended = |s: &TelegramStatus| paired(s) || bad_token(s) || s.pairing.is_none() || ran_out();
    let status = poll_telegram(
        ctx,
        TELEGRAM_PAIR_POLL_MS,
        ended,
        None,
        interrupted,
        name_arrived,
    )
    .await?;
    let Some(status) = status else {
        return Ok(EXIT.interrupted);
    };
    if paired(&status.value) {
        if json {
            out.telegram(&status);
        } else if let Some(chat) = status.value.chat_id {
            out.notice(&format!("Paired with chat {chat}."));
        }
        return Ok(EXIT.ok);
    }
    if bad_token(&status.value) {
        out.telegram(&status);
        return Ok(EXIT.failed);
    }
    out.error(if ran_out() {
        "The code ran out."
    } else {
        "The pairing was cancelled."
    });
    Ok(EXIT.failed)
}

/// The parts of the process a connected command uses.
struct World {
    user_data: PathBuf,
    spawn: Box<Spawn>,
    clock: Arc<dyn Clock>,
    interrupts: Interrupts,
    read_file: Box<ReadFile>,
    read_secret: Option<Arc<ReadSecret>>,
}

/// Finds (or starts) the app, then runs the command.
async fn connected(world: World, out: &Arc<Output>, cmd: Command) -> Result<i32, Failure> {
    // a list's file is read before TurboDL is looked for: a file that can't be a list needs no app
    let profiles = match &cmd {
        Command::ProfileList(list) => match read_profiles(&*world.read_file, out, &list.file) {
            Ok(profiles) => profiles,
            Err(code) => return Ok(code),
        },
        _ => Vec::new(),
    };
    let pinger = Arc::new(Pinger::new());
    let ping: Box<Ping> = Box::new({
        let pinger = pinger.clone();
        move |c| {
            let pinger = pinger.clone();
            async move { pinger.ping(&c).await }.boxed()
        }
    });
    let conn = connect(ConnectDeps {
        dir: &world.user_data,
        spawn: &*world.spawn,
        ping: &*ping,
        clock: &*world.clock,
        timeout_ms: CONNECT_TIMEOUT_MS,
    })
    .await;
    let conn = match conn {
        Ok(conn) => conn,
        Err(message) => {
            out.error(&message);
            return Ok(EXIT.unreachable);
        }
    };
    let ctx = Arc::new(Ctx {
        out: out.clone(),
        dir: world.user_data,
        clock: world.clock,
        interrupts: world.interrupts,
        client: Mutex::new(ApiClient::new(conn)),
        pinger,
        sends: Mutex::new(Vec::new()),
        read_secret: world.read_secret,
    });
    let code = match &cmd {
        Command::ProfileList(list) => {
            ListFollower::new(ctx.clone())
                .run(list_request(list, profiles))
                .await
        }
        _ => command(&ctx, cmd).await,
    };
    ctx.settle().await;
    code
}

/// Runs one command line and gives its exit code.
pub async fn run(io: Cli) -> i32 {
    let cmd = parse_args(&io.argv, &io.cwd);
    let json = match &cmd {
        Ok(cmd) => cmd.json(),
        // a usage mistake is told as JSON too when the line asked for JSON
        Err(_) => io.argv.iter().any(|a| a == "--json"),
    };
    let out = Arc::new(Output::new(
        OutputOptions {
            json,
            tty: io.tty,
            columns: io.columns,
        },
        io.stdout,
        io.stderr,
    ));
    let world = World {
        user_data: io.user_data,
        spawn: io.spawn,
        clock: io.clock,
        interrupts: io.interrupts,
        read_file: io.read_file,
        read_secret: io.read_secret,
    };
    let code = match cmd {
        Err(message) => {
            out.error(&message);
            out.write_stderr("Run turbodl --help.\n");
            EXIT.usage
        }
        Ok(Command::Help) => {
            out.write_stdout(&help());
            EXIT.ok
        }
        Ok(Command::Version) => {
            out.write_stdout(&format!("turbodl {}\n", io.version));
            EXIT.ok
        }
        Ok(cmd) => match connected(world, &out, cmd).await {
            Ok(code) => code,
            Err(Failure::Api(err)) => {
                out.error(&err.message);
                EXIT.unreachable
            }
            Err(Failure::Other(message)) => {
                out.error(&message);
                EXIT.failed
            }
        },
    };
    out.close();
    code
}
