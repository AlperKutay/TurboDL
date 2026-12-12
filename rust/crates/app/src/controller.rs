//! The extension bridge's handlers: a thin adapter over `AppCore`, plus the helpers that turn an
//! extension request into a download or a video page (port of the request half of
//! `controller.ts`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Weak;

use async_trait::async_trait;
use turbodl_core::bridge::BridgeHandlers;
use turbodl_core::consts::EXTENSION_ORIGIN;
use turbodl_core::model::{
    BridgeConfig, Category, DownloadRequest, DownloadResponse, MediaRequest,
};

use crate::core::{AppCore, QUITTING};

/// What the bridge calls. Holds the core weakly: the core owns the bridge.
pub struct BridgeAdapter {
    core: Weak<AppCore>,
    version: String,
}

impl BridgeAdapter {
    pub fn new(core: Weak<AppCore>, version: &str) -> Self {
        Self {
            core,
            version: version.to_string(),
        }
    }
}

/// Instagram's own pages (not its CDN).
pub fn is_instagram_page(url: &str) -> bool {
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

/// The headers without the page's cookies (TS `withoutCookie`).
pub fn without_cookie(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut copy = headers.clone();
    copy.remove("Cookie");
    copy
}

/// A captured item's headers: the page's referrer and agent, and the cookies sent with that item
/// (TS `itemHeaders`).
pub fn item_headers(
    page_headers: &BTreeMap<String, String>,
    cookies: Option<&str>,
) -> BTreeMap<String, String> {
    let mut headers = without_cookie(page_headers);
    if let Some(cookies) = cookies.filter(|c| !c.is_empty()) {
        headers.insert("Cookie".to_string(), cookies.to_string());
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
impl BridgeHandlers for BridgeAdapter {
    fn version(&self) -> String {
        self.version.clone()
    }

    fn allowed_origin(&self) -> String {
        EXTENSION_ORIGIN.to_string()
    }

    fn config(&self) -> BridgeConfig {
        match self.core.upgrade() {
            Some(core) => core.bridge_config(),
            // the app is going away: capture nothing
            None => BridgeConfig {
                capture_enabled: false,
                capture_extensions: Vec::new(),
                min_capture_size: 0,
            },
        }
    }

    async fn on_download(&self, req: DownloadRequest) -> DownloadResponse {
        match self.core.upgrade() {
            Some(core) => core.handle_download_request(req).await,
            None => DownloadResponse::rejected(QUITTING),
        }
    }

    async fn on_media(&self, req: MediaRequest) -> Result<(), String> {
        match self.core.upgrade() {
            Some(core) => core.handle_media_request(req).await,
            None => Err(QUITTING.to_string()),
        }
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
    fn an_items_headers_take_its_own_cookies_instead_of_the_pages() {
        let page = build_headers(Some("page=1"), Some("https://r/"), Some("UA"));
        assert!(!without_cookie(&page).contains_key("Cookie"));
        assert_eq!(without_cookie(&page)["Referer"], "https://r/");
        let item = item_headers(&page, Some("item=2"));
        assert_eq!(item["Cookie"], "item=2");
        assert_eq!(item["User-Agent"], "UA");
        assert!(!item_headers(&page, None).contains_key("Cookie"));
        assert!(!item_headers(&page, Some("")).contains_key("Cookie"));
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
