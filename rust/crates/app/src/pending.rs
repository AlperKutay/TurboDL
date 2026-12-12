//! Confirmations waiting in a window (TS `PendingItem`): a download, a video page and the media
//! found on it, or an Instagram link (or picks) for the picker.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::manager::Mode;
use turbodl_core::model::{CaptureSource, NewDownload, PendingMedia};

#[derive(Debug, Clone, PartialEq)]
pub struct PendingDownload {
    pub pending_id: String,
    pub source: CaptureSource,
    pub item: NewDownload,
}

/// An Instagram link waiting in the picker (TS `PendingInstagram`): its items are read from its
/// page (`find_instagram`), or came with picks made in Saved or on a profile.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingInstagram {
    pub pending_id: String,
    pub page_url: String,
    pub link: InstagramLink,
    /// Where items go when downloads aren't kept per account: `<base dir>/Instagram`.
    pub default_dir: String,
    /// Picks from a profile or its highlights: the folder their backups go to (`Instagram › name`),
    /// whose files already there aren't downloaded again.
    pub keeps_folder: Option<String>,
}

/// One open confirmation.
#[derive(Debug, Clone, PartialEq)]
pub enum PendingItem {
    Download(Box<PendingDownload>),
    Media(PendingMedia),
    Instagram(PendingInstagram),
}

impl PendingItem {
    pub fn pending_id(&self) -> &str {
        match self {
            PendingItem::Download(d) => &d.pending_id,
            PendingItem::Media(m) => &m.pending_id,
            PendingItem::Instagram(i) => &i.pending_id,
        }
    }
}

/// What the confirmation window answers: the name, the folder (blank keeps the proposed one) and
/// when to start.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadDecision {
    pub filename: String,
    pub dir: String,
    pub mode: Mode,
}

/// The open confirmations, oldest first.
#[derive(Default)]
pub struct PendingList {
    items: Mutex<Vec<PendingItem>>,
}

impl PendingList {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<PendingItem>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps `item` under a new id and returns the id.
    pub fn open(&self, source: CaptureSource, item: NewDownload) -> String {
        let pending_id = new_id();
        self.lock()
            .push(PendingItem::Download(Box::new(PendingDownload {
                pending_id: pending_id.clone(),
                source,
                item,
            })));
        pending_id
    }

    /// Keeps `media` under a new id (its own `pending_id` is replaced) and returns the id.
    pub fn open_media(&self, media: PendingMedia) -> String {
        let pending_id = new_id();
        self.lock().push(PendingItem::Media(PendingMedia {
            pending_id: pending_id.clone(),
            ..media
        }));
        pending_id
    }

    /// Keeps `instagram` under a new id (its own `pending_id` is replaced) and returns the id.
    pub fn open_instagram(&self, instagram: PendingInstagram) -> String {
        let pending_id = new_id();
        self.lock().push(PendingItem::Instagram(PendingInstagram {
            pending_id: pending_id.clone(),
            ..instagram
        }));
        pending_id
    }

    pub fn get(&self, pending_id: &str) -> Option<PendingItem> {
        self.lock()
            .iter()
            .find(|p| p.pending_id() == pending_id)
            .cloned()
    }

    /// The download confirmation `pending_id`; `None` when it is gone or of another kind.
    pub fn get_download(&self, pending_id: &str) -> Option<PendingDownload> {
        match self.get(pending_id)? {
            PendingItem::Download(d) => Some(*d),
            _ => None,
        }
    }

    /// The media confirmation `pending_id`; `None` when it is gone or of another kind.
    pub fn get_media(&self, pending_id: &str) -> Option<PendingMedia> {
        match self.get(pending_id)? {
            PendingItem::Media(m) => Some(m),
            _ => None,
        }
    }

    /// The Instagram picker `pending_id`; `None` when it is gone or of another kind.
    pub fn get_instagram(&self, pending_id: &str) -> Option<PendingInstagram> {
        match self.get(pending_id)? {
            PendingItem::Instagram(i) => Some(i),
            _ => None,
        }
    }

    /// The ids, oldest first.
    pub fn ids(&self) -> Vec<String> {
        self.lock()
            .iter()
            .map(|p| p.pending_id().to_string())
            .collect()
    }

    /// Removes and returns it, whatever its kind.
    pub fn take(&self, pending_id: &str) -> Option<PendingItem> {
        let mut items = self.lock();
        let index = items.iter().position(|p| p.pending_id() == pending_id)?;
        Some(items.remove(index))
    }

    /// Removes and returns it if it is a download confirmation; one of another kind stays.
    pub fn take_download(&self, pending_id: &str) -> Option<PendingDownload> {
        let mut items = self.lock();
        let index = items
            .iter()
            .position(|p| matches!(p, PendingItem::Download(d) if d.pending_id == pending_id))?;
        match items.remove(index) {
            PendingItem::Download(d) => Some(*d),
            _ => None,
        }
    }

    /// Removes and returns it if it is a media confirmation; one of another kind stays.
    pub fn take_media(&self, pending_id: &str) -> Option<PendingMedia> {
        let mut items = self.lock();
        let index = items
            .iter()
            .position(|p| matches!(p, PendingItem::Media(m) if m.pending_id == pending_id))?;
        match items.remove(index) {
            PendingItem::Media(m) => Some(m),
            _ => None,
        }
    }

    /// Removes and returns it if it is an Instagram picker; one of another kind stays.
    pub fn take_instagram(&self, pending_id: &str) -> Option<PendingInstagram> {
        let mut items = self.lock();
        let index = items
            .iter()
            .position(|p| matches!(p, PendingItem::Instagram(i) if i.pending_id == pending_id))?;
        match items.remove(index) {
            PendingItem::Instagram(i) => Some(i),
            _ => None,
        }
    }

    /// Changes the media confirmation `pending_id` in place; false when it is gone.
    pub fn update_media(&self, pending_id: &str, change: impl FnOnce(&mut PendingMedia)) -> bool {
        let mut items = self.lock();
        let found = items.iter_mut().find_map(|p| match p {
            PendingItem::Media(m) if m.pending_id == pending_id => Some(m),
            _ => None,
        });
        match found {
            Some(media) => {
                change(media);
                true
            }
            None => false,
        }
    }

    /// TS `isKnownUrl`'s pending half: a download confirmation for `url`.
    pub fn has_url(&self, url: &str) -> bool {
        self.lock()
            .iter()
            .any(|p| matches!(p, PendingItem::Download(d) if d.item.url == url))
    }
}

/// `<ms in base 36><sequence in base 36>`: unique within the process, like TS `newId`.
fn new_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    format!(
        "{}{}",
        base36(ms),
        base36(SEQUENCE.fetch_add(1, Ordering::Relaxed))
    )
}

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
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use turbodl_core::model::{Category, DownloadKind};

    use super::*;

    fn item(url: &str) -> NewDownload {
        NewDownload {
            kind: DownloadKind::Http,
            url: url.to_string(),
            page_url: None,
            filename: "a.zip".into(),
            dir: "d".into(),
            category: Category::Archives,
            size: None,
            resumable: true,
            headers: BTreeMap::new(),
            ytdlp: None,
            stream: None,
        }
    }

    fn media(page_url: &str) -> PendingMedia {
        PendingMedia {
            pending_id: String::new(),
            page_url: page_url.to_string(),
            title: String::new(),
            items: Vec::new(),
            headers: BTreeMap::new(),
            default_dir: "v".into(),
            cookie_jar: Vec::new(),
            use_login: false,
        }
    }

    #[test]
    fn keeps_items_under_unique_ids_until_taken() {
        let list = PendingList::default();
        let a = list.open(CaptureSource::Manual, item("https://a/"));
        let b = list.open(CaptureSource::Intercept, item("https://b/"));
        assert_ne!(a, b);
        assert_eq!(list.get_download(&a).unwrap().source, CaptureSource::Manual);
        assert!(list.has_url("https://b/"));
        assert_eq!(list.take(&b).unwrap().pending_id(), b);
        assert!(list.take(&b).is_none());
        assert!(!list.has_url("https://b/"));
        assert!(list.get(&a).is_some());
        assert_eq!(list.ids(), vec![a]);
    }

    #[test]
    fn takes_an_entry_only_as_its_own_kind() {
        let list = PendingList::default();
        let d = list.open(CaptureSource::Manual, item("https://a/"));
        let m = list.open_media(media("https://page/"));
        assert_ne!(d, m);
        assert_eq!(list.get_media(&m).unwrap().pending_id, m);
        assert!(list.get_media(&d).is_none());
        assert!(list.get_download(&m).is_none());
        // the wrong kind leaves the entry in place
        assert!(list.take_download(&m).is_none());
        assert!(list.take_media(&d).is_none());
        assert_eq!(list.ids(), vec![d.clone(), m.clone()]);
        // a media page's address is not a known download link
        assert!(!list.has_url("https://page/"));
        assert!(list.update_media(&m, |p| p.use_login = true));
        assert!(!list.update_media(&d, |p| p.use_login = true));
        assert!(list.take_media(&m).unwrap().use_login);
        assert_eq!(list.take_download(&d).unwrap().pending_id, d);
        assert!(list.ids().is_empty());
        assert!(!list.update_media(&m, |p| p.use_login = true));
    }

    #[test]
    fn takes_an_instagram_picker_only_as_its_own_kind() {
        let list = PendingList::default();
        let d = list.open(CaptureSource::Manual, item("https://a/"));
        let i = list.open_instagram(PendingInstagram {
            pending_id: String::new(),
            page_url: "https://www.instagram.com/p/C1/".into(),
            link: InstagramLink::Post { code: "C1".into() },
            default_dir: "dl/Instagram".into(),
            keeps_folder: None,
        });
        assert_eq!(list.get_instagram(&i).unwrap().pending_id, i);
        assert!(list.get_instagram(&d).is_none());
        assert!(list.get_download(&i).is_none());
        assert!(list.get_media(&i).is_none());
        assert!(list.take_instagram(&d).is_none());
        assert!(list.take_download(&i).is_none());
        assert!(list.take_media(&i).is_none());
        // a picker's page is not a known download link
        assert!(!list.has_url("https://www.instagram.com/p/C1/"));
        assert_eq!(list.ids(), vec![d.clone(), i.clone()]);
        assert_eq!(list.take_instagram(&i).unwrap().pending_id, i);
        assert!(list.take_instagram(&i).is_none());
        assert_eq!(list.ids(), vec![d]);
    }

    #[test]
    fn base36_digits() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
    }
}
