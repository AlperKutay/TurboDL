//! The screens' pictures (a grid's covers, a picker's thumbnails, a backup's cover, the large preview): what the
//! Electron renderer's `<img>` loaded, fetched here through the platform and decoded on the blocking threads.

use tokio_util::sync::CancellationToken;
use turbodl_core::engine::http::Headers;

use super::{AppCore, QUITTING};
use crate::instagram::pictures::{Picture, decode};

/// What Instagram's CDN sees as the page a picture is shown on.
const REFERER: &str = "https://www.instagram.com/";

impl AppCore {
    /// One of the screens' pictures at `url`, made no larger than `max_side` on either side: fetched with Instagram's
    /// Referer and the browser's agent as far as it is known (asking for it could start a browser), never a cookie.
    /// Called off as the app quits ("TurboDL is quitting.").
    pub async fn instagram_picture(&self, url: String, max_side: u32) -> Result<Picture, String> {
        let mut headers = Headers::new();
        headers.insert("Referer".into(), REFERER.into());
        let agent = self.instagram.agent.known();
        if !agent.is_empty() {
            headers.insert("User-Agent".into(), agent);
        }
        let cancel = CancellationToken::new();
        let fetch = self.instagram.pictures.picture(&url, &headers, &cancel);
        let bytes = self.until_quit(fetch, Err(QUITTING.to_string())).await?;
        self.blocking(move || decode(&bytes, max_side)).await?
    }
}
