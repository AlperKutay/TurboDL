//! Instagram's saved feeds, asked the way its web site asks them, with the kept session (TS `saved-client.ts`).

use std::error::Error;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use tokio_util::sync::CancellationToken;

use super::agent::Agent;
use super::saved::{
    SavedError, SavedErrorKind, SavedPage, SavedSource, saved_page, saved_username,
};
use crate::engine::http::{EngineError, Headers, HttpClient};
use crate::model::BrowserCookie;

const SITE: &str = "https://www.instagram.com";
const APP_ID: &str = "936619743392459";
const MAX_BODY: usize = 16 * 1024 * 1024;

/// What a failed request gives: a `SavedError` for Instagram's push-back, or the transport's error.
pub type ClientError = Box<dyn Error + Send + Sync>;

/// A status and a body as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpAnswer {
    pub status: u16,
    pub body: String,
}

/// A GET that answers the status and the body as text, so the client is tested without the network.
#[async_trait]
pub trait HttpGet: Send + Sync {
    async fn get(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError>;
}

/// The engine's request, its body read as text (an answer past 16 MB is refused).
pub struct EngineGet(pub HttpClient);

#[async_trait]
impl HttpGet for EngineGet {
    async fn get(
        &self,
        url: &str,
        headers: &Headers,
        cancel: &CancellationToken,
    ) -> Result<HttpAnswer, EngineError> {
        let mut response = self.0.get(url, headers, None, cancel).await?;
        let status = response.status().as_u16();
        let mut body: Vec<u8> = Vec::new();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(EngineError::Aborted),
                next = response.chunk() => next.map_err(EngineError::from)?,
            };
            let Some(chunk) = chunk else { break };
            if body.len() + chunk.len() > MAX_BODY {
                return Err(EngineError::Other(
                    "Instagram's answer is too large.".into(),
                ));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpAnswer {
            status,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }
}

/// Instagram's saved feeds, asked the way its web site asks them, with the kept session.
pub struct SavedClient {
    cookies: Box<dyn Fn() -> Vec<BrowserCookie> + Send + Sync>,
    agent: Agent,
    get: Box<dyn HttpGet>,
}

impl SavedClient {
    pub fn new(
        cookies: impl Fn() -> Vec<BrowserCookie> + Send + Sync + 'static,
        agent: impl Into<Agent>,
        get: Box<dyn HttpGet>,
    ) -> Self {
        Self {
            cookies: Box::new(cookies),
            agent: agent.into(),
            get,
        }
    }

    /// One page of All or of a collection; `cursor` is the previous page's `next`.
    pub async fn page(
        &self,
        source: &SavedSource,
        cursor: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<SavedPage, ClientError> {
        let mut path = match source {
            SavedSource::All => "/api/v1/feed/saved/posts/".to_string(),
            SavedSource::Collection { id } => format!(
                "/api/v1/feed/collection/{}/posts/",
                encode_uri_component(id)
            ),
        };
        if let Some(cursor) = cursor.filter(|c| !c.is_empty()) {
            path.push_str("?max_id=");
            path.push_str(&escape_all(cursor));
        }
        let answer = self
            .get
            .get(&format!("{SITE}{path}"), &self.headers().await?, cancel)
            .await?;
        Ok(saved_page(&answer.body, answer.status)?)
    }

    /// The signed-in account's username (the collections page is under it).
    pub async fn username(&self, cancel: &CancellationToken) -> Result<String, ClientError> {
        let answer = self
            .get
            .get(
                &format!("{SITE}/api/v1/accounts/edit/web_form_data/"),
                &self.headers().await?,
                cancel,
            )
            .await?;
        Ok(saved_username(&answer.body, answer.status)?)
    }

    /// Fails with `signedOut` before anything is sent when no session is alive (and before the agent is asked for);
    /// with the reason when the browser's agent can't be had (no browser): the session never goes out with another.
    async fn headers(&self) -> Result<Headers, ClientError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let live: Vec<BrowserCookie> = (self.cookies)()
            .into_iter()
            .filter(|c| c.expires == 0.0 || c.expires > now)
            .collect();
        if !live
            .iter()
            .any(|c| c.name == "sessionid" && !c.value.is_empty())
        {
            return Err(Box::new(SavedError::new(SavedErrorKind::SignedOut)));
        }
        let csrf = live
            .iter()
            .find(|c| c.name == "csrftoken")
            .map(|c| c.value.clone())
            .unwrap_or_default();
        let cookie = live
            .iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ");
        let agent = self.agent.require().await?;
        Ok(Headers::from([
            ("Cookie".to_string(), cookie),
            ("X-IG-App-ID".to_string(), APP_ID.to_string()),
            ("X-CSRFToken".to_string(), csrf),
            ("X-Requested-With".to_string(), "XMLHttpRequest".to_string()),
            ("Referer".to_string(), format!("{SITE}/")),
            ("User-Agent".to_string(), agent),
        ]))
    }
}

/// What JavaScript's `encodeURIComponent` leaves as it is, besides letters and digits.
const URI_COMPONENT: AsciiSet = NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn encode_uri_component(text: &str) -> String {
    utf8_percent_encode(text, &URI_COMPONENT).to_string()
}

/// Every character but letters and digits percent-encoded, as the iPhone app sends the cursor.
fn escape_all(text: &str) -> String {
    utf8_percent_encode(text, NON_ALPHANUMERIC).to_string()
}
