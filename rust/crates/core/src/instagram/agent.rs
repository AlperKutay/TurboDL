//! The browser's user agent without what marks it as an app (TS `agent.ts`), and the agent the app's Instagram
//! requests and downloads present, known once the browser was asked.

use std::fmt;
use std::sync::{Arc, LazyLock};

use futures_util::future::BoxFuture;
use regex::Regex;
use tokio::sync::OnceCell;

use super::json::js_trim;

/// `\s` as JavaScript reads it also takes U+FEFF.
const SPACE: &str = r"[\s\x{feff}]";

static APP_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i){SPACE}(?:Electron|TurboDL|@turbodl/desktop|turbodl)/\S+"
    ))
    .expect("valid regex")
});
static SPACES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("{SPACE}{{2,}}")).expect("valid regex"));

/// A browser's user agent without the tokens that mark it as Electron or as TurboDL: Instagram's pages and its
/// CDN then see plain Chrome, as in the browser the session came from.
pub fn chrome_agent(agent: &str) -> String {
    let without = APP_TOKEN.replace_all(agent, "");
    let single = SPACES.replace_all(&without, " ");
    js_trim(&single).to_string()
}

/// Asks the browser for its user agent (it may have to start one); `Err` when it can't (no browser).
pub type AgentResolver = Arc<dyn Fn() -> BoxFuture<'static, Result<String, String>> + Send + Sync>;
/// The agent a page the browser ran already told, if one did (never starts anything).
pub type AgentSeen = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The user agent Instagram's REST calls and its CDN see (TS `InstagramDeps.agent`). The TS knows it at start (its
/// own Chromium's); the app's is the installed browser's, which only a running browser tells, so it is asked when
/// first needed ([`Agent::get`]) and kept; what a page the browser ran already told counts as known
/// ([`Agent::known`], for headers that can't wait). Clones share it.
#[derive(Clone, Default)]
pub struct Agent {
    inner: Arc<AgentInner>,
}

#[derive(Default)]
struct AgentInner {
    known: OnceCell<String>,
    resolver: Option<AgentResolver>,
    seen: Option<AgentSeen>,
}

impl Agent {
    /// An agent known from the start (tests, the demo); an empty one sends none.
    pub fn fixed(agent: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(AgentInner {
                known: OnceCell::new_with(Some(agent.into())),
                resolver: None,
                seen: None,
            }),
        }
    }

    /// An agent asked of `resolver` the first time it is needed.
    pub fn resolved_by(resolver: AgentResolver) -> Self {
        Self {
            inner: Arc::new(AgentInner {
                known: OnceCell::new(),
                resolver: Some(resolver),
                seen: None,
            }),
        }
    }

    /// The browser's agent: what one of its pages already told (`seen`), else asked of `resolver` when needed.
    pub fn from_browser(resolver: AgentResolver, seen: AgentSeen) -> Self {
        Self {
            inner: Arc::new(AgentInner {
                known: OnceCell::new(),
                resolver: Some(resolver),
                seen: Some(seen),
            }),
        }
    }

    /// The agent as far as it is known now (asked for, or told by a page the browser ran); empty otherwise.
    pub fn known(&self) -> String {
        self.inner
            .known
            .get()
            .cloned()
            .or_else(|| self.inner.seen.as_ref().and_then(|seen| seen()))
            .unwrap_or_default()
    }

    /// The agent, asked for first if it isn't known yet (one ask at a time); empty when it can't be had now, which
    /// the next call asks again. For what carries no session (the CDN's fetches).
    pub async fn get(&self) -> String {
        self.require().await.unwrap_or_default()
    }

    /// The agent, asked for first if it isn't known yet; `Err` with the reason (no browser, say) when it can't be
    /// had now, which the next call asks again. For requests that carry the session: they must never go out with an
    /// agent other than the browser's.
    pub async fn require(&self) -> Result<String, String> {
        let Some(resolver) = &self.inner.resolver else {
            return Ok(self.known());
        };
        let seen = self.inner.seen.as_ref().and_then(|seen| seen());
        let ask = || async move {
            match seen {
                Some(agent) => Ok(agent),
                None => resolver().await,
            }
        };
        self.inner.known.get_or_try_init(ask).await.cloned()
    }
}

impl From<&str> for Agent {
    fn from(agent: &str) -> Self {
        Self::fixed(agent)
    }
}

impl From<String> for Agent {
    fn from(agent: String) -> Self {
        Self::fixed(agent)
    }
}

impl fmt::Debug for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Agent").field(&self.known()).finish()
    }
}
