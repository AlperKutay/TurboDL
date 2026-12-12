//! What a job for an address starts as (TS `jobs/kind.ts`).

use super::model::JobKind;
use crate::instagram::links::{InstagramLink, parse_instagram_link};

/// What a job for this address starts as; web jobs become `Media` later, other Instagram pages fail in their runner.
pub fn job_kind_of(url: &str) -> JobKind {
    match parse_instagram_link(url) {
        Some(InstagramLink::Post { .. }) => JobKind::InstagramPost,
        Some(InstagramLink::Story { .. }) => JobKind::InstagramStory,
        Some(InstagramLink::Highlight { .. }) => JobKind::InstagramHighlight,
        Some(InstagramLink::Profile { .. }) => JobKind::InstagramProfile,
        Some(InstagramLink::Saved { .. }) => JobKind::InstagramSaved,
        None => JobKind::File,
    }
}
