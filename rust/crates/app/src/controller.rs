//! The extension bridge's handlers and the jobs API's: a thin adapter over `AppCore`, plus the
//! helpers that turn an extension request into a download or a video page (port of the request
//! half of `controller.ts` and its `apiHandlers`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use turbodl_core::api::{
    API_VERSION, ApiInfo, InstagramLoginResult, ParsedListRequest, api_features,
};
use turbodl_core::bridge::{ApiHandlers, BridgeHandlers};
use turbodl_core::consts::{APP_ID, EXTENSION_ORIGIN};
use turbodl_core::instagram::profile_info::ProfileInfo;
use turbodl_core::instagram::profile_list::ProfileListView;
use turbodl_core::jobs::job_record::{JobListener, Unsubscribe};
use turbodl_core::jobs::model::{Job, JobRequest};
use turbodl_core::model::{
    BridgeConfig, Category, DownloadRequest, DownloadResponse, MediaRequest,
};
use turbodl_core::telegram::types::{
    TelegramPairResult, TelegramState, TelegramStatus, TokenChangeError,
};

use crate::core::{AppCore, QUITTING};

/// What the bridge calls, the jobs API included. Holds the core weakly: the core owns the bridge.
/// Once the core is gone (the app quits) the API lets nobody in and starts nothing.
#[derive(Clone)]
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

    fn api(&self) -> Option<Arc<dyn ApiHandlers>> {
        Some(Arc::new(self.clone()))
    }
}

impl BridgeAdapter {
    /// Runs an API command as the window's commands run (`AppCore::spawn`: the core's tracked commands, which the
    /// quit waits for) and waits for its answer. The connection's future that waits can be dropped (the client hangs
    /// up, the bridge closes on a port change or the quit): only the answer is lost, the command runs to its end, as
    /// a TS promise does. `None` when the app is gone or its quit began before the command could start.
    async fn command<T, F, Fut>(&self, command: F) -> Option<T>
    where
        F: FnOnce(Arc<AppCore>) -> Fut,
        Fut: std::future::Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        // the core isn't held while the answer is awaited
        let reply = self.core.upgrade()?.spawn(command);
        reply.recv().await
    }
}

/// TS `apiHandlers`, through `AppCore`.
#[async_trait]
impl ApiHandlers for BridgeAdapter {
    fn token(&self) -> String {
        // none once the app is gone: nobody is let in
        self.core
            .upgrade()
            .map(|core| core.api_token())
            .unwrap_or_default()
    }

    async fn info(&self) -> ApiInfo {
        match self.core.upgrade() {
            Some(core) => core.api_info().await,
            None => ApiInfo {
                app: APP_ID.to_string(),
                version: self.version.clone(),
                api: API_VERSION,
                instagram: InstagramLoginResult {
                    signed_in: false,
                    username: None,
                },
                features: api_features(true),
            },
        }
    }

    fn create_job(&self, request: JobRequest) -> Job {
        match self.core.upgrade() {
            Some(core) => core.create_job(request),
            None => crate::core::quitting_job(request),
        }
    }

    fn jobs(&self) -> Vec<Job> {
        self.core
            .upgrade()
            .map(|core| core.jobs())
            .unwrap_or_default()
    }

    fn job(&self, id: &str) -> Option<Job> {
        self.core.upgrade()?.job(id)
    }

    fn cancel_job(&self, id: &str) -> Option<Job> {
        self.core.upgrade()?.cancel_job(id)
    }

    fn follow(&self, id: &str, listener: JobListener) -> Option<(Job, Unsubscribe)> {
        self.core.upgrade()?.follow_job(id, listener)
    }

    async fn instagram_login(&self) -> Result<InstagramLoginResult, String> {
        self.command(|core| async move { core.instagram_login().await })
            .await
            .unwrap_or_else(|| Err(QUITTING.to_string()))
    }

    async fn instagram_logout(&self) -> Result<(), String> {
        self.command(|core| async move { core.instagram_sign_out().await })
            .await
            .unwrap_or_else(|| Err(QUITTING.to_string()))
    }

    async fn instagram_profile(&self, username: String) -> ProfileInfo {
        self.command(|core| async move { core.instagram_profile(&username).await })
            .await
            .unwrap_or_else(|| ProfileInfo::Failed {
                message: QUITTING.to_string(),
            })
    }

    fn list(&self) -> Option<ProfileListView> {
        self.core.upgrade()?.profile_list()
    }

    async fn start_list(&self, request: ParsedListRequest) -> Result<(), String> {
        self.command(|core| async move { core.begin_profile_list(request).await })
            .await
            .unwrap_or_else(|| Err(QUITTING.to_string()))
    }

    async fn stop_list(&self) {
        self.command(|core| async move { core.stop_profile_list().await })
            .await;
    }

    async fn continue_list(&self) -> Result<(), String> {
        self.command(|core| async move { core.continue_profile_list().await })
            .await
            .unwrap_or_else(|| Err(QUITTING.to_string()))
    }

    async fn close_list(&self) -> Result<(), String> {
        self.command(|core| async move { core.close_profile_list().await })
            .await
            .unwrap_or_else(|| Err(QUITTING.to_string()))
    }

    fn telegram_status(&self) -> TelegramStatus {
        match self.core.upgrade() {
            Some(core) => core.telegram_status(),
            // the app is gone: no bot runs
            None => TelegramStatus {
                state: TelegramState::Off,
                token_set: false,
                bot: None,
                chat_id: None,
                enabled: false,
                pairing: None,
                paired_at: None,
                error: None,
            },
        }
    }

    async fn telegram_set_token(&self, token: Option<String>) -> Result<(), TokenChangeError> {
        self.command(|core| async move { core.telegram_set_token(token).await })
            .await
            .unwrap_or_else(|| Err(TokenChangeError::Refused(QUITTING.to_string())))
    }

    async fn telegram_set_chat(&self, chat_id: Option<i64>) -> Result<(), String> {
        self.command(|core| async move { core.telegram_set_chat(chat_id).await })
            .await
            .unwrap_or_else(|| Err(QUITTING.to_string()))
    }

    async fn telegram_set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.command(|core| async move { core.telegram_set_enabled(enabled).await })
            .await
            .unwrap_or_else(|| Err(QUITTING.to_string()))
    }

    async fn telegram_pair(&self) -> TelegramPairResult {
        self.command(|core| async move { core.telegram_pair().await })
            .await
            .unwrap_or_else(|| TelegramPairResult::Refused {
                error: QUITTING.to_string(),
            })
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
