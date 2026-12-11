//! Posts, stories and highlights on Instagram's pages (TS `media.ts`).

use serde::{Deserialize, Serialize};

use super::json::{
    Json, JsonObject, arr, dict, dict_of, int, is_array, num, objects_in, parse_documents, str, url,
};
use super::links::InstagramLink;

/// Same values as [`InstagramItem::kind`] (named apart from the capture protocol's `MediaKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstagramMediaKind {
    Image,
    Video,
}

/// One photo or video of a post or story, at its best version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramItem {
    pub kind: InstagramMediaKind,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// A small version for pickers (at least 320 wide), or a video's cover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    /// Instagram's `pk`; backups and file names go by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    /// The story a story link points at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
    /// The account it belongs to, when the page says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

impl InstagramItem {
    fn new(kind: InstagramMediaKind, url: String) -> Self {
        Self {
            kind,
            url,
            width: None,
            height: None,
            duration: None,
            thumbnail: None,
            media_id: None,
            shared: None,
            owner: None,
        }
    }

    /// With its account, when there is one (an empty name is none).
    fn owned_by(mut self, owner: Option<&str>) -> Self {
        if let Some(owner) = owner.filter(|o| !o.is_empty()) {
            self.owner = Some(owner.to_string());
        }
        self
    }
}

/// The post with this `code`, in either shape Instagram's pages use: the v1 API (`code`, `carousel_media`,
/// `video_versions`, `image_versions2`) or the older GraphQL one (`shortcode`, `edge_sidecar_to_children`,
/// `display_resources`). The first copy of the post that carries media counts; other posts on the page don't.
pub fn post_items<S: AsRef<str>>(documents: &[S], code: &str) -> Vec<InstagramItem> {
    let roots = parse_documents(documents);
    let posts = objects_in(&roots, |o| {
        str(o.get("code")).as_deref() == Some(code)
            || str(o.get("shortcode")).as_deref() == Some(code)
    });
    for post in posts {
        let items = if post.contains_key("code") {
            v1_items(post)
        } else {
            graph_items(post)
        };
        if !items.is_empty() {
            return items;
        }
    }
    Vec::new()
}

const REELS_CONNECTION: &str = "xdt_api__v1__feed__reels_media__connection";

/// A story's or highlight's items. Story pages list reels as `reels_media`; a share link's page as the nodes of
/// `xdt_api__v1__feed__reels_media__connection`. Links that are neither a story nor a highlight have none.
pub fn story_items<S: AsRef<str>>(documents: &[S], link: &InstagramLink) -> Vec<InstagramItem> {
    let (username, shared, highlight) = match link {
        InstagramLink::Story { username, item } => (Some(username.as_str()), item.as_deref(), None),
        InstagramLink::Highlight { id } => (None, None, Some(format!("highlight:{id}"))),
        _ => return Vec::new(),
    };
    let roots = parse_documents(documents);
    let listed = objects_in(&roots, |o| is_array(o.get("reels_media")))
        .into_iter()
        .flat_map(|o| arr(o.get("reels_media")));
    let connected = objects_in(&roots, |o| dict(o.get(REELS_CONNECTION), &[]).is_some())
        .into_iter()
        .flat_map(|o| arr(dict(o.get(REELS_CONNECTION), &[]).and_then(|c| c.get("edges"))))
        .filter_map(|edge| dict_of(edge, &["node"]));
    let reels: Vec<&JsonObject> = listed.chain(connected).collect();
    let reel = match (&highlight, username) {
        (Some(full), _) => reels
            .iter()
            .find(|r| str(r.get("id")).as_deref() == Some(full.as_str())),
        // the story a story link names; an account's stories link names none
        (None, Some(username)) => shared
            .and_then(|shared| {
                reels.iter().find(|r| {
                    arr(r.get("items"))
                        .iter()
                        .any(|item| str(item.get("pk")).as_deref() == Some(shared))
                })
            })
            .or_else(|| {
                reels.iter().find(|r| {
                    str(dict_of(r, &["user"]).and_then(|u| u.get("username"))).as_deref()
                        == Some(username)
                        && str(r.get("reel_type")).as_deref() != Some("highlight_reel")
                })
            }),
        (None, None) => None,
    };
    let Some(reel) = reel else {
        return Vec::new();
    };
    let owner = str(dict_of(reel, &["user"]).and_then(|u| u.get("username")))
        .or(username.map(String::from));
    arr(reel.get("items"))
        .into_iter()
        .filter_map(|media| {
            let mut item = v1_item(media)?.owned_by(owner.as_deref());
            if shared.is_some() && str(media.get("pk")).as_deref() == shared {
                item.shared = Some(true);
            }
            Some(item)
        })
        .collect()
}

/// A carousel's children, or the post itself, each at its best version, with the post's account.
pub fn v1_items(post: &JsonObject) -> Vec<InstagramItem> {
    let children = arr(post.get("carousel_media"));
    let owner = str(dict_of(post, &["user"]).and_then(|u| u.get("username")));
    let media = if children.is_empty() {
        vec![post]
    } else {
        children
    };
    media
        .into_iter()
        .filter_map(|m| Some(v1_item(m)?.owned_by(owner.as_deref())))
        .collect()
}

pub fn v1_item(media: &JsonObject) -> Option<InstagramItem> {
    let pictures = candidates(media);
    let picture = widest(&pictures, "width", "height", "url");
    let video = widest(&arr(media.get("video_versions")), "width", "height", "url");
    let media_id = str(media.get("pk"));
    if let Some(video) = video {
        // Some pages list versions without sizes; the media's own size is the one saved then.
        return Some(InstagramItem {
            width: video.width.or_else(|| int(media.get("original_width"))),
            height: video.height.or_else(|| int(media.get("original_height"))),
            duration: num(media.get("video_duration")),
            thumbnail: picture.map(|p| p.url),
            media_id,
            ..InstagramItem::new(InstagramMediaKind::Video, video.url)
        });
    }
    let picture = picture?;
    Some(InstagramItem {
        width: picture.width,
        height: picture.height,
        thumbnail: Some(preview(&pictures).unwrap_or_else(|| picture.url.clone())),
        media_id,
        ..InstagramItem::new(InstagramMediaKind::Image, picture.url)
    })
}

/// A media's `image_versions2.candidates`.
pub(crate) fn candidates(media: &JsonObject) -> Vec<&JsonObject> {
    arr(dict_of(media, &["image_versions2"]).and_then(|d| d.get("candidates")))
}

/// The smallest version still at least 320 wide, for pickers.
pub fn preview(candidates: &[&JsonObject]) -> Option<String> {
    let mut best: Option<(String, i64)> = None;
    for c in candidates {
        let address = url(c.get("url"));
        let width = int(c.get("width")).unwrap_or(0);
        if let Some(address) = address
            && width >= 320
            && best.as_ref().is_none_or(|(_, w)| width < *w)
        {
            best = Some((address, width));
        }
    }
    best.map(|(address, _)| address)
}

fn graph_items(post: &JsonObject) -> Vec<InstagramItem> {
    let edges: Vec<&JsonObject> =
        arr(dict_of(post, &["edge_sidecar_to_children"]).and_then(|d| d.get("edges")))
            .into_iter()
            .filter_map(|e| dict_of(e, &["node"]))
            .collect();
    let owner = str(dict_of(post, &["owner"]).and_then(|o| o.get("username")));
    let nodes = if edges.is_empty() { vec![post] } else { edges };
    nodes
        .into_iter()
        .filter_map(|n| Some(graph_item(n)?.owned_by(owner.as_deref())))
        .collect()
}

fn graph_item(node: &JsonObject) -> Option<InstagramItem> {
    let cover = url(node.get("display_url"));
    let video = url(node.get("video_url"));
    if node.get("is_video") == Some(&Json::Bool(true))
        && let Some(video) = video
    {
        let size = dict_of(node, &["dimensions"]);
        return Some(InstagramItem {
            width: int(size.and_then(|s| s.get("width"))),
            height: int(size.and_then(|s| s.get("height"))),
            duration: num(node.get("video_duration")),
            thumbnail: cover,
            ..InstagramItem::new(InstagramMediaKind::Video, video)
        });
    }
    if let Some(best) = widest(
        &arr(node.get("display_resources")),
        "config_width",
        "config_height",
        "src",
    ) {
        return Some(InstagramItem {
            width: best.width,
            height: best.height,
            ..InstagramItem::new(InstagramMediaKind::Image, best.url)
        });
    }
    cover.map(|cover| InstagramItem::new(InstagramMediaKind::Image, cover))
}

struct Version {
    url: String,
    width: Option<i64>,
    height: Option<i64>,
}

/// The version with the largest area (sizes missing count as 0); the first of equals.
fn widest(list: &[&JsonObject], w: &str, h: &str, u: &str) -> Option<Version> {
    let mut best: Option<(Version, f64)> = None;
    for entry in list {
        let Some(address) = url(entry.get(u)) else {
            continue;
        };
        let width = int(entry.get(w));
        let height = int(entry.get(h));
        let area = width.unwrap_or(0) as f64 * height.unwrap_or(0) as f64;
        if best.as_ref().is_none_or(|(_, best_area)| area > *best_area) {
            best = Some((
                Version {
                    url: address,
                    width,
                    height,
                },
                area,
            ));
        }
    }
    best.map(|(version, _)| version)
}

/// What a post's page says about it beyond its media.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostDetails {
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// Everyone tagged in the post or in any of a carousel's items, once each, in page order.
    pub tagged_users: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Set only when the page lists the post among the account's pinned ones (signed-in pages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

/// A post's time, caption, owner and tagged users, from its page. Signed-out pages repeat the post's `code` in
/// several objects, stubs among them (a stub's caption may carry a time, but not the tags); the full v1 copy
/// carries `taken_at`. So the first copy with `taken_at` wins, else the first whose caption has `created_at`, else
/// the first with a caption or tags. The older GraphQL shape isn't read: no page was seen using it. A post that
/// isn't on the page gives no details.
pub fn post_details<S: AsRef<str>>(documents: &[S], code: &str) -> PostDetails {
    let roots = parse_documents(documents);
    let copies = objects_in(&roots, |o| str(o.get("code")).as_deref() == Some(code));
    fn caption(o: &JsonObject) -> Option<&JsonObject> {
        dict_of(o, &["caption"])
    }
    let post = copies
        .iter()
        .find(|o| int(o.get("taken_at")).is_some())
        .or_else(|| {
            copies
                .iter()
                .find(|o| int(caption(o).and_then(|c| c.get("created_at"))).is_some())
        })
        .or_else(|| {
            copies.iter().find(|o| {
                str(caption(o).and_then(|c| c.get("text"))).is_some()
                    || dict_of(o, &["usertags"]).is_some()
            })
        });
    let Some(post) = post else {
        return PostDetails::default();
    };
    let pinned =
        matches!(post.get("timeline_pinned_user_ids"), Some(Json::Array(ids)) if !ids.is_empty());
    PostDetails {
        pinned: pinned.then_some(true),
        ..v1_details(post)
    }
}

/// A v1 post's time, caption, owner and tagged users (the post's and its carousel items'); `pinned` left out.
pub fn v1_details(media: &JsonObject) -> PostDetails {
    let caption = dict_of(media, &["caption"]);
    let taken_at =
        int(media.get("taken_at")).or_else(|| int(caption.and_then(|c| c.get("created_at"))));
    let text = str(caption.and_then(|c| c.get("text"))).filter(|t| !t.is_empty());
    let owner =
        str(dict_of(media, &["user"]).and_then(|u| u.get("username"))).filter(|o| !o.is_empty());
    let mut tagged_users: Vec<String> = Vec::new();
    for m in std::iter::once(media).chain(arr(media.get("carousel_media"))) {
        for tag in arr(dict_of(m, &["usertags"]).and_then(|t| t.get("in"))) {
            if let Some(name) = str(dict_of(tag, &["user"]).and_then(|u| u.get("username")))
                && !name.is_empty()
                && !tagged_users.contains(&name)
            {
                tagged_users.push(name);
            }
        }
    }
    PostDetails {
        taken_at,
        caption: text,
        tagged_users,
        owner,
        pinned: None,
    }
}

/// The signed-out page keeps a post it won't show (age-restricted, private) as an empty `if_not_gated_logged_out`.
pub fn post_needs_sign_in<S: AsRef<str>>(documents: &[S], code: &str) -> bool {
    let roots = parse_documents(documents);
    !objects_in(&roots, |o| {
        str(o.get("code")).as_deref() == Some(code)
            && o.get("if_not_gated_logged_out") == Some(&Json::Null)
    })
    .is_empty()
}

/// Instagram served the page as to a signed-out visitor (the session TurboDL keeps no longer works).
pub fn logged_out_view<S: AsRef<str>>(documents: &[S]) -> bool {
    documents
        .iter()
        .any(|d| d.as_ref().contains("PolarisLoggedOut"))
}

/// Instagram's sign-in and check pages.
pub fn is_sign_in_path(pathname: &str) -> bool {
    pathname.starts_with("/accounts/login") || pathname.starts_with("/challenge")
}
