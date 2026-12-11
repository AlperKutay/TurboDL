//! Saved posts and collections, and how Instagram pushes back (TS `saved.ts`).

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::json::{
    Json, JsonObject, MAX_DEPTH, arr, dict_of, int, is_json, js_trim_start, nests_too_deep,
    objects_in, parse_document, parse_documents, str, url,
};
use super::media::{InstagramItem, candidates, preview, v1_details, v1_items};

/// Which saved posts: all of them, or one of the account's collections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SavedSource {
    All,
    Collection { id: String },
}

/// A post of a saved feed, a profile or a tagged page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPost {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// A small version of the post's picture, for grids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    /// Every item has a `media_id`: a carousel child's `pk`, or the post's own.
    pub items: Vec<InstagramItem>,
    /// Pinned to the top of its profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// Known only by its cover (a profile seen signed out): its items are read from its own page when picked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    /// 1 photo, 2 video, 8 carousel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<i64>,
    /// Shown only to signed-in visitors: a signed-out read can't open it (TS: only ever `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_only: Option<bool>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagged_users: Option<Vec<String>>,
}

/// One page of a saved feed; `next` is the following page's cursor, absent on the last one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedPage {
    pub posts: Vec<SavedPost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// "All posts" or one of the account's own collections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedCollection {
    pub id: String,
    pub name: String,
    /// How many posts it holds, when Instagram says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    pub is_all: bool,
}

/// The collections a saved page lists, and whether it has more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCollections {
    pub list: Vec<SavedCollection>,
    pub has_more: bool,
}

/// Why Instagram gave no page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SavedErrorKind {
    /// The session is gone.
    SignedOut,
    /// It asked to slow down.
    RateLimited,
    /// An HTTP error.
    Http,
    /// An answer it can't be.
    BadAnswer,
}

impl SavedErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SignedOut => "signedOut",
            Self::RateLimited => "rateLimited",
            Self::Http => "http",
            Self::BadAnswer => "badAnswer",
        }
    }
}

/// Why Instagram gave no page: the session is gone, it asked to slow down, an HTTP error, or an answer it can't be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedError {
    pub kind: SavedErrorKind,
    /// The HTTP status, for `Http`.
    pub status: Option<u16>,
}

impl SavedError {
    pub fn new(kind: SavedErrorKind) -> Self {
        Self { kind, status: None }
    }

    pub fn http(status: u16) -> Self {
        Self {
            kind: SavedErrorKind::Http,
            status: Some(status),
        }
    }
}

impl fmt::Display for SavedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.kind, self.status) {
            (SavedErrorKind::Http, Some(status)) => write!(f, "Instagram answered HTTP {status}."),
            (SavedErrorKind::Http, None) => write!(f, "Instagram answered HTTP undefined."),
            (kind, _) => f.write_str(kind.as_str()),
        }
    }
}

impl std::error::Error for SavedError {}

/// A page of `/api/v1/feed/saved/posts/` or `/api/v1/feed/collection/<id>/posts/`.
pub fn saved_page(body: &str, status: u16) -> Result<SavedPage, SavedError> {
    let answer = check(body, status)?;
    let posts = arr(answer.get("items"))
        .into_iter()
        .filter_map(|entry| dict_of(entry, &["media"]))
        .filter_map(saved_post)
        .collect();
    let next = if answer.get("more_available") == Some(&Json::Bool(true)) {
        str(answer.get("next_max_id")).filter(|n| !n.is_empty())
    } else {
        None
    };
    Ok(SavedPage { posts, next })
}

/// The signed-in account's username, from `/api/v1/accounts/edit/web_form_data/`.
pub fn saved_username(body: &str, status: u16) -> Result<String, SavedError> {
    let answer = check(body, status)?;
    str(dict_of(&answer, &["form_data"]).and_then(|f| f.get("username")))
        .filter(|name| !name.is_empty())
        .ok_or(SavedError::new(SavedErrorKind::BadAnswer))
}

/// The collections the desktop saved page lists (`collections_unified_with_auto_collections`), All first as
/// listed, audio left out; `has_more` is what the last list in the documents says.
pub fn saved_collections<S: AsRef<str>>(documents: &[S]) -> SavedCollections {
    const KEY: &str = "collections_unified_with_auto_collections";
    let roots = parse_documents(documents);
    let containers: Vec<&JsonObject> = objects_in(&roots, |o| is_json(o.get(KEY)))
        .into_iter()
        .filter_map(|o| dict_of(o, &[KEY]))
        .collect();
    let mut list: Vec<SavedCollection> = Vec::new();
    for container in &containers {
        for node in arr(container.get("edges"))
            .into_iter()
            .filter_map(|edge| dict_of(edge, &["node"]))
        {
            if let Some(found) = collection(node)
                && !list.iter().any(|c| c.id == found.id)
            {
                list.push(found);
            }
        }
    }
    let has_more = containers
        .last()
        .and_then(|c| dict_of(c, &["page_info"]))
        .is_some_and(|info| info.get("has_next_page") == Some(&Json::Bool(true)));
    SavedCollections { list, has_more }
}

/// A saved post and its items; none for a post without anything to save.
pub fn saved_post(media: &JsonObject) -> Option<SavedPost> {
    let id = str(media.get("pk")).filter(|id| !id.is_empty())?;
    let items: Vec<InstagramItem> = v1_items(media)
        .into_iter()
        .map(|item| InstagramItem {
            media_id: item.media_id.clone().or_else(|| Some(id.clone())),
            ..item
        })
        .collect();
    let first = items.first()?;
    let cover = preview(&candidates(media))
        .or_else(|| first.thumbnail.clone())
        .unwrap_or_else(|| first.url.clone());
    let details = v1_details(media);
    Some(SavedPost {
        id,
        code: str(media.get("code")).filter(|c| !c.is_empty()),
        cover: Some(cover),
        items,
        pinned: None,
        unread: None,
        media_type: None,
        sign_in_only: None,
        taken_at: details.taken_at,
        caption: details.caption,
        tagged_users: Some(details.tagged_users),
    })
}

fn collection(node: &JsonObject) -> Option<SavedCollection> {
    let kind = str(node.get("__typename"));
    let is_all = match kind.as_deref() {
        Some("IGAllMediaAutoCollection") => true,
        Some("MediaCollection") => false,
        _ => return None,
    };
    let id = str(node.get("collection_id")).filter(|id| !id.is_empty())?;
    let cover_media = dict_of(node, &["cover_media"])
        .or_else(|| arr(node.get("cover_media_list")).first().copied());
    let pictures = cover_media.map(candidates).unwrap_or_default();
    let cover = preview(&pictures).or_else(|| pictures.iter().find_map(|p| url(p.get("url"))));
    Some(SavedCollection {
        id,
        name: str(node.get("collection_name")).unwrap_or_default(),
        count: int(node.get("collection_media_count")),
        cover,
        is_all,
    })
}

/// The answer as an object, Instagram's pushback first; a page instead of an answer is the sign-in page.
pub(crate) fn answer_of(body: &str, status: u16) -> Result<JsonObject, SavedError> {
    let answer = match parse_document(body) {
        Json::Object(o) => Some(o),
        _ => None,
    };
    push_back(answer.as_ref(), status)?;
    answer.ok_or_else(|| {
        // a sign-in page's scripts may nest braces too: only a body that starts as JSON counts
        if starts_as_json(body) && nests_too_deep(body) {
            too_deep_once(status, body.len());
        }
        SavedError::new(SavedErrorKind::SignedOut)
    })
}

/// Whether `body` starts as a JSON object or array does, after whitespace and Instagram's guards (as
/// `parse_document` reads it), which an HTML page doesn't.
fn starts_as_json(body: &str) -> bool {
    let mut rest = js_trim_start(body);
    for guard in ["for (;;);", "while(1);"] {
        if let Some(after) = rest.strip_prefix(guard) {
            rest = after;
        }
    }
    rest.starts_with(['{', '['])
}

/// An answer nested deeper than the parser reads reads as signed out, like a sign-in page: said once per run on
/// stderr, so a session that keeps "signing out" can be told apart (the body itself is never written out).
fn too_deep_once(status: u16, length: usize) {
    static TOLD: AtomicBool = AtomicBool::new(false);
    if !TOLD.swap(true, Ordering::Relaxed) {
        eprintln!(
            "Instagram answered HTTP {status} with {length} bytes nested deeper than {MAX_DEPTH} levels; TurboDL reads it as signed out."
        );
    }
}

/// The answer as an object, or why there is none (first rule that matches wins).
fn check(body: &str, status: u16) -> Result<JsonObject, SavedError> {
    let answer = answer_of(body, status)?;
    if str(answer.get("status")).as_deref() != Some("ok") {
        return Err(SavedError::new(SavedErrorKind::BadAnswer));
    }
    Ok(answer)
}

/// Instagram asking to slow down, the session gone, or an HTTP error (first rule that matches wins).
pub fn push_back(answer: Option<&JsonObject>, status: u16) -> Result<(), SavedError> {
    let field = |key: &str| answer.and_then(|a| a.get(key));
    let is_true = |key: &str| field(key) == Some(&Json::Bool(true));
    let message = str(field("message")).unwrap_or_default().to_lowercase();
    if status == 429 {
        return Err(SavedError::new(SavedErrorKind::RateLimited));
    }
    if message.contains("wait") || message.contains("feedback_required") || is_true("spam") {
        return Err(SavedError::new(SavedErrorKind::RateLimited));
    }
    if status == 401
        || status == 403
        || is_true("require_login")
        || message.contains("login_required")
    {
        return Err(SavedError::new(SavedErrorKind::SignedOut));
    }
    if !(200..=299).contains(&status) {
        return Err(SavedError::http(status));
    }
    Ok(())
}
