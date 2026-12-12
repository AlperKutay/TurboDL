//! A profile's Highlights tab (`highlight-state.ts`): the highlights picked, in pick order, and reading them one at a
//! time before their picker opens.

use std::future::Future;

use turbodl_core::instagram::driver::NO_BROWSER;
use turbodl_core::instagram::profile_service::HighlightResult;

/// Highlight ids in the order they were picked; picking one again takes it out.
pub fn toggle_pick(picked: &mut Vec<String>, id: &str) {
    super::saved::toggle_in(picked, id);
}

/// The next picked highlight to read ("Loading highlight `index` of `total`…").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextLoad {
    pub id: String,
    pub index: usize,
    pub total: usize,
}

/// The next picked highlight to read after `loaded` of them, or `None` when all are read.
pub fn next_load(picked: &[String], loaded: usize) -> Option<NextLoad> {
    picked.get(loaded).map(|id| NextLoad {
        id: id.clone(),
        index: loaded + 1,
        total: picked.len(),
    })
}

/// Why Next opened no picker: `error`, the picker's answer when none of the picked highlights gave stories, or
/// (Rust only) the missing browser when one of the reads (`failures`: their messages) failed for exactly that: TS
/// says "Couldn't read these highlights." whatever the reads met, but a missing browser is what to fix, and the
/// profile, its picks and the sign-ins say so too.
pub fn unopened_error(error: String, failures: &[String]) -> String {
    if failures.iter().any(|f| f == NO_BROWSER) {
        NO_BROWSER.to_string()
    } else {
        error
    }
}

/// How reading the picked highlights ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightsRead {
    /// Every one was read (those that showed nothing included).
    Read,
    /// Instagram's sign-in page.
    SignedOut,
    /// Instagram asked to slow down.
    RateLimited,
    /// Called off (Cancel, a newer Next, the screen gone): no answer counts after it.
    Cancelled,
}

/// Reads the picked highlights one at a time, in pick order, through `load`, telling `on_progress` (index, total)
/// before each; stops at Instagram's sign-in page or its slow down, or once `still_wanted` says no.
pub async fn read_highlights<F, Fut>(
    picked: &[String],
    mut load: F,
    still_wanted: impl Fn() -> bool,
    mut on_progress: impl FnMut(usize, usize),
) -> HighlightsRead
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = HighlightResult>,
{
    let mut loaded = 0;
    while let Some(step) = next_load(picked, loaded) {
        if !still_wanted() {
            return HighlightsRead::Cancelled;
        }
        on_progress(step.index, step.total);
        let answer = load(step.id).await;
        if !still_wanted() {
            return HighlightsRead::Cancelled;
        }
        match answer {
            HighlightResult::SignedOut => return HighlightsRead::SignedOut,
            HighlightResult::RateLimited => return HighlightsRead::RateLimited,
            _ => {}
        }
        loaded += 1;
    }
    HighlightsRead::Read
}
