//! Signed-out GraphQL support: the queries' ids, scanned from Instagram's scripts, and the page-side script that
//! sends a query (TS `signed-out.ts`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use url::form_urlencoded;

use super::js_json::{object, string, stringify};
use super::json::Json;
use super::partition::is_instagram_script_host;
use super::profile::{SIGNED_OUT_POSTS_QUERY, SIGNED_OUT_TRAY_QUERY, relay_operation_id};

/// The queries a signed-out profile page is read on with.
const QUERIES: [&str; 2] = [SIGNED_OUT_POSTS_QUERY, SIGNED_OUT_TRAY_QUERY];
/// Instagram's web app, as its pages name it to the API.
const APP_ID: &str = "936619743392459";

/// Why a profile seen signed out stays at the pages it has: its query is no longer answered.
pub const STALE_SIGNED_OUT: &str =
    "Instagram changed its signed-out profile page; TurboDL couldn't read further posts.";
/// Why a signed-out highlights tray stays at the highlights it has: its query is no longer answered.
pub const STALE_SIGNED_OUT_TRAY: &str =
    "Instagram changed its signed-out profile page; TurboDL couldn't read further highlights.";
/// A signed-out query that failed on the way or took too long: the query's id is kept.
pub const NO_ANSWER: &str = "Instagram didn't answer.";
/// A signed-out page without the lsd token its queries are sent with.
pub const NO_LSD: &str =
    "Instagram's signed-out profile page didn't give TurboDL the token its queries need.";

/// Query ids found in the scripts Instagram's pages load, kept for the app's run.
#[derive(Default)]
pub struct OperationIds {
    ids: Mutex<HashMap<String, String>>,
}

impl OperationIds {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scans a script for the signed-out queries' ids; a script that defines none leaves the known ones as they
    /// are.
    pub fn note(&self, script: &str) {
        for name in QUERIES {
            // most scripts define neither: a plain search first, the pattern only where the name is
            if !script.contains(&format!("\"{name}_instagramRelayOperation\"")) {
                continue;
            }
            if let Some(id) = relay_operation_id(script, name) {
                self.ids
                    .lock()
                    .expect("operation ids")
                    .insert(name.to_string(), id);
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<String> {
        self.ids.lock().expect("operation ids").get(name).cloned()
    }

    /// An id Instagram no longer answers to; given `doc_id`, only while that is still the one known (no newer one
    /// noted since).
    pub fn forget(&self, name: &str, doc_id: Option<&str>) {
        let mut ids = self.ids.lock().expect("operation ids");
        if doc_id.is_none() || ids.get(name).map(String::as_str) == doc_id {
            ids.remove(name);
        }
    }

    /// Some signed-out query's id is still unknown.
    pub fn missing(&self) -> bool {
        let ids = self.ids.lock().expect("operation ids");
        QUERIES.iter().any(|name| !ids.contains_key(*name))
    }

    /// An answer worth scanning for the ids: a script from Instagram's CDN, while an id is still unknown.
    pub fn wants(&self, address: &str, mime_type: &str) -> bool {
        self.missing()
            && mime_type.to_lowercase().contains("javascript")
            && is_instagram_script_host(address)
    }
}

/// The ids every hidden page notes and every profile feed sends.
pub fn operation_ids() -> &'static OperationIds {
    static IDS: OnceLock<OperationIds> = OnceLock::new();
    IDS.get_or_init(OperationIds::new)
}

/// What a signed-out query is sent with.
pub struct SignedOutQuery<'a> {
    pub doc_id: &'a str,
    pub lsd: &'a str,
    pub name: &'a str,
    /// An object, its keys in the order they are sent.
    pub variables: &'a Json,
}

/// The page-side script that sends a signed-out query (`POST /api/graphql`, a Relay form, the page's lsd and CSRF
/// cookie) with the page's credentials, and evaluates to `{ status, text }`. Everything taken from Instagram goes in
/// as JSON literals, never as code; only the CSRF cookie is read in the page.
pub fn signed_out_query_script(o: &SignedOutQuery) -> String {
    let form = form_urlencoded::Serializer::new(String::new())
        .append_pair("doc_id", o.doc_id)
        .append_pair("variables", &stringify(o.variables))
        .append_pair("lsd", o.lsd)
        .append_pair("fb_api_req_friendly_name", o.name)
        .append_pair("fb_api_caller_class", "RelayModern")
        .append_pair("server_timestamps", "true")
        .finish();
    let headers = stringify(&object([
        ("Content-Type", string("application/x-www-form-urlencoded")),
        ("X-FB-LSD", string(o.lsd)),
        ("X-IG-App-ID", string(APP_ID)),
        ("X-FB-Friendly-Name", string(o.name)),
    ]));
    let body = stringify(&string(&form));
    format!(
        "(() => {{\n  const csrf = /(?:^|;\\s*)csrftoken=([^;]*)/.exec(document.cookie);\n  const headers = {{ ...{headers}, \"X-CSRFToken\": csrf ? csrf[1] : \"\" }};\n  return fetch(\"/api/graphql\", {{ method: \"POST\", headers, body: {body}, credentials: \"include\" }}).then(async (r) => ({{ status: r.status, text: await r.text() }}));\n}})()"
    )
}
