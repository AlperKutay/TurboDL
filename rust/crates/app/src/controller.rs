//! The app's brain: answers the extension's requests (port of `handleDownloadRequest` in
//! `controller.ts`, without Instagram, video downloads or pending windows).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use turbodl_core::bridge::BridgeHandlers;
use turbodl_core::categories::categorize;
use turbodl_core::consts::EXTENSION_ORIGIN;
use turbodl_core::engine::http::HttpClient;
use turbodl_core::engine::probe::probe;
use turbodl_core::filename::sanitize_filename;
use turbodl_core::manager::{DownloadManager, Mode};
use turbodl_core::model::{
    BridgeConfig, Category, DownloadKind, DownloadRequest, DownloadResponse, MediaRequest,
    NewDownload,
};
use turbodl_core::settings::Settings;

use crate::tasks::VIDEO_NOT_SUPPORTED;

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

pub type SharedSettings = Arc<Mutex<Settings>>;

pub struct Controller {
    manager: Arc<DownloadManager>,
    settings: SharedSettings,
    client: HttpClient,
    version: String,
}

impl Controller {
    pub fn new(
        manager: Arc<DownloadManager>,
        settings: SharedSettings,
        client: HttpClient,
        version: &str,
    ) -> Self {
        Self {
            manager,
            settings,
            client,
            version: version.to_string(),
        }
    }

    fn settings(&self) -> Settings {
        self.settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Instagram's own pages (not its CDN).
fn is_instagram_page(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_lowercase))
        .is_some_and(|host| {
            matches!(
                host.as_str(),
                "instagram.com" | "www.instagram.com" | "m.instagram.com"
            )
        })
}

/// The request headers the download repeats: only the ones the extension sent.
pub fn build_headers(
    cookies: Option<&str>,
    referrer: Option<&str>,
    user_agent: Option<&str>,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    for (name, value) in [
        ("Cookie", cookies),
        ("Referer", referrer),
        ("User-Agent", user_agent),
    ] {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            headers.insert(name.to_string(), value.to_string());
        }
    }
    headers
}

/// `<base dir>/<category label>`.
pub fn category_dir(base_dir: &str, category: Category) -> String {
    Path::new(base_dir)
        .join(category.label())
        .to_string_lossy()
        .into_owned()
}

#[async_trait]
impl BridgeHandlers for Controller {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn allowed_origin(&self) -> String {
        EXTENSION_ORIGIN.to_string()
    }

    fn config(&self) -> BridgeConfig {
        let s = self.settings();
        BridgeConfig {
            capture_enabled: s.capture_enabled,
            capture_extensions: s.capture_extensions,
            min_capture_size: s.min_capture_size,
        }
    }

    async fn on_download(&self, req: DownloadRequest) -> DownloadResponse {
        if is_instagram_page(&req.url) {
            return DownloadResponse::rejected("Instagram is not supported in this build yet.");
        }
        let headers = build_headers(
            req.cookies.as_deref(),
            req.referrer.as_deref(),
            req.user_agent.as_deref(),
        );
        let probe_headers: HashMap<String, String> = headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let info = match probe(&self.client, &req.url, &probe_headers, PROBE_TIMEOUT).await {
            Ok(info) => info,
            Err(err) => return DownloadResponse::rejected(err.describe()),
        };
        if info.mime.as_deref() == Some("text/html") {
            return DownloadResponse::rejected(
                "This address returns a web page instead of a file.",
            );
        }
        let name = req
            .filename
            .as_deref()
            .filter(|n| !n.is_empty())
            .or(info.filename.as_deref().filter(|n| !n.is_empty()))
            .unwrap_or("download");
        let filename = sanitize_filename(name);
        let category = categorize(&filename, info.mime.as_deref().or(req.mime.as_deref()));
        let item = NewDownload {
            kind: DownloadKind::Http,
            url: req.url,
            page_url: None,
            filename,
            dir: category_dir(&self.settings().base_dir, category),
            category,
            size: info.size,
            resumable: info.resumable,
            headers,
            ytdlp: None,
            stream: None,
        };
        // no confirmation window yet: every accepted request starts
        self.manager.add(item, Mode::Now);
        DownloadResponse::accepted()
    }

    async fn on_media(&self, _req: MediaRequest) -> Result<(), String> {
        Err(VIDEO_NOT_SUPPORTED.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instagram_hosts() {
        assert!(is_instagram_page("https://www.instagram.com/p/x/"));
        assert!(is_instagram_page("https://INSTAGRAM.com/x"));
        assert!(is_instagram_page("https://m.instagram.com/x"));
        assert!(!is_instagram_page(
            "https://scontent.cdninstagram.com/x.jpg"
        ));
        assert!(!is_instagram_page("not a url"));
    }

    #[test]
    fn headers_skip_missing_and_empty() {
        let h = build_headers(Some("a=b"), Some(""), None);
        assert_eq!(h.len(), 1);
        assert_eq!(h["Cookie"], "a=b");
        let h = build_headers(None, Some("https://r/"), Some("UA"));
        assert_eq!(h["Referer"], "https://r/");
        assert_eq!(h["User-Agent"], "UA");
    }
}
