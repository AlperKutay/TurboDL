//! Profile pages, signed in and signed out (TS `profile.ts`).

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::json::{
    Json, JsonObject, arr, dict, dict_of, int, is_json, objects_in, parse_documents, str, url,
};
use super::saved::{SavedError, SavedErrorKind, SavedPost, answer_of, saved_post};

/// Someone's Instagram profile as its page shows it to the signed-in account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramProfile {
    /// The account's number (`pk`); it stays when the username changes.
    pub id: String,
    pub username: String,
    pub full_name: String,
    pub is_private: bool,
    /// The signed-in account follows this one.
    pub following: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_count: Option<i64>,
}

/// One of a profile's highlights, as its tray lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Highlight {
    /// The digits of `highlight:<digits>`, as in the highlight's own page address.
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
}

/// Posts from the profile page, and where the next ones start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfilePosts {
    pub posts: Vec<SavedPost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub has_next: bool,
}

/// Highlights as a signed-out tray lists them, and where the next ones start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HighlightsPage {
    pub highlights: Vec<Highlight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub has_next: bool,
}

/// A public profile as Instagram shows it to signed-out visitors (see [`signed_out_profile`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SignedOutProfile {
    pub profile: InstagramProfile,
    /// Its first posts, known only by their covers and kinds.
    pub posts: Vec<SavedPost>,
    pub highlights: Vec<Highlight>,
    pub cursor: Option<String>,
    pub has_next: bool,
    pub tray_cursor: Option<String>,
    pub tray_has_next: bool,
    /// The piece of the page holding its posts was there.
    pub timeline: bool,
}

const POSTS: &str = "xdt_api__v1__feed__user_timeline_graphql_connection";

/// Private and not followed: Instagram shows no posts.
pub fn is_locked(profile: &InstagramProfile) -> bool {
    profile.is_private && !profile.following
}

fn username_of(o: &JsonObject) -> Option<String> {
    str(o.get("username"))
}

/// `pk`, else `id` (only when `pk` is missing or not an id at all), as a string.
fn id_of(o: &JsonObject) -> Option<String> {
    str(o.get("pk")).or_else(|| str(o.get("id")))
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

/// The shared profile in the page's documents: an account with a friendship status (so not the signed-in one)
/// whose username is the link's, the one with a post count first (suggested accounts and posts' owners have none).
pub fn profile_in<S: AsRef<str>>(documents: &[S], username: &str) -> Option<InstagramProfile> {
    let name = username.to_lowercase();
    let roots = parse_documents(documents);
    let users = objects_in(&roots, |o| {
        is_json(o.get("friendship_status"))
            && username_of(o).map(|u| u.to_lowercase()).as_deref() == Some(&name)
    });
    let user = users
        .iter()
        .find(|u| u.contains_key("media_count"))
        .or(users.first())?;
    let id = non_empty(id_of(user))?;
    Some(InstagramProfile {
        id,
        username: username_of(user).unwrap_or_else(|| username.to_string()),
        full_name: str(user.get("full_name")).unwrap_or_default(),
        is_private: user.get("is_private") == Some(&Json::Bool(true)),
        following: dict_of(user, &["friendship_status"])
            .is_some_and(|f| f.get("following") == Some(&Json::Bool(true))),
        picture: url(user.get("profile_pic_url")),
        post_count: int(user.get("media_count")),
    })
}

/// Every posts connection in the documents, in order, each post once; the cursor is the last connection's.
pub fn profile_posts<S: AsRef<str>>(documents: &[S]) -> Option<ProfilePosts> {
    let roots = parse_documents(documents);
    posts_of(&objects_in(&roots, |o| is_json(o.get(POSTS))))
}

/// The answer to the page's posts request sent again.
pub fn profile_posts_answer(body: &str, status: u16) -> Result<ProfilePosts, SavedError> {
    let answer = Json::Object(answer_of(body, status)?);
    posts_of(&objects_in([&answer], |o| is_json(o.get(POSTS))))
        .ok_or(SavedError::new(SavedErrorKind::BadAnswer))
}

/// The profile's highlights tray (`data.highlights`), in its order; None while the page hasn't sent it.
pub fn highlights_tray<S: AsRef<str>>(documents: &[S]) -> Option<Vec<Highlight>> {
    let roots = parse_documents(documents);
    let trays = objects_in(&roots, |o| {
        matches!(
            dict_of(o, &["highlights"]).and_then(|h| h.get("edges")),
            Some(Json::Array(_))
        )
    });
    let tray = dict_of(trays.last()?, &["highlights"])?;
    Some(
        arr(tray.get("edges"))
            .into_iter()
            .filter_map(|edge| {
                let node = dict_of(edge, &["node"])?;
                let full = str(node.get("id"))?;
                let id = full.strip_prefix("highlight:")?;
                Some(Highlight {
                    id: id.to_string(),
                    title: str(node.get("title")).unwrap_or_default(),
                    cover: url(dict_of(node, &["cover_media", "cropped_image_version"])
                        .and_then(|c| c.get("url"))),
                })
            })
            .collect(),
    )
}

/// The profile as Instagram shows it to everyone (`xig_user_by_igid_v2`): the session is gone.
pub fn signed_out_profile_view<S: AsRef<str>>(documents: &[S], username: &str) -> bool {
    let name = username.to_lowercase();
    let roots = parse_documents(documents);
    !objects_in(&roots, |o| {
        dict_of(o, &["xig_user_by_igid_v2"])
            .and_then(username_of)
            .map(|u| u.to_lowercase())
            .as_deref()
            == Some(&name)
    })
    .is_empty()
}

/// `containers`: the objects holding a posts connection, in document order.
fn posts_of(containers: &[&JsonObject]) -> Option<ProfilePosts> {
    let connections: Vec<&JsonObject> = containers
        .iter()
        .filter_map(|c| dict_of(c, &[POSTS]))
        .collect();
    connection_posts(&connections)
}

/// The posts of connections (`edges[].node`, `page_info`) in order, each post once; the cursor is the last
/// connection's.
pub fn connection_posts(connections: &[&JsonObject]) -> Option<ProfilePosts> {
    let last = connections.last()?;
    let mut posts: Vec<SavedPost> = Vec::new();
    for post in connections.iter().flat_map(|c| edge_posts(c)) {
        if !posts.iter().any(|p| p.id == post.id) {
            posts.push(post);
        }
    }
    let (cursor, has_next) = page_info(last);
    Some(ProfilePosts {
        posts,
        cursor,
        has_next,
    })
}

/// A connection's `page_info`: its end cursor (an empty one is none) and whether more follow.
fn page_info(connection: &JsonObject) -> (Option<String>, bool) {
    let info = dict_of(connection, &["page_info"]);
    let cursor = non_empty(str(info.and_then(|i| i.get("end_cursor"))));
    let has_next = info.is_some_and(|i| i.get("has_next_page") == Some(&Json::Bool(true)));
    (cursor, has_next)
}

fn edge_posts(connection: &JsonObject) -> Vec<SavedPost> {
    arr(connection.get("edges"))
        .into_iter()
        .filter_map(|edge| {
            let node = dict_of(edge, &["node"])?;
            let post = saved_post(node)?;
            let pinned = matches!(node.get("timeline_pinned_user_ids"), Some(Json::Array(ids)) if !ids.is_empty());
            Some(if pinned { SavedPost { pinned: Some(true), ..post } } else { post })
        })
        .collect()
}

/// The signed-out profile page's posts query, by name.
pub const SIGNED_OUT_POSTS_QUERY: &str = "PolarisLoggedOutDesktopWWWProfilePostsTabContentQuery";
/// The signed-out profile page's highlights tray query, by name.
pub const SIGNED_OUT_TRAY_QUERY: &str =
    "PolarisLoggedOutProfileStoryHighlightsTrayContentPaginationQuery";

const TIMELINE: &str = "polaris_ordered_timeline_connection";
const TRAY: &str = "lox_highlights_connection";

/// A public profile as Instagram shows it to signed-out visitors (`data.xig_user_by_username`): the profile, its
/// first posts known only by their covers and kinds, and its highlights, with where each first page ends and
/// whether more follow. The page may hold the profile in pieces (by name with its tray, by id alone with its
/// timeline); `timeline` says whether its posts' piece was there. None when the page doesn't show it that way.
pub fn signed_out_profile<S: AsRef<str>>(
    documents: &[S],
    username: &str,
) -> Option<SignedOutProfile> {
    let name = username.to_lowercase();
    let roots = parse_documents(documents);
    let users: Vec<&JsonObject> = objects_in(&roots, |o| is_json(o.get("xig_user_by_username")))
        .into_iter()
        .filter_map(|o| dict_of(o, &["xig_user_by_username"]))
        .collect();
    let user = users
        .iter()
        .find(|u| username_of(u).map(|n| n.to_lowercase()).as_deref() == Some(&name))?;
    let id = non_empty(id_of(user))?;
    let piece = |key: &str| {
        users
            .iter()
            .find(|u| id_of(u).as_deref() == Some(id.as_str()) && is_json(u.get(key)))
            .copied()
    };
    let profile = InstagramProfile {
        id: id.clone(),
        username: username_of(user).unwrap_or_else(|| username.to_string()),
        full_name: str(user.get("full_name")).unwrap_or_default(),
        is_private: user.get("is_private") == Some(&Json::Bool(true)),
        following: false,
        picture: url(user.get("profile_pic_url")),
        post_count: int(user.get("all_media_count")),
    };
    let timeline = piece(TIMELINE);
    let posts = signed_out_covers(timeline.and_then(|t| dict_of(t, &[TIMELINE])));
    let tray = signed_out_highlights(piece(TRAY).and_then(|t| dict_of(t, &[TRAY])));
    Some(SignedOutProfile {
        profile,
        posts: posts.posts,
        highlights: tray.highlights,
        cursor: posts.cursor,
        has_next: posts.has_next,
        tray_cursor: tray.cursor,
        tray_has_next: tray.has_next,
        timeline: timeline.is_some(),
    })
}

/// An answer to the signed-out posts query: covers (`unread`), the cursor, more or not; fails as
/// [`profile_posts_answer`] does.
pub fn signed_out_posts_answer(body: &str, status: u16) -> Result<ProfilePosts, SavedError> {
    connection_in(body, status, TIMELINE, signed_out_covers)
}

/// An answer to the signed-out tray query: highlights as the tray lists them; fails as
/// [`signed_out_posts_answer`] does.
pub fn signed_out_tray_answer(body: &str, status: u16) -> Result<HighlightsPage, SavedError> {
    connection_in(body, status, TRAY, signed_out_highlights)
}

/// The operation id a script defines for `name`
/// (`__d("<name>_instagramRelayOperation",[],(function(…){x.exports="<digits>"}),null)`).
pub fn relay_operation_id(script: &str, name: &str) -> Option<String> {
    let pattern = format!(
        r#"__d\("{}_instagramRelayOperation",\[\],\(function\([^)]*\)\{{[^}}]*?\.exports="([0-9]+)""#,
        regex::escape(name)
    );
    let found = Regex::new(&pattern).ok()?.captures(script)?;
    Some(found[1].to_string())
}

/// The page's `lsd` token (`"LSD",[],{"token":"…"}` in its HTML).
pub fn page_lsd(html: &str) -> Option<String> {
    static LSD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""LSD",\[\],\{"token":"([^"]+)""#).expect("valid regex"));
    Some(LSD.captures(html)?[1].to_string())
}

/// The first `key` connection in an answer to a signed-out query, read by `read`; pushback and pages instead of
/// answers fail as elsewhere, an answer without the connection is a bad one.
fn connection_in<T>(
    body: &str,
    status: u16,
    key: &str,
    read: impl FnOnce(Option<&JsonObject>) -> T,
) -> Result<T, SavedError> {
    let answer = Json::Object(answer_of(body, status)?);
    let found = objects_in([&answer], |o| is_json(o.get(key)));
    let connection = dict(found.first().and_then(|o| o.get(key)), &[])
        .ok_or(SavedError::new(SavedErrorKind::BadAnswer))?;
    Ok(read(Some(connection)))
}

/// A signed-out posts connection as covers; `has_next` and the cursor from its page info.
fn signed_out_covers(connection: Option<&JsonObject>) -> ProfilePosts {
    let Some(connection) = connection else {
        return ProfilePosts {
            posts: Vec::new(),
            cursor: None,
            has_next: false,
        };
    };
    let posts = arr(connection.get("edges"))
        .into_iter()
        .filter_map(|edge| {
            let node = dict_of(edge, &["node"])?;
            let pk = str(node.get("pk")).or_else(|| {
                str(node.get("id")).map(|id| id.split('_').next().unwrap_or_default().to_string())
            });
            let pk = non_empty(pk)?;
            let code = non_empty(str(node.get("code")))?;
            Some(SavedPost {
                id: pk,
                code: Some(code),
                cover: url(node.get("display_uri")),
                items: Vec::new(),
                pinned: None,
                unread: Some(true),
                media_type: int(node.get("media_type")),
                sign_in_only: None,
                taken_at: None,
                caption: None,
                tagged_users: None,
            })
        })
        .collect();
    let (cursor, has_next) = page_info(connection);
    ProfilePosts {
        posts,
        cursor,
        has_next,
    }
}

/// A signed-out highlights connection (`lox_highlights_connection`) as the tray lists it.
fn signed_out_highlights(connection: Option<&JsonObject>) -> HighlightsPage {
    let Some(connection) = connection else {
        return HighlightsPage {
            highlights: Vec::new(),
            cursor: None,
            has_next: false,
        };
    };
    let highlights = arr(connection.get("edges"))
        .into_iter()
        .filter_map(|edge| {
            let node = dict_of(edge, &["node"])?;
            let full = non_empty(str(node.get("id")))?;
            Some(Highlight {
                id: full.strip_prefix("highlight:").unwrap_or(&full).to_string(),
                title: str(node.get("title")).unwrap_or_default(),
                cover: url(node.get("cover_media_cropped_thumbnail_url")),
            })
        })
        .collect();
    let (cursor, has_next) = page_info(connection);
    HighlightsPage {
        highlights,
        cursor,
        has_next,
    }
}
