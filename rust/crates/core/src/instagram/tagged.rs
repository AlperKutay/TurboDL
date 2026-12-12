//! Tagged posts (TS `tagged.ts`).

use super::json::{
    Json, JsonObject, arr, dict_of, is_array, js_number_string, objects_in, parse_documents,
};
use super::profile::{ProfilePosts, connection_posts};
use super::saved::{SavedError, SavedErrorKind, answer_of, saved_post};

/// The connections under keys that name user tags (`xdt_api__v1__usertags__user_id__feed_connection` and the
/// like), in the order the object wrote its keys.
fn connections_in(o: &JsonObject) -> Vec<&JsonObject> {
    o.keys()
        // /usertags/i: ASCII letters only, as in JavaScript
        .filter(|key| key.to_ascii_lowercase().contains("usertags"))
        .filter_map(|key| dict_of(o, &[key.as_str()]))
        .filter(|c| is_array(c.get("edges")))
        .collect()
}

/// The REST feed (`/api/v1/usertags/<id>/feed/`): `items` of media, with `more_available`.
fn is_rest_feed(o: &JsonObject) -> bool {
    is_array(o.get("items")) && matches!(o.get("more_available"), Some(Json::Bool(_)))
}

fn rest_posts(feed: &JsonObject) -> ProfilePosts {
    let posts = arr(feed.get("items"))
        .into_iter()
        .filter_map(saved_post)
        .collect();
    let cursor = match feed.get("next_max_id") {
        Some(Json::String(s)) => Some(s.clone()),
        Some(Json::Number(n)) => Some(js_number_string(*n)),
        _ => None,
    };
    // an empty cursor still says more follow, though it isn't kept
    let has_next = feed.get("more_available") == Some(&Json::Bool(true)) && cursor.is_some();
    ProfilePosts {
        posts,
        cursor: cursor.filter(|c| !c.is_empty()),
        has_next,
    }
}

/// Tagged posts: a usertags connection among `roots`' objects first, else the last REST feed among
/// `rest_roots`'.
fn posts_in(roots: &[Json], rest_roots: &[Json]) -> Option<ProfilePosts> {
    let connections: Vec<&JsonObject> = objects_in(roots, |o| !connections_in(o).is_empty())
        .into_iter()
        .flat_map(connections_in)
        .collect();
    if let Some(posts) = connection_posts(&connections) {
        return Some(posts);
    }
    objects_in(rest_roots, is_rest_feed)
        .last()
        .map(|feed| rest_posts(feed))
}

/// Whether the answer holds a usertags connection (a key naming user tags whose value has `edges`), by the shape
/// [`tagged_posts`] reads.
pub fn has_tagged_connection(answer: &str) -> bool {
    let roots = parse_documents(&[answer]);
    !objects_in(&roots, |o| !connections_in(o).is_empty()).is_empty()
}

/// The posts the signed-in tagged page shows (nobody has seen that page's queries): a connection under a
/// `usertags` key in any of the page's documents, or the REST feed's `items` in an answer from the usertags address
/// (`usertags`; the account's own REST feeds have the same shape). None while neither is there.
pub fn tagged_posts<S: AsRef<str>, T: AsRef<str>>(
    documents: &[S],
    usertags: &[T],
) -> Option<ProfilePosts> {
    posts_in(&parse_documents(documents), &parse_documents(usertags))
}

/// The answer to the tagged page's own paging request sent again; fails as `profile_posts_answer` does.
pub fn tagged_answer(body: &str, status: u16) -> Result<ProfilePosts, SavedError> {
    let roots = [Json::Object(answer_of(body, status)?)];
    posts_in(&roots, &roots).ok_or(SavedError::new(SavedErrorKind::BadAnswer))
}
