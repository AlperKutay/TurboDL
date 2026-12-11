//! Saved feeds and collections (TS `packages/shared/src/instagram/saved.test.ts`).

use turbodl_core::instagram::json::{Json, JsonObject, parse_document};
use turbodl_core::instagram::media::InstagramMediaKind;
use turbodl_core::instagram::saved::{
    SavedCollection, SavedError, SavedErrorKind, SavedPage, SavedPost, SavedSource, push_back,
    saved_collections, saved_page, saved_post, saved_username,
};

const COLLECTION_PAGE: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-collection-page.json"
);
const COLLECTIONS_1: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-collections-1.json");
const COLLECTIONS_2: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-collections-2.json");
const SAVED_PAGE: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-saved-page.json");

use SavedErrorKind::{BadAnswer, Http, RateLimited, SignedOut};

/// The kind and status of the SavedError a call gives, or None.
fn failure<T>(result: Result<T, SavedError>) -> Option<(SavedErrorKind, Option<u16>)> {
    result.err().map(|e| (e.kind, e.status))
}

fn kind<T>(result: Result<T, SavedError>) -> Option<SavedErrorKind> {
    result.err().map(|e| e.kind)
}

fn answer(fields: &str) -> String {
    if fields.is_empty() {
        r#"{"status":"fail"}"#.to_string()
    } else {
        format!(r#"{{"status":"fail",{fields}}}"#)
    }
}

fn object(text: &str) -> JsonObject {
    match parse_document(text) {
        Json::Object(o) => o,
        other => panic!("{other:?}"),
    }
}

#[test]
fn reads_alls_posts_in_order_with_each_items_id_and_the_next_pages_cursor() {
    let page = saved_page(SAVED_PAGE, 200).unwrap();
    assert_eq!(
        page.posts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        vec![
            "3700000000000000001",
            "3700000000000000002",
            "3700000000000000003"
        ]
    );
    assert_eq!(
        page.posts
            .iter()
            .map(|p| p.code.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("DS1post"), Some("DS2reel"), Some("DS3photo")]
    );
    assert_eq!(
        page.posts[0]
            .items
            .iter()
            .map(|i| i.media_id.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("3700000000000000011"), Some("3700000000000000012")]
    );
    // a single photo or video goes by the post's own id
    assert_eq!(
        page.posts[1]
            .items
            .iter()
            .map(|i| i.media_id.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("3700000000000000002")]
    );
    assert!(
        page.posts
            .iter()
            .all(|p| p.cover.as_deref().is_some_and(|c| !c.is_empty()))
    );
    assert_eq!(page.next.as_deref(), Some("QVFE+/next=page_2"));
}

#[test]
fn gives_a_collections_numeric_pk_the_same_id_as_alls_string_one_and_no_cursor_on_the_last_page() {
    let page = saved_page(COLLECTION_PAGE, 200).unwrap();
    assert_eq!(
        page.posts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        vec!["3700000000000000002", "3700000000000000004"]
    );
    assert_eq!(
        page.posts[0].items[0].media_id.as_deref(),
        Some("3700000000000000002")
    );
    assert_eq!(page.next, None);
}

#[test]
fn carries_a_posts_caption_and_tagged_users_from_its_v1_node() {
    let media = object(
        r#"{
            "pk": "3700000000000000009",
            "code": "DS9tags",
            "taken_at": 1790000000,
            "caption": {"text": "Saved hello"},
            "usertags": {"in": [{"user": {"username": "friend_one"}}, {"user": {"username": "friend_two"}}]},
            "image_versions2": {"candidates": [{"url": "https://cdn.example/s9.jpg", "width": 1080, "height": 1080}]}
        }"#,
    );
    let post = saved_post(&media).unwrap();
    assert_eq!(post.taken_at, Some(1790000000));
    assert_eq!(post.caption.as_deref(), Some("Saved hello"));
    assert_eq!(
        post.tagged_users,
        Some(vec!["friend_one".to_string(), "friend_two".to_string()])
    );
}

#[test]
fn keeps_a_carousels_photo_and_video_children_apart() {
    let page = saved_page(SAVED_PAGE, 200).unwrap();
    assert_eq!(
        page.posts[0]
            .items
            .iter()
            .map(|i| i.kind)
            .collect::<Vec<_>>(),
        vec![InstagramMediaKind::Image, InstagramMediaKind::Video]
    );
}

#[test]
fn classifies_instagram_pushing_back_first_rule_first() {
    assert_eq!(failure(saved_page("", 429)), Some((RateLimited, None)));
    assert_eq!(
        kind(saved_page(
            &answer(
                r#""message":"Please wait a few minutes before you try again.","require_login":true"#
            ),
            400
        )),
        Some(RateLimited)
    );
    assert_eq!(
        kind(saved_page(&answer(r#""message":"feedback_required""#), 400)),
        Some(RateLimited)
    );
    assert_eq!(
        kind(saved_page(&answer(r#""spam":true"#), 200)),
        Some(RateLimited)
    );
    assert_eq!(kind(saved_page(&answer(""), 401)), Some(SignedOut));
    assert_eq!(kind(saved_page(&answer(""), 403)), Some(SignedOut));
    assert_eq!(
        kind(saved_page(&answer(r#""require_login":true"#), 400)),
        Some(SignedOut)
    );
    assert_eq!(
        kind(saved_page(&answer(r#""message":"login_required""#), 400)),
        Some(SignedOut)
    );
    assert_eq!(
        kind(saved_page("<!DOCTYPE html><html>Log in</html>", 200)),
        Some(SignedOut)
    );
    // an answer nested deeper than TurboDL reads is none either (and says so on stderr, once)
    let deep = format!(
        r#"{{"status":"ok","items":{}{}}}"#,
        "[".repeat(1000),
        "]".repeat(1000)
    );
    assert_eq!(kind(saved_page(&deep, 200)), Some(SignedOut));
    assert_eq!(failure(saved_page("oops", 500)), Some((Http, Some(500))));
    assert_eq!(
        kind(saved_page(&answer(r#""message":"something else""#), 200)),
        Some(BadAnswer)
    );
}

#[test]
fn push_back_reads_the_message_whatever_its_case() {
    let answer = object(r#"{"message":"Please WAIT"}"#);
    assert_eq!(kind(push_back(Some(&answer), 200)), Some(RateLimited));
    assert_eq!(push_back(None, 204), Ok(()));
    assert_eq!(failure(push_back(None, 199)), Some((Http, Some(199))));
    assert_eq!(failure(push_back(None, 300)), Some((Http, Some(300))));
    // `spam` and `require_login` count only when they are true itself
    assert_eq!(
        push_back(Some(&object(r#"{"spam":"true","require_login":1}"#)), 200),
        Ok(())
    );
}

#[test]
fn says_what_went_wrong_in_words() {
    assert_eq!(
        SavedError::http(500).to_string(),
        "Instagram answered HTTP 500."
    );
    assert_eq!(SavedError::new(SignedOut).to_string(), "signedOut");
    assert_eq!(SavedError::new(RateLimited).to_string(), "rateLimited");
    assert_eq!(SavedError::new(BadAnswer).to_string(), "badAnswer");
    assert_eq!(
        serde_json::to_string(&RateLimited).unwrap(),
        r#""rateLimited""#
    );
}

#[test]
fn reads_the_accounts_username_from_the_edit_profile_form() {
    assert_eq!(
        saved_username(
            r#"{"form_data":{"username":"sample.user"},"status":"ok"}"#,
            200
        )
        .unwrap(),
        "sample.user"
    );
    assert_eq!(
        kind(saved_username(
            r#"{"form_data":{"username":""},"status":"ok"}"#,
            200
        )),
        Some(BadAnswer)
    );
}

#[test]
fn lists_all_first_then_the_owners_collections_without_audio_or_repeats_across_the_pages_documents()
{
    let found = saved_collections(&[COLLECTIONS_1, COLLECTIONS_2]);
    assert_eq!(
        found
            .list
            .iter()
            .map(|c| (c.id.as_str(), c.name.as_str(), c.count, c.is_all))
            .collect::<Vec<_>>(),
        vec![
            ("100", "All posts", Some(40), true),
            ("102", "Trips", Some(12), false),
            ("103", "Recipes", None, false),
            ("104", "Music", Some(3), false),
        ]
    );
    assert!(
        found.list[0]
            .cover
            .as_deref()
            .unwrap()
            .contains("all_320.jpg")
    );
    assert!(found.list[1].cover.as_deref().unwrap().contains("trips_"));
    assert!(!found.has_more);
    assert!(saved_collections(&[COLLECTIONS_1]).has_more);
}

#[test]
fn keeps_a_saved_posts_time_caption_and_tagged_users() {
    let page = saved_page(SAVED_PAGE, 200).unwrap();
    assert_eq!(page.posts[0].taken_at, Some(1790000000));
    assert!(page.posts.iter().all(|p| p.tagged_users.is_some()));
    assert_eq!(page.posts[0].tagged_users, Some(vec![]));
}

#[test]
fn serializes_saved_types_as_the_typescript_shapes() {
    assert_eq!(
        serde_json::to_string(&SavedSource::All).unwrap(),
        r#"{"kind":"all"}"#
    );
    let collection = SavedSource::Collection { id: "102".into() };
    assert_eq!(
        serde_json::to_string(&collection).unwrap(),
        r#"{"kind":"collection","id":"102"}"#
    );
    assert_eq!(
        serde_json::from_str::<SavedSource>(r#"{"kind":"collection","id":"102"}"#).unwrap(),
        collection
    );

    let post = SavedPost {
        id: "1".into(),
        code: Some("C".into()),
        cover: Some("https://c/x.jpg".into()),
        items: vec![],
        pinned: Some(true),
        unread: Some(true),
        media_type: Some(8),
        sign_in_only: Some(true),
        taken_at: Some(5),
        caption: Some("hi".into()),
        tagged_users: Some(vec!["a".into()]),
    };
    let text = r#"{"id":"1","code":"C","cover":"https://c/x.jpg","items":[],"pinned":true,"unread":true,"mediaType":8,"signInOnly":true,"takenAt":5,"caption":"hi","taggedUsers":["a"]}"#;
    assert_eq!(serde_json::to_string(&post).unwrap(), text);
    assert_eq!(serde_json::from_str::<SavedPost>(text).unwrap(), post);
    let bare: SavedPost =
        serde_json::from_str(r#"{"id":"2","items":[],"extra":"ignored"}"#).unwrap();
    assert_eq!(
        serde_json::to_string(&bare).unwrap(),
        r#"{"id":"2","items":[]}"#
    );

    let page = SavedPage {
        posts: vec![bare.clone()],
        next: None,
    };
    assert_eq!(
        serde_json::to_string(&page).unwrap(),
        r#"{"posts":[{"id":"2","items":[]}]}"#
    );
    let page = SavedPage {
        posts: vec![],
        next: Some("n".into()),
    };
    assert_eq!(
        serde_json::to_string(&page).unwrap(),
        r#"{"posts":[],"next":"n"}"#
    );

    let all = SavedCollection {
        id: "100".into(),
        name: "All posts".into(),
        count: Some(40),
        cover: None,
        is_all: true,
    };
    let text = r#"{"id":"100","name":"All posts","count":40,"isAll":true}"#;
    assert_eq!(serde_json::to_string(&all).unwrap(), text);
    assert_eq!(serde_json::from_str::<SavedCollection>(text).unwrap(), all);
}
