//! The command line (TS `cli/args.ts`): every command and option, the `--help` text, and the usage mistakes in the
//! TS words.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use turbodl_core::api::parse_iso_time;
use turbodl_core::instagram::json::Json;
use turbodl_core::instagram::options::{JobOptions, ProfileSaveOptions, TAGGED_AVAILABLE};
use turbodl_core::instagram::profile_list::{DEFAULT_LIST_WAIT, ListWait, wait_problem};

/// One parsed turbodl command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Download the links and wait until they finish.
    Get(JobsCommand),
    /// Queue the links and return at once.
    Add(JobsCommand),
    /// `get --from-file`: back up the profiles a .txt lists, as the app's profile list.
    ProfileList(ListCommand),
    Posts {
        url: String,
        /// As `toISOString` writes it.
        since: Option<String>,
        limit: Option<u32>,
        json: bool,
    },
    List {
        json: bool,
    },
    Status {
        id: String,
        json: bool,
    },
    Wait {
        ids: Vec<String>,
        json: bool,
    },
    Cancel {
        ids: Vec<String>,
        json: bool,
    },
    Instagram {
        action: InstagramAction,
        json: bool,
    },
    /// `instagram profile <name>`: whether a profile is public or private. The name is sent as typed (a name, an
    /// `@name` or a profile link); the app reads the name out of it.
    InstagramProfile {
        username: String,
        json: bool,
    },
    /// `telegram status|token|chat <id>|pair|unpair|on|off`.
    Telegram {
        action: TelegramAction,
        json: bool,
    },
    Help,
    Version,
}

impl Command {
    /// Whether the command prints JSON lines (`--json`).
    pub fn json(&self) -> bool {
        match self {
            Self::Get(c) | Self::Add(c) => c.json,
            Self::ProfileList(c) => c.json,
            Self::Posts { json, .. }
            | Self::List { json }
            | Self::Status { json, .. }
            | Self::Wait { json, .. }
            | Self::Cancel { json, .. }
            | Self::Instagram { json, .. }
            | Self::InstagramProfile { json, .. }
            | Self::Telegram { json, .. } => *json,
            Self::Help | Self::Version => false,
        }
    }
}

/// `get` and `add`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobsCommand {
    pub urls: Vec<String>,
    /// Resolved against the working folder.
    pub dir: Option<String>,
    pub name: Option<String>,
    pub options: JobOptions,
    pub json: bool,
}

/// `get --from-file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListCommand {
    /// Resolved against the working folder.
    pub file: PathBuf,
    pub wait: ListWait,
    /// Every save option spelled out.
    pub options: ProfileSaveOptions,
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstagramAction {
    Login,
    Logout,
    Status,
}

/// What `telegram` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramAction {
    Status,
    Token,
    /// Binds this chat id: a whole number from 1 to 2^53 - 1.
    Chat(u64),
    Pair,
    Unpair,
    On,
    Off,
}

/// The largest chat id JavaScript reads exactly (TS `chatIdProblem`: a safe integer).
const MAX_CHAT_ID: u64 = (1 << 53) - 1;

const TAGGED_LINE: &str =
    "  --tagged               Include the posts the profile is tagged in (needs a sign-in)\n";

/// The `--help` text: every command and option (`--tagged` only while tagged posts are available: `tagged`).
pub fn help_text(tagged: bool) -> String {
    let tagged_line = if tagged { TAGGED_LINE } else { "" };
    format!(
        "Usage: turbodl <command> [options]

Commands:
  get <link...>          Download the links and wait until they finish
  add <link...>          Queue the links and return at once
  posts <link>           List an Instagram profile's or post's posts, saving nothing
  list                   List the jobs
  status <id>            Show one job
  wait <id...>           Wait until the jobs finish
  cancel <id...>         Cancel the jobs
  instagram login        Sign in to Instagram
  instagram logout       Sign out of Instagram
  instagram status       Show the Instagram sign-in state
  instagram profile <name>
                         Show whether a profile is public or private
  telegram status        Show the Telegram bot's state
  telegram token         Set the bot token (typed, or piped on stdin)
  telegram chat <id>     Bind the bot to this chat id
  telegram pair          Show a code to send the bot, and wait until it's paired
  telegram unpair        Unbind the chat
  telegram on|off        Turn the bot on or off
  help                   Show this text

Options (get and add):
  -d, --dir <folder>     Save into this folder
  --name <file>          Name the file (one link only)
  --audio                Download the audio only
  --max-height <px>      Pick a video of at most this height
  --highlights           Include highlights (Instagram profiles)
  --highlights-only      Download only the highlights
  --no-posts             Leave out the profile's own posts (Instagram profiles)
{tagged_line}  --photos-only          Save photos only (Instagram profiles)
  --videos-only          Save videos only (Instagram profiles)
  --collection <name>    Download a Saved collection (repeatable)
  --all-collections      Download every Saved collection

Options (get only):
  --from-file <txt>      Back up the Instagram profiles listed in a .txt, one after another
  --wait <min>-<max>     Minutes to wait between those profiles, at random (default 2-5)

Options (posts):
  --since <time>         Stop at the first post taken at or before this ISO 8601
                         time (up to 3 older posts at the top are still listed)
  --limit <n>            At most this many posts (1 to 100000)

Options (every command):
  --json                 Print JSON instead of text
  -h, --help             Show this text
  -v, --version          Show the version

Exit codes: 0 ok, 1 failed, 2 usage, 3 sign-in needed, 4 rate limited,
5 app unreachable, 6 stopped, 130 interrupted.
"
    )
}

/// The `--help` text of this version.
pub fn help() -> String {
    help_text(TAGGED_AVAILABLE)
}

const VALUE_OPTIONS: [&str; 9] = [
    "-d",
    "--dir",
    "--name",
    "--max-height",
    "--collection",
    "--since",
    "--limit",
    "--from-file",
    "--wait",
];
const FLAG_OPTIONS: [&str; 9] = [
    "--audio",
    "--highlights",
    "--highlights-only",
    "--no-posts",
    "--tagged",
    "--photos-only",
    "--videos-only",
    "--all-collections",
    "--json",
];
const COMMANDS: [&str; 9] = [
    "get",
    "add",
    "list",
    "status",
    "wait",
    "cancel",
    "instagram",
    "posts",
    "telegram",
];
/// The options `posts` takes; the commands after it take `--json` alone.
const FOR_POSTS: [&str; 3] = ["--since", "--limit", "--json"];
/// What a list of profiles has no use for.
const NOT_FOR_LISTS: [&str; 6] = [
    "--dir",
    "--name",
    "--audio",
    "--max-height",
    "--collection",
    "--all-collections",
];

/// The options read off the command line: flags set, and every value given to a value option, in order.
struct Options {
    flags: HashSet<&'static str>,
    values: HashMap<&'static str, Vec<String>>,
}

impl Options {
    fn has(&self, flag: &str) -> bool {
        self.flags.contains(flag)
    }

    /// The last value given to `option` (a repeated option keeps the last).
    fn last(&self, option: &str) -> Option<&str> {
        self.values.get(option)?.last().map(String::as_str)
    }
}

/// An option given that `command` would silently leave out (`get --limit 5` would back up the whole profile), or None.
fn unused_option(command: &str, o: &Options) -> Option<&'static str> {
    let takes = |opt: &str| match command {
        "get" | "add" => !["--since", "--limit"].contains(&opt),
        "posts" => FOR_POSTS.contains(&opt),
        _ => opt == "--json",
    };
    VALUE_OPTIONS
        .iter()
        .filter(|opt| o.values.contains_key(*opt))
        .chain(FLAG_OPTIONS.iter().filter(|flag| o.has(flag)))
        .copied()
        .find(|opt| !takes(opt))
}

/// Why the profile save flags can't go together, or None.
fn save_flags_problem(o: &Options, tagged_available: bool) -> Option<&'static str> {
    if o.has("--highlights") && o.has("--highlights-only") {
        return Some("--highlights and --highlights-only can't both be set");
    }
    if o.has("--photos-only") && o.has("--videos-only") {
        return Some("--photos-only and --videos-only can't both be set");
    }
    if o.has("--tagged") && !tagged_available {
        return Some("--tagged isn't available in this version");
    }
    if o.has("--no-posts")
        && !o.has("--highlights")
        && !o.has("--tagged")
        && !o.has("--highlights-only")
    {
        return Some(if tagged_available {
            "--no-posts needs --highlights or --tagged"
        } else {
            "--no-posts needs --highlights"
        });
    }
    None
}

/// JS `/^[0-9]+$/` (ASCII digits only, as JS `\d`).
fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// JS `/^[1-9]\d*$/`.
fn whole_from_1(text: &str) -> bool {
    digits(text) && !text.starts_with('0')
}

/// `--wait`: "3" or "2-5" minutes; anything else gets the app's own message.
fn parse_wait(text: Option<&str>) -> Result<ListWait, String> {
    let Some(text) = text else {
        return Ok(DEFAULT_LIST_WAIT);
    };
    let (min, max) = text.split_once('-').unwrap_or((text, text));
    let number = |t: &str| {
        if digits(t) {
            t.parse::<f64>().unwrap_or(f64::NAN)
        } else {
            f64::NAN
        }
    };
    let (min, max) = (number(min), number(max));
    match wait_problem(&Json::Number(min), &Json::Number(max)) {
        Some(problem) => Err(problem.to_string()),
        // whole minutes from 0 to 1440 now
        None => Ok(ListWait {
            min: min as u32,
            max: max as u32,
        }),
    }
}

/// Node's `path.resolve(cwd, p)`: `p` joined to `cwd` unless it is absolute itself (on Windows a leading `\\` keeps
/// `cwd`'s drive, and a drive-relative `C:foo` is read in `cwd` when `cwd` is on that drive, else at the drive's root),
/// with `.` and `..` taken away and the system's separators. (Node also reads a drive-relative path in the folder the
/// shell last used on that drive, `%=C:%`; here that drive's root.)
pub fn resolve_path(cwd: &Path, p: &str) -> PathBuf {
    let given = Path::new(p);
    let joined = match given.components().next() {
        Some(Component::Prefix(drive)) if !given.has_root() => {
            let rest: PathBuf = given.components().skip(1).collect();
            let same_drive = matches!(
                cwd.components().next(),
                Some(Component::Prefix(at)) if at.as_os_str().eq_ignore_ascii_case(drive.as_os_str())
            );
            let base = if same_drive {
                cwd.to_path_buf()
            } else {
                PathBuf::from(drive.as_os_str()).join(std::path::MAIN_SEPARATOR_STR)
            };
            base.join(rest)
        }
        _ => cwd.join(p),
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
        }
    }
    out
}

/// `get --from-file`: every save option spelled out from the flags (highlights only when asked, as for one profile).
fn list_command(
    file: &str,
    rest: &[String],
    o: &Options,
    cwd: &Path,
    tagged_available: bool,
    json: bool,
) -> Result<Command, String> {
    if !rest.is_empty() {
        return Err("--from-file can't be combined with links".into());
    }
    if let Some(other) = NOT_FOR_LISTS
        .iter()
        .find(|opt| o.values.contains_key(*opt) || o.has(opt))
    {
        return Err(format!("--from-file can't be combined with {other}"));
    }
    if let Some(problem) = save_flags_problem(o, tagged_available) {
        return Err(problem.into());
    }
    let wait = parse_wait(o.last("--wait"))?;
    let highlights_only = o.has("--highlights-only");
    let options = ProfileSaveOptions {
        posts: !o.has("--no-posts") && !highlights_only,
        highlights: o.has("--highlights") || highlights_only,
        tagged: o.has("--tagged"),
        photos: !o.has("--videos-only"),
        videos: !o.has("--photos-only"),
    };
    Ok(Command::ProfileList(ListCommand {
        file: resolve_path(cwd, file),
        wait,
        options,
        json,
    }))
}

/// Reads the command line with this version's tagged posts ([`TAGGED_AVAILABLE`]).
pub fn parse_args(argv: &[String], cwd: &Path) -> Result<Command, String> {
    parse_args_with(argv, cwd, TAGGED_AVAILABLE)
}

/// Reads the command line; returns the command or the usage mistake. `tagged_available`: whether tagged posts are
/// available; without them `--tagged` is a usage mistake.
pub fn parse_args_with(
    argv: &[String],
    cwd: &Path,
    tagged_available: bool,
) -> Result<Command, String> {
    let mut positional: Vec<String> = Vec::new();
    let mut o = Options {
        flags: HashSet::new(),
        values: HashMap::new(),
    };
    let (mut help, mut version) = (false, false);

    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        i += 1;
        if !arg.starts_with('-') || arg == "-" {
            positional.push(arg.to_string());
            continue;
        }
        if arg == "-h" || arg == "--help" {
            help = true;
            continue;
        }
        if arg == "-v" || arg == "--version" {
            version = true;
            continue;
        }
        let eq = if arg.starts_with("--") {
            arg.find('=')
        } else {
            None
        };
        let opt = eq.map_or(arg, |at| &arg[..at]);
        if let Some(&known) = VALUE_OPTIONS.iter().find(|o| **o == opt) {
            let value = match eq {
                Some(at) => Some(arg[at + 1..].to_string()),
                None if i < argv.len() && !argv[i].starts_with("--") => {
                    i += 1;
                    Some(argv[i - 1].clone())
                }
                None => None,
            };
            let Some(value) = value else {
                return Err(format!("{opt} needs a value"));
            };
            let key = if known == "-d" { "--dir" } else { known };
            o.values.entry(key).or_default().push(value);
        } else if let Some(&flag) = FLAG_OPTIONS.iter().find(|f| **f == opt)
            && eq.is_none()
        {
            o.flags.insert(flag);
        } else {
            return Err(format!("unknown option \"{arg}\""));
        }
    }

    if help {
        return Ok(Command::Help);
    }
    if version {
        return Ok(Command::Version);
    }
    let Some((command, rest)) = positional.split_first() else {
        return Ok(Command::Help);
    };
    if command == "help" {
        return Ok(Command::Help);
    }
    if !COMMANDS.contains(&command.as_str()) {
        return Err(format!("unknown command \"{command}\""));
    }
    if let Some(option) = unused_option(command, &o) {
        return Err(format!("{command} doesn't take {option}"));
    }
    let json = o.has("--json");

    match command.as_str() {
        "posts" => return posts_command(rest, &o, json),
        "list" => return Ok(Command::List { json }),
        "status" => {
            return match rest {
                [id] => Ok(Command::Status {
                    id: id.clone(),
                    json,
                }),
                _ => Err("status needs one job id".into()),
            };
        }
        "wait" | "cancel" => {
            if rest.is_empty() {
                return Err(format!("{command} needs a job id"));
            }
            let ids = rest.to_vec();
            return Ok(if command == "wait" {
                Command::Wait { ids, json }
            } else {
                Command::Cancel { ids, json }
            });
        }
        "instagram" => {
            let action = match rest.first().map(String::as_str) {
                Some("login") => InstagramAction::Login,
                Some("logout") => InstagramAction::Logout,
                Some("status") => InstagramAction::Status,
                Some("profile") => {
                    return match &rest[1..] {
                        [username] => Ok(Command::InstagramProfile {
                            username: username.clone(),
                            json,
                        }),
                        _ => Err("instagram profile needs one name or profile link".into()),
                    };
                }
                _ => return Err("instagram needs login, logout, status or profile".into()),
            };
            return Ok(Command::Instagram { action, json });
        }
        "telegram" => {
            return telegram_command(rest).map(|action| Command::Telegram { action, json });
        }
        _ => {}
    }

    let from_file = o.last("--from-file");
    if from_file.is_some() && command == "add" {
        return Err("--from-file works only with get".into());
    }
    if let Some(file) = from_file {
        return list_command(file, rest, &o, cwd, tagged_available, json);
    }
    if o.values.contains_key("--wait") {
        return Err("--wait needs --from-file".into());
    }

    if rest.is_empty() {
        return Err(format!("{command} needs at least one link"));
    }
    let name = o.last("--name");
    if name.is_some() && rest.len() > 1 {
        return Err("--name takes a single link".into());
    }

    let mut options = JobOptions::default();
    if let Some(height) = o.last("--max-height") {
        if !whole_from_1(height) {
            return Err("--max-height needs a whole number of pixels".into());
        }
        // too tall for the request: the app refuses it as it refuses any height past 100 000
        options.max_height = Some(height.parse().unwrap_or(u32::MAX));
    }
    if o.has("--audio") {
        options.audio = Some(true);
    }
    if let Some(problem) = save_flags_problem(&o, tagged_available) {
        return Err(problem.into());
    }
    if o.has("--highlights") {
        options.highlights = Some(true);
    }
    if o.has("--highlights-only") {
        options.highlights_only = Some(true);
    }
    // "highlights only" already leaves the posts out, and the app refuses it combined with `posts`.
    if o.has("--no-posts") && !o.has("--highlights-only") {
        options.posts = Some(false);
    }
    if o.has("--tagged") {
        options.tagged = Some(true);
    }
    if o.has("--photos-only") {
        options.videos = Some(false);
    }
    if o.has("--videos-only") {
        options.photos = Some(false);
    }
    let collections = o.values.get("--collection");
    if collections.is_some() && o.has("--all-collections") {
        return Err("--collection and --all-collections can't both be set".into());
    }
    options.collections = collections.cloned();
    if o.has("--all-collections") {
        options.all_collections = Some(true);
    }

    let jobs = JobsCommand {
        urls: rest.to_vec(),
        dir: o
            .last("--dir")
            .map(|dir| resolve_path(cwd, dir).to_string_lossy().into_owned()),
        name: name.map(String::from),
        options,
        json,
    };
    Ok(if command == "get" {
        Command::Get(jobs)
    } else {
        Command::Add(jobs)
    })
}

/// `telegram <action>`; `chat` takes an id, `/^[1-9]\d{0,15}$/` that is a chat id (at most 2^53 - 1).
fn telegram_command(rest: &[String]) -> Result<TelegramAction, String> {
    let (action, more) = match rest.split_first() {
        Some((action, more)) => (action.as_str(), more),
        None => ("", rest),
    };
    if action == "chat" {
        return match more {
            [id] if whole_from_1(id) && id.len() <= 16 => id
                .parse::<u64>()
                .ok()
                .filter(|id| *id <= MAX_CHAT_ID)
                .map(TelegramAction::Chat),
            _ => None,
        }
        .ok_or_else(|| "telegram chat needs a chat id (a whole number)".to_string());
    }
    let action = match action {
        "status" => Some(TelegramAction::Status),
        "token" => Some(TelegramAction::Token),
        "pair" => Some(TelegramAction::Pair),
        "unpair" => Some(TelegramAction::Unpair),
        "on" => Some(TelegramAction::On),
        "off" => Some(TelegramAction::Off),
        _ => None,
    };
    match action {
        Some(action) if more.is_empty() => Ok(action),
        _ => Err("telegram needs status, token, chat, unpair, pair, on or off".into()),
    }
}

/// `posts <link> [--since] [--limit]`.
fn posts_command(rest: &[String], o: &Options, json: bool) -> Result<Command, String> {
    let [url] = rest else {
        return Err("posts takes one link".into());
    };
    let since = match o.last("--since") {
        None => None,
        Some(since) => {
            Some(parse_iso_time(since).ok_or_else(|| "--since needs an ISO time".to_string())?)
        }
    };
    let limit = match o.last("--limit") {
        None => None,
        Some(limit) => {
            // `/^[1-9]\d{0,5}$/`, at most 100000
            let n = (whole_from_1(limit) && limit.len() <= 6)
                .then(|| limit.parse::<u32>().ok())
                .flatten()
                .filter(|n| *n <= 100_000);
            Some(n.ok_or_else(|| "--limit needs a whole number from 1 to 100000".to_string())?)
        }
    };
    Ok(Command::Posts {
        url: url.clone(),
        since,
        limit,
        json,
    })
}
