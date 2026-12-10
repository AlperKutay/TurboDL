//! Downloads waiting in a confirmation window (TS `PendingDownload`; the media and Instagram kinds
//! come with their windows).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use turbodl_core::manager::Mode;
use turbodl_core::model::{CaptureSource, NewDownload};

#[derive(Debug, Clone, PartialEq)]
pub struct PendingDownload {
    pub pending_id: String,
    pub source: CaptureSource,
    pub item: NewDownload,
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
    items: Mutex<Vec<PendingDownload>>,
}

impl PendingList {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<PendingDownload>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps `item` under a new id and returns the id.
    pub fn open(&self, source: CaptureSource, item: NewDownload) -> String {
        let pending_id = new_id();
        self.lock().push(PendingDownload {
            pending_id: pending_id.clone(),
            source,
            item,
        });
        pending_id
    }

    pub fn get(&self, pending_id: &str) -> Option<PendingDownload> {
        self.lock()
            .iter()
            .find(|p| p.pending_id == pending_id)
            .cloned()
    }

    /// The ids, oldest first.
    pub fn ids(&self) -> Vec<String> {
        self.lock().iter().map(|p| p.pending_id.clone()).collect()
    }

    /// Removes and returns it.
    pub fn take(&self, pending_id: &str) -> Option<PendingDownload> {
        let mut items = self.lock();
        let index = items.iter().position(|p| p.pending_id == pending_id)?;
        Some(items.remove(index))
    }

    pub fn has_url(&self, url: &str) -> bool {
        self.lock().iter().any(|p| p.item.url == url)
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

    #[test]
    fn keeps_items_under_unique_ids_until_taken() {
        let list = PendingList::default();
        let a = list.open(CaptureSource::Manual, item("https://a/"));
        let b = list.open(CaptureSource::Intercept, item("https://b/"));
        assert_ne!(a, b);
        assert_eq!(list.get(&a).unwrap().source, CaptureSource::Manual);
        assert!(list.has_url("https://b/"));
        assert_eq!(list.take(&b).unwrap().pending_id, b);
        assert!(list.take(&b).is_none());
        assert!(!list.has_url("https://b/"));
        assert!(list.get(&a).is_some());
        assert_eq!(list.ids(), vec![a]);
    }

    #[test]
    fn base36_digits() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
    }
}
