//! What a profile's backups page through (TS `profile-service.ts`, the closures `startBackup`,
//! `startHighlightsBackup` and `startTaggedBackup` hand to `Backups.start`): its posts, its highlights' tray one
//! highlight per page, its tagged posts, and the per-post reads of a profile seen signed out. Each holds only the
//! reads and its page, never the service: the backup slot keeps the last run's.

use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::backup::{PageSource, PostReader, SourceError};
use super::profile::Highlight;
use super::profile_pages::ProfileSource;
use super::profile_reads::Reads;
use super::saved::{SavedPage, SavedPost};
use super::tagged_feed::TaggedSource;

/// Further pages of a signed-out highlights tray read at most.
pub(crate) const TRAY_PAGES: usize = 20;
/// What a highlights backup that stopped before the end of its tray says.
const MORE_HIGHLIGHTS: &str = "Instagram has more highlights than TurboDL read in one run.";

/// A profile's posts: next pages in the account's pace, signed out in the read slot too.
pub(crate) struct ProfilePosts {
    pub(crate) reads: Arc<Reads>,
    pub(crate) source: Arc<dyn ProfileSource>,
    /// As the page was seen when the backup started.
    pub(crate) limited: bool,
}

#[async_trait]
impl PageSource for ProfilePosts {
    async fn page(
        &self,
        cursor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<SavedPage, SourceError> {
        let reads = &self.reads;
        if self.limited && cursor.is_some() {
            reads
                .slotted(
                    || reads.paged(&*self.source, cursor.as_deref(), Some(cancel)),
                    Some(cancel),
                )
                .await
        } else {
            reads
                .paged(&*self.source, cursor.as_deref(), Some(cancel))
                .await
        }
    }
}

/// Each post known only by its cover, read from its own page in the read slot.
pub(crate) struct PostPages {
    pub(crate) reads: Arc<Reads>,
}

#[async_trait]
impl PostReader for PostPages {
    async fn read(
        &self,
        post: SavedPost,
        cancel: &CancellationToken,
    ) -> Result<SavedPost, SourceError> {
        self.reads.read_post(post, Some(cancel)).await
    }
}

/// A profile's tagged posts: next pages in the account's pace.
pub(crate) struct TaggedPosts {
    pub(crate) reads: Arc<Reads>,
    pub(crate) tagged: Arc<dyn TaggedSource>,
}

#[async_trait]
impl PageSource for TaggedPosts {
    async fn page(
        &self,
        cursor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<SavedPage, SourceError> {
        self.reads
            .paged(&*self.tagged, cursor.as_deref(), Some(cancel))
            .await
    }
}

/// The tray as a highlights backup has read it.
struct Tray {
    highlights: Vec<Highlight>,
    /// further pages read
    pages: usize,
    /// a page that came back empty with more to come: the tray isn't read to its end
    stalled: bool,
}

/// A profile's highlights, one per page (the cursor is the highlight's place in the tray), each read from its own
/// page; a signed-out tray with more pages is read on, page by page, as the backup goes.
pub(crate) struct HighlightPages {
    reads: Arc<Reads>,
    source: Arc<dyn ProfileSource>,
    tray: Mutex<Tray>,
}

impl HighlightPages {
    /// Over the tray as the page listed it.
    pub(crate) fn new(reads: Arc<Reads>, source: Arc<dyn ProfileSource>) -> Self {
        let highlights = source.highlights();
        Self {
            reads,
            source,
            tray: Mutex::new(Tray {
                highlights,
                pages: 0,
                stalled: false,
            }),
        }
    }

    fn tray(&self) -> MutexGuard<'_, Tray> {
        self.tray.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Highlights listed so far.
    pub(crate) fn len(&self) -> usize {
        self.tray().highlights.len()
    }

    /// Whether the tray's next page is still to be read.
    pub(crate) fn more(&self) -> bool {
        let tray = self.tray();
        self.more_in(&tray)
    }

    fn more_in(&self, tray: &Tray) -> bool {
        self.source.limited()
            && self.source.tray_cursor().is_some()
            && tray.pages < TRAY_PAGES
            && !tray.stalled
    }

    /// What the run says when its listing ends: the tray wasn't read to its end.
    pub(crate) fn end_note(&self) -> Option<String> {
        let tray = self.tray();
        (self.source.limited()
            && self.source.tray_cursor().is_some()
            && (tray.pages >= TRAY_PAGES || tray.stalled))
            .then(|| MORE_HIGHLIGHTS.to_string())
    }
}

#[async_trait]
impl PageSource for HighlightPages {
    async fn page(
        &self,
        cursor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<SavedPage, SourceError> {
        // as the TS `Number(cursor)`: no cursor is the first place, one that is no number none
        let index = match cursor.as_deref().filter(|c| !c.is_empty()) {
            None => Some(0),
            Some(cursor) => cursor.parse::<usize>().ok(),
        };
        let listed = |tray: &Tray| index.is_some_and(|i| i < tray.highlights.len());
        loop {
            {
                let mut tray = self.tray();
                if listed(&tray) || !self.more_in(&tray) {
                    break;
                }
                tray.pages += 1;
            }
            let more = self
                .reads
                .read_tray_page(&*self.source, Some(cancel))
                .await?;
            let mut tray = self.tray();
            match more {
                Some(more) if !more.is_empty() => tray.highlights.extend(more),
                _ => {
                    tray.stalled = true;
                    break;
                }
            }
        }
        let Some((index, highlight)) =
            index.and_then(|i| Some((i, self.tray().highlights.get(i)?.clone())))
        else {
            return Ok(SavedPage {
                posts: Vec::new(),
                next: None,
            });
        };
        let found = self
            .reads
            .read_highlight(&highlight.id, Some(cancel))
            .await?
            .unwrap_or_default();
        // a story is remembered by its pk, or its file name when the page gives none (as the iPhone does)
        let items = found
            .into_iter()
            .map(|mut item| {
                if item.media_id.is_none() {
                    item.media_id = Some(last_segment(&item.url));
                }
                item
            })
            .collect();
        let next = {
            let tray = self.tray();
            (index + 1 < tray.highlights.len() || self.more_in(&tray))
                .then(|| (index + 1).to_string())
        };
        Ok(SavedPage {
            posts: vec![SavedPost {
                id: highlight.id,
                code: None,
                cover: highlight.cover,
                items,
                pinned: None,
                unread: None,
                media_type: None,
                sign_in_only: None,
                taken_at: None,
                caption: None,
                tagged_users: None,
            }],
            next,
        })
    }
}

/// The last part of an address's path (a file name, as written in the address), without its query; the address
/// itself when it has none or is no address.
pub(crate) fn last_segment(address: &str) -> String {
    let Ok(url) = Url::parse(address) else {
        return address.to_string();
    };
    url.path()
        .split('/')
        .rfind(|part| !part.is_empty())
        .map_or_else(|| address.to_string(), str::to_string)
}
