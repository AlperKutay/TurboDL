//! The profile and list prompts (TS `telegram/prompts.ts`): what a backup or list should save, picked with buttons
//! before it starts. A prompt lives 24 hours; its ids start with a prefix random per process, so a button from before
//! a restart can't press a new prompt.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::texts::clip;
use super::types::{InlineButton, Keyboard};
use crate::instagram::options::{
    ProfileSaveOptions, TAGGED_AVAILABLE, effective_save_options, save_options_problem,
};
use crate::instagram::profile_list::ListWait;

/// The waits the list prompt's button offers after the one from the settings, in minutes.
pub const WAIT_PRESETS: [ListWait; 5] = [
    ListWait { min: 1, max: 3 },
    ListWait { min: 2, max: 5 },
    ListWait { min: 5, max: 10 },
    ListWait { min: 10, max: 20 },
    ListWait { min: 30, max: 60 },
];
pub const PROMPT_TTL_MS: i64 = 24 * 60 * 60 * 1000;

const TAGGED_REFUSED: &str = "Tagged needs a sign-in.";
const SKIPPED_SHOWN: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePrompt {
    pub id: String,
    pub name: String,
    pub options: ProfileSaveOptions,
    pub signed_in: bool,
    /// The signed-in Instagram username, when known.
    pub account: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPrompt {
    pub id: String,
    pub list_name: String,
    pub usernames: Vec<String>,
    /// The lines that weren't profiles.
    pub skipped: Vec<String>,
    pub options: ProfileSaveOptions,
    pub wait: ListWait,
    /// What the wait button steps through: the settings' wait, then the presets without repeats.
    pub waits: Vec<ListWait>,
    pub signed_in: bool,
    pub account: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    Profile(ProfilePrompt),
    List(ListPrompt),
}

impl Prompt {
    pub fn id(&self) -> &str {
        match self {
            Self::Profile(p) => &p.id,
            Self::List(p) => &p.id,
        }
    }

    fn created_at(&self) -> i64 {
        match self {
            Self::Profile(p) => p.created_at,
            Self::List(p) => p.created_at,
        }
    }

    fn options(&self) -> &ProfileSaveOptions {
        match self {
            Self::Profile(p) => &p.options,
            Self::List(p) => &p.options,
        }
    }

    fn options_mut(&mut self) -> &mut ProfileSaveOptions {
        match self {
            Self::Profile(p) => &mut p.options,
            Self::List(p) => &mut p.options,
        }
    }

    fn signed_in(&self) -> bool {
        match self {
            Self::Profile(p) => p.signed_in,
            Self::List(p) => p.signed_in,
        }
    }

    fn account(&self) -> Option<&str> {
        match self {
            Self::Profile(p) => p.account.as_deref(),
            Self::List(p) => p.account.as_deref(),
        }
    }
}

/// What a button press on a prompt did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PressOutcome {
    /// Unknown data, or a prompt that is gone or too old.
    Expired,
    Changed(Prompt),
    Refused {
        toast: String,
    },
    Start(Prompt),
    Cancel(Prompt),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Toggle {
    Posts,
    Highlights,
    Tagged,
    Photos,
    Videos,
}

impl Toggle {
    fn parse(key: &str) -> Option<Self> {
        Some(match key {
            "posts" => Self::Posts,
            "highlights" => Self::Highlights,
            "tagged" => Self::Tagged,
            "photos" => Self::Photos,
            "videos" => Self::Videos,
            _ => return None,
        })
    }

    fn key(self) -> &'static str {
        match self {
            Self::Posts => "posts",
            Self::Highlights => "highlights",
            Self::Tagged => "tagged",
            Self::Photos => "photos",
            Self::Videos => "videos",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Posts => "Posts",
            Self::Highlights => "Highlights",
            Self::Tagged => "Tagged",
            Self::Photos => "Photos",
            Self::Videos => "Videos",
        }
    }

    fn is_on(self, o: &ProfileSaveOptions) -> bool {
        match self {
            Self::Posts => o.posts,
            Self::Highlights => o.highlights,
            Self::Tagged => o.tagged,
            Self::Photos => o.photos,
            Self::Videos => o.videos,
        }
    }

    fn of(self, o: &mut ProfileSaveOptions) -> &mut bool {
        match self {
            Self::Posts => &mut o.posts,
            Self::Highlights => &mut o.highlights,
            Self::Tagged => &mut o.tagged,
            Self::Photos => &mut o.photos,
            Self::Videos => &mut o.videos,
        }
    }
}

static PRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^p:([0-9a-z]+):([a-z]+)$").expect("valid regex"));

/// The prompts waiting for a press.
pub struct Prompts {
    open: HashMap<String, Prompt>,
    counter: u64,
    /// Random per process, so a button on a message from before a restart can't hit a new prompt.
    prefix: String,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

/// `n` in base 36, lowercase.
fn base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).expect("ASCII digits")
}

impl Prompts {
    /// `now` is the clock in epoch ms.
    pub fn new(now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            open: HashMap::new(),
            counter: 0,
            prefix: format!("{:0>4}", base36(fastrand::u64(..36u64.pow(4)))),
            now: Box::new(now),
        }
    }

    /// How many prompts wait for a press.
    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    fn next_id(&mut self) -> String {
        self.counter += 1;
        format!("{}{}", self.prefix, base36(self.counter))
    }

    /// Drops prompts nobody pressed within the TTL.
    fn sweep(&mut self) {
        let now = (self.now)();
        self.open
            .retain(|_, p| now - p.created_at() <= PROMPT_TTL_MS);
    }

    pub fn open_profile(
        &mut self,
        name: &str,
        defaults: &ProfileSaveOptions,
        signed_in: bool,
        account: Option<&str>,
    ) -> ProfilePrompt {
        self.sweep();
        let p = ProfilePrompt {
            id: self.next_id(),
            name: name.to_string(),
            options: effective_save_options(defaults, signed_in),
            signed_in,
            account: account.map(String::from),
            created_at: (self.now)(),
        };
        self.open.insert(p.id.clone(), Prompt::Profile(p.clone()));
        p
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_list(
        &mut self,
        list_name: &str,
        usernames: Vec<String>,
        skipped: Vec<String>,
        defaults: &ProfileSaveOptions,
        wait: ListWait,
        signed_in: bool,
        account: Option<&str>,
    ) -> ListPrompt {
        self.sweep();
        let mut waits = vec![wait];
        waits.extend(WAIT_PRESETS.iter().filter(|w| **w != wait));
        let p = ListPrompt {
            id: self.next_id(),
            list_name: list_name.to_string(),
            usernames,
            skipped,
            options: effective_save_options(defaults, signed_in),
            wait,
            waits,
            signed_in,
            account: account.map(String::from),
            created_at: (self.now)(),
        };
        self.open.insert(p.id.clone(), Prompt::List(p.clone()));
        p
    }

    /// What a press with this `callback_data` does to its prompt.
    pub fn press(&mut self, data: &str) -> PressOutcome {
        let Some(m) = PRESS.captures(data) else {
            return PressOutcome::Expired;
        };
        let (id, key) = (&m[1], &m[2]);
        let Some(p) = self.open.get_mut(id) else {
            return PressOutcome::Expired;
        };
        if (self.now)() - p.created_at() > PROMPT_TTL_MS {
            self.open.remove(id);
            return PressOutcome::Expired;
        }
        match key {
            "cancel" => PressOutcome::Cancel(self.open.remove(id).expect("the prompt is open")),
            "start" => {
                if let Some(problem) = save_options_problem(p.options()) {
                    return PressOutcome::Refused {
                        toast: problem.to_string(),
                    };
                }
                PressOutcome::Start(self.open.remove(id).expect("the prompt is open"))
            }
            // only list prompts have a wait; on a profile prompt the key is unknown
            "wait" => match p {
                Prompt::List(l) => {
                    let at = l.waits.iter().position(|w| *w == l.wait);
                    let next = at.map_or(0, |at| (at + 1) % l.waits.len());
                    l.wait = l.waits[next];
                    PressOutcome::Changed(Prompt::List(l.clone()))
                }
                Prompt::Profile(_) => PressOutcome::Expired,
            },
            key => match Toggle::parse(key) {
                Some(Toggle::Tagged) if !p.signed_in() || !TAGGED_AVAILABLE => {
                    PressOutcome::Refused {
                        toast: TAGGED_REFUSED.to_string(),
                    }
                }
                Some(t) => {
                    let on = t.of(p.options_mut());
                    *on = !*on;
                    PressOutcome::Changed(p.clone())
                }
                None => PressOutcome::Expired,
            },
        }
    }
}

fn sign_in_line(p: &Prompt) -> String {
    match (p.signed_in(), p.account()) {
        (true, Some(account)) if !account.is_empty() => format!("Signed in as @{account}."),
        (true, _) => "Signed in.".to_string(),
        (false, _) => "Signed out: Tagged needs a sign-in.".to_string(),
    }
}

fn wait_label(w: ListWait) -> String {
    format!("{}–{} min", w.min, w.max)
}

/// The prompt's message.
pub fn prompt_text(p: &Prompt) -> String {
    let l = match p {
        Prompt::Profile(pp) => {
            return format!(
                "@{} — what should TurboDL save?\n{}",
                pp.name,
                sign_in_line(p)
            );
        }
        Prompt::List(l) => l,
    };
    let n = l.usernames.len();
    let mut lines = vec![format!(
        "List: {n} {}",
        if n == 1 { "profile" } else { "profiles" }
    )];
    if !l.skipped.is_empty() {
        let shown: Vec<String> = l
            .skipped
            .iter()
            .take(SKIPPED_SHOWN)
            .map(|s| clip(s, 60))
            .collect();
        let count = l.skipped.len();
        let more = if count > SKIPPED_SHOWN {
            format!(", and {} more", count - SKIPPED_SHOWN)
        } else {
            String::new()
        };
        let what = if count == 1 {
            "line wasn't a profile"
        } else {
            "lines weren't profiles"
        };
        lines.push(format!("{count} {what}: {}{more}", shown.join(", ")));
    }
    lines.push(sign_in_line(p));
    lines.push(format!("Wait between profiles: {}", wait_label(l.wait)));
    lines.join("\n")
}

/// The prompt's buttons: the parts, the kinds of media, the list's wait, then Start and Cancel.
pub fn prompt_keyboard(p: &Prompt) -> Keyboard {
    let id = p.id();
    let options = p.options();
    let btn = |t: Toggle| {
        let check = if t.is_on(options) { "✓ " } else { "" };
        InlineButton::new(
            format!("{check}{}", t.label()),
            format!("p:{id}:{}", t.key()),
        )
    };
    let mut top = vec![btn(Toggle::Posts), btn(Toggle::Highlights)];
    if TAGGED_AVAILABLE {
        top.push(btn(Toggle::Tagged));
    }
    let mut rows = vec![top, vec![btn(Toggle::Photos), btn(Toggle::Videos)]];
    if let Prompt::List(l) = p {
        rows.push(vec![InlineButton::new(
            format!("Wait {}", wait_label(l.wait)),
            format!("p:{id}:wait"),
        )]);
    }
    rows.push(vec![
        InlineButton::new("Start", format!("p:{id}:start")),
        InlineButton::new("Cancel", format!("p:{id}:cancel")),
    ]);
    rows
}
