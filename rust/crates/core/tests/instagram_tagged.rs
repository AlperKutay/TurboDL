//! Tagged posts (TS `packages/shared/src/instagram/tagged.test.ts`).

use turbodl_core::instagram::media::InstagramMediaKind;
use turbodl_core::instagram::profile::ProfilePosts;
use turbodl_core::instagram::saved::SavedErrorKind;
use turbodl_core::instagram::tagged::{has_tagged_connection, tagged_answer, tagged_posts};

const GRAPHQL: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-tagged-graphql.json"
);
const REST: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-tagged-rest.json");
const PROFILE_PAGE: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-page.json");

const NONE: [&str; 0] = [];

/// The page's documents, each its own JSON text (the fixture is an array of them).
fn documents(fixture: &str) -> Vec<String> {
    serde_json::from_str(fixture).unwrap()
}

#[test]
fn reads_a_usertags_connection_by_its_shape() {
    let found = tagged_posts(&[GRAPHQL], &NONE).unwrap();
    assert_eq!(
        found
            .posts
            .iter()
            .map(|p| (p.id.as_str(), p.code.as_deref()))
            .collect::<Vec<_>>(),
        vec![
            ("3400000000000000001", Some("T1carOUS")),
            ("3400000000000000002", Some("T2vidEO"))
        ]
    );
    assert_eq!(
        found.posts[0]
            .items
            .iter()
            .map(|i| i.kind)
            .collect::<Vec<_>>(),
        vec![InstagramMediaKind::Image, InstagramMediaKind::Video]
    );
    assert_eq!(
        (found.cursor.as_deref(), found.has_next),
        (Some("QVFDtagged-next"), true)
    );
}

#[test]
fn reads_the_rest_feed_from_the_usertags_addresss_answers_with_next_max_id_as_the_cursor() {
    let found = tagged_posts(&NONE, &[REST]).unwrap();
    assert_eq!(
        found
            .posts
            .iter()
            .map(|p| p.code.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("T1carOUS"), Some("T2vidEO")]
    );
    assert_eq!(
        (found.cursor.as_deref(), found.has_next),
        (Some("3400000000000000002_501"), true)
    );
}

#[test]
fn ignores_a_rest_feed_that_didnt_come_from_the_usertags_address() {
    // the account's own feeds look the same
    assert_eq!(tagged_posts(&[REST], &NONE), None);
    // a usertags connection is read wherever it is
    assert_eq!(
        tagged_posts(&[REST, GRAPHQL], &NONE)
            .and_then(|p| p.cursor)
            .as_deref(),
        Some("QVFDtagged-next")
    );
}

#[test]
fn takes_a_numeric_next_max_id_and_needs_a_cursor_for_more() {
    let found = tagged_posts(
        &NONE,
        &[r#"{"items":[],"more_available":true,"next_max_id":12345}"#],
    )
    .unwrap();
    assert_eq!(
        (found.cursor.as_deref(), found.has_next),
        (Some("12345"), true)
    );
    assert_eq!(
        tagged_posts(&NONE, &[r#"{"items":[],"more_available":true}"#]),
        Some(ProfilePosts {
            posts: vec![],
            cursor: None,
            has_next: false
        })
    );
    assert_eq!(
        tagged_posts(
            &NONE,
            &[r#"{"items":[],"more_available":false,"next_max_id":"x"}"#]
        )
        .map(|p| p.has_next),
        Some(false)
    );
}

#[test]
fn takes_the_last_rest_feed_and_writes_a_numeric_cursor_as_javascript_does() {
    let feeds = [
        r#"{"items":[],"more_available":true,"next_max_id":"first"}"#,
        r#"{"items":[],"more_available":true,"next_max_id":1.5}"#,
    ];
    assert_eq!(
        tagged_posts(&NONE, &feeds)
            .and_then(|p| p.cursor)
            .as_deref(),
        Some("1.5")
    );
    // an empty cursor still says more follow, though there is none to send
    let empty = tagged_posts(
        &NONE,
        &[r#"{"items":[],"more_available":true,"next_max_id":""}"#],
    )
    .unwrap();
    assert_eq!((empty.cursor, empty.has_next), (None, true));
}

#[test]
fn is_none_for_the_profiles_own_timeline() {
    assert_eq!(tagged_posts(&documents(PROFILE_PAGE), &NONE), None);
}

#[test]
fn reads_an_objects_usertags_connections_in_the_order_its_keys_were_written() {
    let edge = |code: &str| {
        format!(
            r#"{{"node":{{"pk":"{code}1","code":"{code}","image_versions2":{{"candidates":[{{"url":"https://c/{code}.jpg","width":1,"height":1}}]}}}}}}"#
        )
    };
    let doc = format!(
        r#"{{"data":{{"zz_usertags":{{"edges":[{}],"page_info":{{"end_cursor":"from-zz","has_next_page":true}}}},"AA_UserTags":{{"edges":[{}],"page_info":{{"end_cursor":"from-aa","has_next_page":false}}}},"other":{{"edges":[]}}}}}}"#,
        edge("Z"),
        edge("A")
    );
    assert!(has_tagged_connection(&doc));
    let found = tagged_posts(&[doc.as_str()], &NONE).unwrap();
    // the last connection is the one written last, not the last in sorted order
    assert_eq!(
        found
            .posts
            .iter()
            .map(|p| p.code.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("Z"), Some("A")]
    );
    assert_eq!(
        (found.cursor.as_deref(), found.has_next),
        (Some("from-aa"), false)
    );
    // a key naming user tags whose value has no edges list is not a connection
    assert!(!has_tagged_connection(r#"{"usertags":{"edges":{}}}"#));
    assert!(
        documents(PROFILE_PAGE)
            .iter()
            .all(|d| !has_tagged_connection(d))
    );
}

#[test]
fn reads_either_answer() {
    assert_eq!(tagged_answer(GRAPHQL, 200).unwrap().posts.len(), 2);
    assert_eq!(
        tagged_answer(REST, 200).unwrap().cursor.as_deref(),
        Some("3400000000000000002_501")
    );
}

#[test]
fn throws_as_profile_posts_answer_does() {
    let kind = |body: &str, status: u16| tagged_answer(body, status).err().map(|e| e.kind);
    assert_eq!(
        kind(
            r#"{"status":"fail","message":"Please wait a few minutes"}"#,
            429
        ),
        Some(SavedErrorKind::RateLimited)
    );
    assert_eq!(
        kind("<html>login</html>", 200),
        Some(SavedErrorKind::SignedOut)
    );
    assert_eq!(kind(r#"{"data":{}}"#, 200), Some(SavedErrorKind::BadAnswer));
}
