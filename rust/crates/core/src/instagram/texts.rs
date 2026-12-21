//! Texts other parts of the Instagram code match on word for word: written once here, used everywhere.

use std::sync::LazyLock;

use regex::Regex;

/// What a profile read says when Instagram showed nothing for the account (TS `profile-service.ts`
/// `profileShowedNothing`); a profile list knows the row by this exact text.
pub fn profile_showed_nothing(username: &str) -> String {
    format!("Instagram showed nothing for @{username}: it may not exist, or the page was too slow.")
}

/// What a list or a profile read says of something typed that is no profile's name, `@name` or link.
pub fn not_a_profile(typed: &str) -> String {
    format!("\"{typed}\" isn't a profile.")
}

/// How a backup's plan warning starts (TS `jobs/instagram-job.ts` `PLAN_START`): `Backing up 12 posts, …` or
/// `Backing up every post.`.
static PLAN_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^Backing up (?:[0-9]+ posts|every post)[,.;]").expect("valid regex")
});

/// Whether a job's warning is its posts' plan: news for an API client; the screen showed it before the start.
pub fn is_plan_warning(message: &str) -> bool {
    PLAN_START.is_match(message)
}
