//! Profile pages, signed in and signed out (TS `packages/shared/src/instagram/profile.test.ts`).

use turbodl_core::instagram::media::InstagramMediaKind;
use turbodl_core::instagram::profile::{
    Highlight, HighlightsPage, InstagramProfile, ProfilePosts, SIGNED_OUT_POSTS_QUERY,
    SIGNED_OUT_TRAY_QUERY, highlights_tray, is_locked, page_lsd, profile_in, profile_posts,
    profile_posts_answer, relay_operation_id, signed_out_posts_answer, signed_out_profile,
    signed_out_profile_view, signed_out_tray_answer,
};
use turbodl_core::instagram::saved::{SavedError, SavedErrorKind, SavedPost};

const LOCKED_PAGE: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-profile-locked.json"
);
const LOGGED_OUT_PAGE: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-profile-loggedout.json"
);
const NEXT_ANSWER: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-next.json");
const PROFILE_PAGE: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-page.json");

use SavedErrorKind::{BadAnswer, Http, RateLimited, SignedOut};

/// The page's documents, each its own JSON text (the fixture is an array of them).
fn documents(fixture: &str) -> Vec<String> {
    serde_json::from_str(fixture).unwrap()
}

fn page() -> Vec<String> {
    documents(PROFILE_PAGE)
}

fn logged_out() -> Vec<String> {
    documents(LOGGED_OUT_PAGE)
}

fn failure<T>(result: Result<T, SavedError>) -> Option<SavedErrorKind> {
    result.err().map(|e| e.kind)
}

fn codes(posts: &[SavedPost]) -> Vec<&str> {
    posts
        .iter()
        .map(|p| p.code.as_deref().unwrap_or(""))
        .collect()
}

fn highlight(id: &str, title: &str, cover: Option<&str>) -> Highlight {
    Highlight {
        id: id.into(),
        title: title.into(),
        cover: cover.map(Into::into),
    }
}

#[test]
fn reads_the_shared_profile_from_its_page() {
    assert_eq!(
        profile_in(&page(), "sample.user"),
        Some(InstagramProfile {
            id: "5100000000000000001".into(),
            username: "sample.user".into(),
            full_name: "Sample User".into(),
            is_private: false,
            following: false,
            picture: Some("https://cdn.example/sample.jpg".into()),
            post_count: Some(30),
        })
    );
    assert_eq!(
        profile_in(&page(), "Sample.User").map(|p| p.id),
        Some("5100000000000000001".into())
    );
}

#[test]
fn never_takes_the_signed_in_account_or_a_suggested_one_for_the_profile() {
    assert_eq!(profile_in(&page(), "viewer.account"), None);
    assert_eq!(
        profile_in(&page(), "other.user").and_then(|p| p.post_count),
        None
    );
    assert!(profile_in(&page(), "other.user").is_some());
    assert_eq!(profile_in(&page(), "nobody"), None);
}

#[test]
fn takes_the_first_copy_in_sorted_key_order_when_none_has_a_post_count() {
    // `a` sorts before `z` though `z` is written first; a present null post count still counts as one
    let doc = r#"{"z":{"username":"u","pk":"2","friendship_status":{}},"a":{"username":"u","pk":"1","friendship_status":{}}}"#;
    assert_eq!(profile_in(&[doc], "u").map(|p| p.id), Some("1".into()));
    let counted = r#"{"a":{"username":"u","pk":"1","friendship_status":{}},"z":{"username":"u","pk":"2","media_count":null,"friendship_status":{}}}"#;
    assert_eq!(
        profile_in(&[counted], "u").map(|p| (p.id, p.post_count)),
        Some(("2".into(), None))
    );
    // an empty id is no id; `id` stands in for a missing `pk` only
    assert_eq!(
        profile_in(
            &[r#"{"username":"u","pk":"","id":"9","friendship_status":{}}"#],
            "u"
        ),
        None
    );
    assert_eq!(
        profile_in(&[r#"{"username":"u","id":9,"friendship_status":{}}"#], "u").map(|p| p.id),
        Some("9".into())
    );
}

#[test]
fn reads_the_posts_of_every_connection_in_order_each_once_the_cursor_from_the_last() {
    let posts = profile_posts(&page()).unwrap();
    assert_eq!(
        codes(&posts.posts),
        vec!["C0001", "C0002", "C0003", "C0004"]
    );
    assert_eq!(
        posts
            .posts
            .iter()
            .map(|p| p.pinned.unwrap_or(false))
            .collect::<Vec<_>>(),
        vec![true, false, false, false]
    );
    assert_eq!(posts.posts[1].items[0].kind, InstagramMediaKind::Video);
    assert_eq!(
        (posts.cursor.as_deref(), posts.has_next),
        (Some("cursor-2"), true)
    );
}

#[test]
fn leaves_the_home_feed_out() {
    let home: Vec<String> = page()
        .into_iter()
        .filter(|d| d.contains("xdt_api__v1__feed__timeline__connection"))
        .collect();
    assert_eq!(home.len(), 1);
    assert_eq!(profile_posts(&home), None);
}

#[test]
fn reads_a_re_sent_posts_answer_the_same_way_and_instagram_pushing_back_on_it() {
    let next = profile_posts_answer(NEXT_ANSWER, 200).unwrap();
    assert_eq!(codes(&next.posts), vec!["C0005", "C0006"]);
    assert_eq!((next.cursor, next.has_next), (None, false));
    assert_eq!(failure(profile_posts_answer("", 429)), Some(RateLimited));
    assert_eq!(
        failure(profile_posts_answer("<html>Log in</html>", 200)),
        Some(SignedOut)
    );
    assert_eq!(
        failure(profile_posts_answer(r#"{"data":{}}"#, 200)),
        Some(BadAnswer)
    );
}

#[test]
fn reads_the_highlights_tray_in_its_order_and_nothing_while_the_page_hasnt_sent_it() {
    let tray = highlights_tray(&page()).unwrap();
    assert_eq!(tray.len(), 2);
    assert_eq!(
        tray[0],
        highlight(
            "17900000000000002",
            "Summer",
            Some("https://cdn.example/hl02.jpg")
        )
    );
    assert_eq!(
        (tray[1].id.as_str(), tray[1].title.as_str()),
        ("17900000000000003", "Winter")
    );
    assert!(
        tray[1]
            .cover
            .as_deref()
            .unwrap()
            .contains("https://cdn.example/")
    );
    assert_eq!(highlights_tray(&page()[..3]), None);
}

#[test]
fn knows_a_private_profile_it_doesnt_follow_and_shows_none_of_its_posts() {
    let locked = documents(LOCKED_PAGE);
    let profile = profile_in(&locked, "sample.user").unwrap();
    assert!(is_locked(&profile));
    assert_eq!(profile_posts(&locked).map(|p| p.posts), Some(vec![]));
}

#[test]
fn knows_the_profile_as_instagram_shows_it_to_everyone() {
    let everyone =
        r#"{"data":{"xig_user_by_igid_v2":{"username":"sample.user","pk":"5100000000000000001"}}}"#;
    assert!(signed_out_profile_view(&[everyone], "sample.user"));
    assert!(!signed_out_profile_view(&page(), "sample.user"));
}

#[test]
fn reads_the_profile_its_first_posts_as_covers_with_their_kind_and_its_highlights() {
    let found = signed_out_profile(&logged_out(), "Sample.User").unwrap();
    assert_eq!(
        found.profile,
        InstagramProfile {
            id: "5100000000000000001".into(),
            username: "sample.user".into(),
            full_name: "Sample User".into(),
            is_private: false,
            following: false,
            picture: Some("https://cdn.example/sample.jpg".into()),
            post_count: None,
        }
    );
    let covers: Vec<_> = found
        .posts
        .iter()
        .map(|p| {
            (
                p.id.as_str(),
                p.code.as_deref(),
                p.cover.as_deref(),
                p.media_type,
                p.unread,
                p.items.len(),
            )
        })
        .collect();
    assert_eq!(
        covers,
        vec![
            (
                "3800000000000000001",
                Some("C0001"),
                Some("https://cdn.example/c0001.jpg"),
                Some(8),
                Some(true),
                0
            ),
            (
                "3800000000000000002",
                Some("C0002"),
                Some("https://cdn.example/c0002.jpg"),
                Some(2),
                Some(true),
                0
            ),
            (
                "3800000000000000003",
                Some("C0003"),
                Some("https://cdn.example/c0003.jpg"),
                Some(1),
                Some(true),
                0
            ),
        ]
    );
    assert_eq!(
        found.highlights,
        vec![
            highlight(
                "17900000000000002",
                "Summer",
                Some("https://cdn.example/hl02.jpg")
            ),
            highlight(
                "17900000000000003",
                "Winter",
                Some("https://cdn.example/hl03.jpg")
            ),
        ]
    );
}

#[test]
fn says_where_the_first_page_of_posts_and_highlights_ends() {
    let found = signed_out_profile(&logged_out(), "sample.user").unwrap();
    assert_eq!(
        (
            found.cursor.as_deref(),
            found.has_next,
            found.tray_cursor.as_deref(),
            found.tray_has_next
        ),
        (Some("c1"), true, None, false)
    );
    let end: Vec<String> = logged_out()
        .iter()
        .map(|d| {
            d.replace(
                r#""has_next_page": true, "end_cursor": "c1""#,
                r#""has_next_page": false, "end_cursor": null"#,
            )
        })
        .collect();
    let found = signed_out_profile(&end, "sample.user").unwrap();
    assert_eq!((found.cursor, found.has_next), (None, false));
}

#[test]
fn reads_the_posts_from_the_profiles_own_copy_that_holds_only_its_timeline_never_another_accounts()
{
    let page = logged_out();
    // the page holds the profile twice: by name with its tray, and by id alone with the timeline
    assert_eq!(
        page.iter()
            .filter(|d| d.contains("xig_user_by_username"))
            .count(),
        2
    );
    assert_eq!(
        signed_out_profile(&page, "sample.user")
            .unwrap()
            .posts
            .len(),
        3
    );
    let elsewhere: Vec<String> = page
        .iter()
        .map(|d| {
            if d.contains("PostsTabContentQuery") {
                d.replace(r#""5100000000000000001""#, r#""5100000000000000009""#)
            } else {
                d.clone()
            }
        })
        .collect();
    let found = signed_out_profile(&elsewhere, "sample.user").unwrap();
    assert_eq!((found.posts, found.has_next), (vec![], false));
    assert!(
        !signed_out_profile(&page[..2], "sample.user")
            .unwrap()
            .timeline
    );
    assert!(signed_out_profile(&page, "sample.user").unwrap().timeline);
}

#[test]
fn reads_a_profile_held_in_one_piece_its_timeline_beside_its_tray() {
    let page = logged_out();
    let mut whole: serde_json::Value = serde_json::from_str(&page[1]).unwrap();
    let posts_piece: serde_json::Value = serde_json::from_str(&page[2]).unwrap();
    let path = "/require/0/3/1/__bbox/result/data/xig_user_by_username";
    let timeline = posts_piece
        .pointer(&format!("{path}/polaris_ordered_timeline_connection"))
        .unwrap()
        .clone();
    whole
        .pointer_mut(path)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert("polaris_ordered_timeline_connection".into(), timeline);
    let found = signed_out_profile(&[page[0].clone(), whole.to_string()], "sample.user").unwrap();
    assert_eq!(
        (
            found.posts.len(),
            found.cursor.as_deref(),
            found.highlights.len(),
            found.timeline
        ),
        (3, Some("c1"), 2, true)
    );
}

#[test]
fn never_takes_a_suggested_account_for_the_profile_and_finds_nothing_on_a_signed_in_page() {
    assert!(signed_out_profile(&logged_out(), "other.user").is_none());
    assert!(signed_out_profile(&page(), "sample.user").is_none());
}

fn posts_body(count: usize, next: bool) -> String {
    let edges: Vec<serde_json::Value> = (0..count)
        .map(|i| {
            serde_json::json!({"node": {
                "pk": format!("380000000000000{}", 100 + i),
                "code": format!("D{}", 100 + i),
                "display_uri": format!("https://cdn.example/d{i}.jpg"),
                "media_type": if i % 2 == 1 { 2 } else { 1 },
                "carousel_media_count": null,
                "user": {"id": "5100000000000000001", "username": "sample.user"},
            }})
        })
        .collect();
    let page_info = if next {
        serde_json::json!({"end_cursor": "c2", "has_next_page": true})
    } else {
        serde_json::json!({"end_cursor": null, "has_next_page": false})
    };
    serde_json::json!({"data": {"xig_user_by_username": {"polaris_ordered_timeline_connection": {"edges": edges, "page_info": page_info}}}})
        .to_string()
}

#[test]
fn reads_a_posts_answer_covers_the_cursor_and_whether_more_follow() {
    let more = signed_out_posts_answer(&posts_body(12, true), 200).unwrap();
    assert_eq!(more.posts.len(), 12);
    assert_eq!(
        serde_json::to_value(&more.posts[0]).unwrap(),
        serde_json::json!({"id": "380000000000000100", "code": "D100", "cover": "https://cdn.example/d0.jpg", "items": [], "unread": true, "mediaType": 1})
    );
    assert_eq!(more.posts[1].media_type, Some(2));
    assert_eq!((more.cursor.as_deref(), more.has_next), (Some("c2"), true));
    let last = signed_out_posts_answer(&posts_body(3, false), 200).unwrap();
    assert_eq!(
        (last.posts.len(), last.cursor, last.has_next),
        (3, None, false)
    );
}

#[test]
fn reads_a_cover_whose_pk_is_missing_by_the_first_part_of_its_id() {
    let body = r#"{"polaris_ordered_timeline_connection":{"edges":[{"node":{"id":"3800000000000000007_51","code":"D7"}},{"node":{"pk":"","code":"D8"}},{"node":{"pk":"1","code":""}}]}}"#;
    let posts = signed_out_posts_answer(body, 200).unwrap();
    assert_eq!(
        posts
            .posts
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        vec!["3800000000000000007"]
    );
    assert_eq!((posts.cursor, posts.has_next), (None, false));
}

#[test]
fn pushes_back_on_a_posts_answer_like_the_others_and_calls_an_answer_without_the_connection_bad() {
    assert_eq!(failure(signed_out_posts_answer("", 429)), Some(RateLimited));
    assert_eq!(
        failure(signed_out_posts_answer("<html>Log in</html>", 200)),
        Some(SignedOut)
    );
    assert_eq!(failure(signed_out_posts_answer("{}", 500)), Some(Http));
    let stale = r#"{"errors":[{"message":"A server error missing_required_variable_value occured."}],"data":null}"#;
    assert_eq!(
        failure(signed_out_posts_answer(stale, 200)),
        Some(BadAnswer)
    );
}

#[test]
fn reads_a_tray_answer_wherever_it_holds_the_highlights_connection() {
    let body = serde_json::json!({
        "data": {"xig_user_by_username": {"lox_highlights_connection": {
            "edges": [
                {"node": {"id": "highlight:17900000000000009", "title": "Trips", "cover_media_cropped_thumbnail_url": "https://cdn.example/hl09.jpg"}},
                {"node": {"id": "highlight:17900000000000010", "title": "Food"}},
            ],
            "page_info": {"has_next_page": true, "end_cursor": "t2"},
        }}},
    })
    .to_string();
    assert_eq!(
        signed_out_tray_answer(&body, 200).unwrap(),
        HighlightsPage {
            highlights: vec![
                highlight(
                    "17900000000000009",
                    "Trips",
                    Some("https://cdn.example/hl09.jpg")
                ),
                highlight("17900000000000010", "Food", None),
            ],
            cursor: Some("t2".into()),
            has_next: true,
        }
    );
    assert_eq!(failure(signed_out_tray_answer("", 429)), Some(RateLimited));
    assert_eq!(
        failure(signed_out_tray_answer(
            r#"{"data":null,"errors":[{"message":"x"}]}"#,
            200
        )),
        Some(BadAnswer)
    );
}

fn script(params: &str, x: &str) -> String {
    format!(
        r#"__d("PolarisFooQuery_instagramRelayOperation",[],(function({params}){{{x}.exports="25773221932354322"}}),null);"#
    )
}

#[test]
fn finds_the_operation_id_whatever_the_parameter_and_variable_names() {
    assert_eq!(
        relay_operation_id(&script("t,n,r,o,a,i", "a"), "PolarisFooQuery").as_deref(),
        Some("25773221932354322")
    );
    assert_eq!(
        relay_operation_id(
            &format!("x;{}y", script("a,b,c,d,e,f", "e")),
            "PolarisFooQuery"
        )
        .as_deref(),
        Some("25773221932354322")
    );
    assert_eq!(
        relay_operation_id(&script("t,n,r,o,a,i", "a"), "PolarisBarQuery"),
        None
    );
    assert_eq!(relay_operation_id(&script("t,n,r,o,a,i", "a"), "Foo"), None);
}

#[test]
fn finds_the_operation_id_of_a_name_with_regex_characters_literally() {
    let text = r#"__d("A.B_instagramRelayOperation",[],(function(t){t.exports="1"}),null);"#;
    assert_eq!(relay_operation_id(text, "A.B").as_deref(), Some("1"));
    assert_eq!(relay_operation_id(text, "AxB"), None);
    assert_eq!(
        SIGNED_OUT_POSTS_QUERY,
        "PolarisLoggedOutDesktopWWWProfilePostsTabContentQuery"
    );
    assert_eq!(
        SIGNED_OUT_TRAY_QUERY,
        "PolarisLoggedOutProfileStoryHighlightsTrayContentPaginationQuery"
    );
}

#[test]
fn finds_the_lsd_token() {
    assert_eq!(
        page_lsd(r#"..."LSD",[],{"token":"AVq-abc_123"},323..."#).as_deref(),
        Some("AVq-abc_123")
    );
    assert_eq!(page_lsd("<html></html>"), None);
}

#[test]
fn serializes_profile_types_as_the_typescript_shapes() {
    let profile = InstagramProfile {
        id: "1".into(),
        username: "u".into(),
        full_name: "U".into(),
        is_private: true,
        following: false,
        picture: None,
        post_count: Some(3),
    };
    let text = r#"{"id":"1","username":"u","fullName":"U","isPrivate":true,"following":false,"postCount":3}"#;
    assert_eq!(serde_json::to_string(&profile).unwrap(), text);
    assert_eq!(
        serde_json::from_str::<InstagramProfile>(text).unwrap(),
        profile
    );
    assert_eq!(
        serde_json::to_string(&highlight("1", "T", None)).unwrap(),
        r#"{"id":"1","title":"T"}"#
    );
    let posts = ProfilePosts {
        posts: vec![],
        cursor: Some("c".into()),
        has_next: true,
    };
    assert_eq!(
        serde_json::to_string(&posts).unwrap(),
        r#"{"posts":[],"cursor":"c","hasNext":true}"#
    );
}
