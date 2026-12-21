//! A profile's posts listed for a client, and one post read for it (TS `profile-service.ts` `listPosts`,
//! `readPostInfo`): what the API and the bot send, saving nothing.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::backup::SourceError;
use super::media::{InstagramItem, InstagramMediaKind, PostDetails};
use super::options::encode_uri_component;
use super::pacer::{SLOW_DOWN, failure_text};
use super::page_close::OnDrop;
use super::profile::{InstagramProfile, is_locked};
use super::profile_pages::ProfileSource;
use super::profile_reads::{PostPage, Reads, cancelled, kind_of, no_details};
use super::saved::{SavedErrorKind, SavedPost};

/// Posts Instagram lets a profile pin to its top.
const MOST_PINNED: usize = 3;
/// Posts in a row whose page shows nothing (read twice) or no time before a list takes Instagram's pages to have
/// changed.
const UNREADABLE_RUN: usize = 3;
/// A list ended by that many: it would otherwise read the whole profile, nothing ever ending it at `since`.
const PAGES_CHANGED: &str = "TurboDL couldn't read 3 posts in a row from their pages; Instagram may have changed them, or is slow.";
/// A list whose next page names its own cursor again, or brings only posts it already took and names a next one: it
/// would read on forever.
const LISTING_STALLED: &str = "Instagram kept answering the same posts; TurboDL stopped the list.";

/// One photo or video of a listed post (TS `InstagramPostItem`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramPostItem {
    pub kind: InstagramMediaKind,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "crate::js_number::option"
    )]
    pub duration: Option<f64>,
}

/// A profile post as a listing reports it (TS `InstagramPostInfo`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramPostInfo {
    pub code: String,
    pub url: String,
    /// ISO 8601, or `null` when the page gave no time.
    pub taken_at: Option<String>,
    pub pinned: bool,
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    pub tagged_users: Vec<String>,
    /// Shown only to signed-in visitors (only ever `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_only: Option<bool>,
    /// One the client listed in `known`: not read again (only ever `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<bool>,
    pub items: Vec<InstagramPostItem>,
}

/// What a post list is asked for (TS `PostListOptions`).
pub struct PostListOptions {
    /// Unix seconds: the list ends at the first post taken at or before it that isn't pinned, after the first 3
    /// places (they may hold pinned posts).
    pub since: Option<i64>,
    /// At most this many posts are sent, known and pinned ones included.
    pub limit: Option<usize>,
    /// Codes of posts the client already holds: sent as stubs, their pages not read.
    pub known: HashSet<String>,
    pub cancel: CancellationToken,
    pub on_post: Box<dyn FnMut(InstagramPostInfo) + Send>,
}

/// Why a list was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ListReason {
    Private,
    NotFound,
    SignInRequired,
    RateLimited,
    Error,
}

/// How a list ended; what it sent before stays sent (TS `PostListOutcome`). `empty`: posts left out because their
/// page showed nothing, read twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PostListOutcome {
    Done { sign_in_only: u64, empty: u64 },
    Refused { error: String, reason: ListReason },
    Cancelled,
}

/// One post link as a list sends it, or why there is none.
#[derive(Debug, Clone, PartialEq)]
pub enum PostRead {
    Post(InstagramPostInfo),
    /// Instagram shows it only to signed-in visitors.
    SignInOnly,
    /// Its page showed nothing.
    Nothing,
}

fn refused(error: impl Into<String>, reason: ListReason) -> PostListOutcome {
    PostListOutcome::Refused {
        error: error.into(),
        reason,
    }
}

/// A list Instagram's slow-down (or its login wall) ends.
fn slowed_down() -> PostListOutcome {
    refused(SLOW_DOWN, ListReason::RateLimited)
}

/// A list Instagram pushed back on (its slow-down or login wall; the session gone, said as `signed_out`), or why
/// else it ended.
fn list_refusal(err: &SourceError, signed_out: &str) -> PostListOutcome {
    match kind_of(err) {
        Some(SavedErrorKind::RateLimited) => slowed_down(),
        Some(SavedErrorKind::SignedOut) => refused(signed_out, ListReason::SignInRequired),
        _ => refused(failure_text(&**err), ListReason::Error),
    }
}

/// A profile's posts in the order its page shows them, each with its details and items, saving nothing (see
/// `ProfileService::list_posts`).
pub(crate) async fn list_posts(
    reads: &Reads,
    username: &str,
    mut o: PostListOptions,
) -> PostListOutcome {
    let cancel = o.cancel.clone();
    if cancel.is_cancelled() {
        return PostListOutcome::Cancelled;
    }
    // no page is opened for a list that would end at once
    if reads.pacer.held() {
        return slowed_down();
    }
    let key = username.to_lowercase();
    // the profile's page is a page read like any other, signed in too
    let opened = reads
        .paced(|| open_own(reads, &key), Some(&cancel), true)
        .await;
    let (profile, source, guard) = match opened {
        Ok(opened) => opened,
        Err(err) => {
            if cancel.is_cancelled() {
                return PostListOutcome::Cancelled;
            }
            // the feed gives up on a page that never shows the profile: no such profile, or a page too slow to tell
            if kind_of(&err) == Some(SavedErrorKind::BadAnswer) {
                return refused(
                    format!(
                        "Instagram didn't show the profile {username}; it may not exist, or the page was too slow."
                    ),
                    ListReason::Error,
                );
            }
            return list_refusal(&err, "Sign in to Instagram again.");
        }
    };
    let outcome = if is_locked(&profile) {
        refused("This account is private.", ListReason::Private)
    } else {
        match listed(reads, &source, &profile, &mut o).await {
            Ok(outcome) => outcome,
            Err(_) if cancel.is_cancelled() => PostListOutcome::Cancelled,
            Err(err) => list_refusal(
                &err,
                "Instagram signed TurboDL out. Sign in to Instagram again.",
            ),
        }
    };
    guard.disarm();
    // closed off-thread; the list's end doesn't wait for it
    drop(reads.closer.close_profile(source));
    outcome
}

/// The list's own page, its profile loaded (closed again when the load fails), and what closes it should the list
/// be dropped before it ends.
pub(crate) async fn open_own(
    reads: &Reads,
    key: &str,
) -> Result<(InstagramProfile, Arc<dyn ProfileSource>, OnDrop), SourceError> {
    let source = reads.pages.open(key, reads.cookies());
    let guard = OnDrop::new({
        let closer = reads.closer.clone();
        let source = source.clone();
        move || drop(closer.close_profile(source))
    });
    match reads.walled(source.profile()).await {
        Ok(profile) => Ok((profile, source, guard)),
        Err(err) => {
            guard.disarm();
            drop(reads.closer.close_profile(source));
            Err(err)
        }
    }
}

/// What a signed-in feed says of a post beyond its items.
fn feed_details(post: &SavedPost) -> PostDetails {
    PostDetails {
        taken_at: post.taken_at,
        caption: post.caption.clone().filter(|c| !c.is_empty()),
        tagged_users: post.tagged_users.clone().unwrap_or_default(),
        owner: owner_of(&post.items),
        pinned: None,
    }
}

/// The first owner the items name.
fn owner_of(items: &[InstagramItem]) -> Option<String> {
    items
        .iter()
        .find_map(|item| item.owner.clone().filter(|o| !o.is_empty()))
}

/// `list_posts` from the profile's loaded page on: its pages as a backup pages them, its posts in page order.
async fn listed(
    reads: &Reads,
    source: &Arc<dyn ProfileSource>,
    profile: &InstagramProfile,
    o: &mut PostListOptions,
) -> Result<PostListOutcome, SourceError> {
    let cancel = o.cancel.clone();
    let mut sent = 0usize;
    let mut sign_in_only = 0u64;
    let mut empty = 0u64;
    // the place in the list of the post at hand; posts left out take none
    let mut position = 0usize;
    // posts read in a row whose page showed nothing (read twice) or no time
    let mut unreadable = 0usize;
    // the codes this list has taken, sent or not: one met again is skipped
    let mut taken: HashSet<String> = HashSet::new();
    let ended = |sign_in_only: u64, empty: u64| {
        if cancel.is_cancelled() {
            PostListOutcome::Cancelled
        } else {
            PostListOutcome::Done {
                sign_in_only,
                empty,
            }
        }
    };
    let limit = o.limit;
    let full = |sent: usize| limit.is_some_and(|limit| sent >= limit);
    let owner = Some(profile.username.clone());
    let mut cursor: Option<String> = None;
    loop {
        if cancel.is_cancelled() {
            return Ok(PostListOutcome::Cancelled);
        }
        let at = cursor.clone();
        // signed out, a next page takes the read slot too
        let page = if source.limited() && at.is_some() {
            reads
                .slotted(
                    || reads.paged(&**source, at.as_deref(), Some(&cancel)),
                    Some(&cancel),
                )
                .await?
        } else {
            reads.paged(&**source, at.as_deref(), Some(&cancel)).await?
        };
        let next = page.next.clone().filter(|n| !n.is_empty());
        // a next page with nothing new and a cursor on would have the list ask on forever; a last page (no cursor
        // on), empty or repeating posts, is the profile's end
        let brought = page
            .posts
            .iter()
            .any(|entry| code_of(entry).is_some_and(|code| !taken.contains(code)));
        if at.is_some() && !brought && next.is_some() {
            return Ok(if cancel.is_cancelled() {
                PostListOutcome::Cancelled
            } else {
                refused(LISTING_STALLED, ListReason::Error)
            });
        }
        for entry in &page.posts {
            if full(sent) {
                return Ok(ended(sign_in_only, empty));
            }
            if cancel.is_cancelled() {
                return Ok(PostListOutcome::Cancelled);
            }
            let Some(code) = code_of(entry) else {
                continue;
            };
            if !taken.insert(code.to_string()) {
                continue;
            }
            let pinned = entry.pinned == Some(true);
            if o.known.contains(code) {
                position += 1;
                (o.on_post)(InstagramPostInfo {
                    known: Some(true),
                    ..post_info(code, &[], &no_details(), pinned, owner.clone())
                });
                sent += 1;
                continue;
            }
            let unread = entry.unread == Some(true);
            let mut read = if unread {
                reads.read_details(code, Some(&cancel)).await?
            } else {
                PostPage::Shown((entry.items.clone(), feed_details(entry)))
            };
            if cancel.is_cancelled() {
                return Ok(PostListOutcome::Cancelled);
            }
            // a slow page shows nothing too: it is read once more (in the read slot and the pace) before the post
            // counts as empty
            if read == PostPage::Nothing {
                read = reads.read_details(code, Some(&cancel)).await?;
                if cancel.is_cancelled() {
                    return Ok(PostListOutcome::Cancelled);
                }
            }
            if read == PostPage::SignInOnly {
                position += 1;
                sign_in_only += 1;
                (o.on_post)(InstagramPostInfo {
                    sign_in_only: Some(true),
                    ..post_info(code, &[], &no_details(), pinned, owner.clone())
                });
                sent += 1;
                continue;
            }
            // with no times nothing would end it: a few pages in a row without one end the list instead (a time
            // starts the count again)
            if unread {
                let timeless = match &read {
                    PostPage::Shown((_, details)) => details.taken_at.is_none(),
                    _ => true,
                };
                unreadable = if timeless { unreadable + 1 } else { 0 };
                if unreadable >= UNREADABLE_RUN {
                    return Ok(refused(PAGES_CHANGED, ListReason::Error));
                }
            }
            // a page that showed nothing twice: the post isn't sent and takes no place, and the list goes on
            let PostPage::Shown((items, details)) = read else {
                empty += 1;
                continue;
            };
            position += 1;
            let post = post_info(
                code,
                &items,
                &details,
                pinned || details.pinned == Some(true),
                owner.clone(),
            );
            // the first old post that isn't pinned ends the list unsent; Instagram's pinned places are spared, as
            // nothing marks pinned posts signed out and a signed-in feed's mark may be missing
            let old = o
                .since
                .is_some_and(|since| details.taken_at.is_some_and(|at| at <= since));
            if old && !post.pinned && position > MOST_PINNED {
                return Ok(ended(sign_in_only, empty));
            }
            (o.on_post)(post);
            sent += 1;
        }
        if full(sent) || next.is_none() {
            return Ok(ended(sign_in_only, empty));
        }
        if next == at {
            return Ok(refused(LISTING_STALLED, ListReason::Error));
        }
        cursor = next;
    }
}

/// A post's code, when it has one.
fn code_of(post: &SavedPost) -> Option<&str> {
    post.code.as_deref().filter(|code| !code.is_empty())
}

/// One post or reel link as a list sends a post (see `ProfileService::read_post_info`).
pub(crate) async fn read_post_info(
    reads: &Reads,
    code: &str,
    cancel: &CancellationToken,
) -> Result<PostRead, SourceError> {
    let read = reads.read_details(code, Some(cancel)).await?;
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    Ok(match read {
        PostPage::Nothing => PostRead::Nothing,
        PostPage::SignInOnly => PostRead::SignInOnly,
        PostPage::Shown((items, details)) => PostRead::Post(post_info(
            code,
            &items,
            &details,
            details.pinned == Some(true),
            owner_of(&items),
        )),
    })
}

/// A post as a list sends it: its time in ISO 8601 UTC (`None` without one), the owner its page names or `owner`.
fn post_info(
    code: &str,
    items: &[InstagramItem],
    details: &PostDetails,
    pinned: bool,
    owner: Option<String>,
) -> InstagramPostInfo {
    InstagramPostInfo {
        code: code.to_string(),
        url: format!(
            "https://www.instagram.com/p/{}/",
            encode_uri_component(code)
        ),
        taken_at: iso_time(details.taken_at),
        pinned,
        owner: details.owner.clone().or(owner),
        caption: details.caption.clone().filter(|c| !c.is_empty()),
        tagged_users: details.tagged_users.clone(),
        sign_in_only: None,
        known: None,
        items: items.iter().map(post_item).collect(),
    }
}

/// An item as a list sends it: what a client downloads it by, without what only the app's screens use.
fn post_item(item: &InstagramItem) -> InstagramPostItem {
    InstagramPostItem {
        kind: item.kind,
        url: item.url.clone(),
        media_id: item.media_id.clone(),
        width: item.width,
        height: item.height,
        duration: item.duration,
    }
}

/// The furthest from 1970 a JS date goes, in ms.
const MAX_JS_TIME: i64 = 8_640_000_000_000_000;

/// Unix seconds as ISO 8601 UTC, as JS `toISOString` writes it (`2026-10-20T00:00:00.000Z`; a year past 9999 or
/// before 0 as `+010000`/`-000001`); `None` for none, or a time no JS date has.
pub fn iso_time(seconds: Option<i64>) -> Option<String> {
    iso_time_ms(seconds?.checked_mul(1000)?)
}

/// As [`iso_time`], for a time in ms.
pub fn iso_time_ms(ms: i64) -> Option<String> {
    if ms.abs() > MAX_JS_TIME {
        return None;
    }
    let (year, month, day) = civil_from_days(ms.div_euclid(DAY_MS));
    let of_day = ms.rem_euclid(DAY_MS);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year > 9999 {
        format!("+{year:06}")
    } else {
        format!("-{:06}", -year)
    };
    Some(format!(
        "{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1000 % 60,
        of_day % 1000
    ))
}

const DAY_MS: i64 = 86_400_000;

/// What [`iso_time_ms`] writes: `toISOString`'s text, its year in four digits or, past 9999 or before 0, in six with
/// a sign.
static ISO_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([+-][0-9]{6}|[0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})\.([0-9]{3})Z$",
    )
    .expect("iso text regex")
});

/// The time in ms of a text [`iso_time_ms`] writes (as JS `Date.parse` reads `toISOString`'s text); None for any
/// other text, a day the calendar doesn't have included.
pub(crate) fn iso_text_ms(text: &str) -> Option<i64> {
    let c = ISO_TEXT.captures(text)?;
    let part = |i: usize| c[i].parse::<i64>().ok();
    let days = days_from_civil(part(1)?, part(2)?, part(3)?);
    let ms = days.checked_mul(DAY_MS)?
        + part(4)? * 3_600_000
        + part(5)? * 60_000
        + part(6)? * 1000
        + part(7)?;
    // a field out of its range (a 13th month, a 30th of February, 24 o'clock) writes another text
    (iso_time_ms(ms).as_deref() == Some(text)).then_some(ms)
}

/// The day counted from 1970-01-01 of a proleptic Gregorian date (H. Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The proleptic Gregorian year, month and day of a day counted from 1970-01-01 (H. Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}
