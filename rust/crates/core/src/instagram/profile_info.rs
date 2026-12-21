//! One profile read for an API client (`GET /v1/instagram/profiles/<username>`): the profile as its own page shows
//! it, saving nothing. Whether it is private is the page's own `is_private`, never whether its posts could be read.

use serde::{Deserialize, Serialize};

use super::pacer::{FailedPage, failed_page};
use super::post_list::open_own;
use super::profile::InstagramProfile;
use super::profile_reads::{Reads, kind_of};
use super::saved::SavedErrorKind;
use super::texts::profile_showed_nothing;

/// A profile as its page shows it, or why it can't (the shapes of `ProfileResult`, without the highlights).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ProfileInfo {
    /// `limited`: seen as signed-out visitors see it; only ever `true`.
    Profile {
        profile: InstagramProfile,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limited: Option<bool>,
    },
    SignedOut,
    RateLimited,
    Failed {
        message: String,
    },
}

impl From<FailedPage> for ProfileInfo {
    fn from(failed: FailedPage) -> Self {
        match failed {
            FailedPage::SignedOut => Self::SignedOut,
            FailedPage::RateLimited => Self::RateLimited,
            FailedPage::Failed { message } => Self::Failed { message },
        }
    }
}

/// The profile read once through a page of its own, closed once read (the screen's and a backup's pages are left
/// alone), in the jobs' read slot and the account's pace, signed in too (see `ProfileService::read_profile`).
pub(crate) async fn read_profile(reads: &Reads, username: &str) -> ProfileInfo {
    // no page is opened for a read that would fail at once
    if reads.pacer.held() {
        return ProfileInfo::RateLimited;
    }
    let key = username.to_lowercase();
    match reads.paced(|| open_own(reads, &key), None, true).await {
        Ok((profile, source, guard)) => {
            let limited = source.limited().then_some(true);
            guard.disarm();
            // closed off-thread; the answer doesn't wait for it
            drop(reads.closer.close_profile(source));
            ProfileInfo::Profile { profile, limited }
        }
        // a page that never shows the profile: no such profile, or a page too slow to tell
        Err(err) if kind_of(&err) == Some(SavedErrorKind::BadAnswer) => ProfileInfo::Failed {
            message: profile_showed_nothing(&key),
        },
        Err(err) => failed_page(&*err).into(),
    }
}
