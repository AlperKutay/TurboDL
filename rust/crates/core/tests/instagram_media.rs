//! Posts, stories and highlights on Instagram's pages (TS `packages/shared/src/instagram/media.test.ts`).

use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::media::{
    InstagramItem, InstagramMediaKind, PostDetails, is_sign_in_path, logged_out_view, post_details,
    post_items, post_needs_sign_in, story_items,
};

const LOGGED_OUT_REEL: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-reel-loggedout.txt");
const CAROUSEL: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-v1-carousel.json");
const GRAPH_SIDECAR: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-graph-sidecar.json");
const HIGHLIGHT_SHARE: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-highlight-share.json"
);
const POST_DETAILS_PAGE: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-post-details-loggedout.json"
);
const REEL: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-v1-reel.json");
const STORY_REEL: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-story-reel.json");

use InstagramMediaKind::{Image, Video};

/// The file name at the end of an address.
fn file(url: &str) -> String {
    url.rsplit('/')
        .next()
        .unwrap()
        .split('?')
        .next()
        .unwrap()
        .to_string()
}

fn kinds(items: &[InstagramItem]) -> Vec<InstagramMediaKind> {
    items.iter().map(|i| i.kind).collect()
}

fn files(items: &[InstagramItem]) -> Vec<String> {
    items.iter().map(|i| file(&i.url)).collect()
}

fn story(username: &str, item: Option<&str>) -> InstagramLink {
    InstagramLink::Story {
        username: username.into(),
        item: item.map(Into::into),
    }
}

fn highlight(id: &str) -> InstagramLink {
    InstagramLink::Highlight { id: id.into() }
}

#[test]
fn reads_a_carousel_in_order_best_versions_with_previews() {
    let found = post_items(&[CAROUSEL], "C1abcDEF");
    assert_eq!(kinds(&found), vec![Image, Video, Image]);
    assert_eq!(file(&found[0].url), "photo1_1080.jpg");
    assert_eq!((found[0].width, found[0].height), (Some(1080), Some(1350)));
    assert_eq!(file(&found[1].url), "video2_720.mp4");
    assert_eq!((found[1].width, found[1].height), (Some(720), Some(1280)));
    assert_eq!(found[1].duration, Some(12.5));
    assert_eq!(
        file(found[1].thumbnail.as_deref().unwrap_or("")),
        "video2_cover.jpg"
    );
    assert_eq!(file(&found[2].url), "photo3_1080.jpg");
    // Previews use the smallest version that is still at least 320 wide.
    assert_eq!(
        file(found[0].thumbnail.as_deref().unwrap_or("")),
        "photo1_640.jpg"
    );
    assert_eq!(
        file(found[2].thumbnail.as_deref().unwrap_or("")),
        "photo3_320.jpg"
    );
}

#[test]
fn takes_the_post_once_even_when_the_page_sends_it_twice() {
    assert_eq!(post_items(&[CAROUSEL, CAROUSEL], "C1abcDEF").len(), 3);
}

#[test]
fn picks_a_reels_best_version() {
    let found = post_items(&[REEL], "C2reel");
    assert_eq!(found.len(), 1);
    assert_eq!(file(&found[0].url), "reel_1080.mp4");
    assert_eq!(found[0].height, Some(1920));
    assert_eq!(found[0].duration, Some(30.0));
}

#[test]
fn reads_the_older_graphql_shape() {
    let found = post_items(&[GRAPH_SIDECAR], "C3graph");
    assert_eq!(kinds(&found), vec![Image, Video]);
    assert_eq!(file(&found[0].url), "child1_1080.jpg");
    assert_eq!(found[0].width, Some(1080));
    assert_eq!(file(&found[1].url), "child2.mp4");
    assert_eq!(found[1].height, Some(1280));
}

#[test]
fn only_counts_the_post_in_the_address() {
    assert_eq!(post_items(&[CAROUSEL], "ZZZ"), vec![]);
    // a page holding two posts gives each its own items
    assert_eq!(
        files(&post_items(&[CAROUSEL, REEL], "C2reel")),
        vec!["reel_1080.mp4"]
    );
    assert_eq!(post_items(&[CAROUSEL, REEL], "C1abcDEF").len(), 3);
}

#[test]
fn reads_a_public_post_from_the_signed_out_page() {
    let found = post_items(&[LOGGED_OUT_REEL], "DReel123");
    assert_eq!(kinds(&found), vec![Video]);
    assert_eq!(found[0].media_id.as_deref(), Some("3900000000000000001"));
}

#[test]
fn knows_a_post_the_signed_out_page_hides_needs_a_sign_in() {
    let gated =
        r#"{"data":{"xig_polaris_media":{"code":"DGated1","if_not_gated_logged_out":null}}}"#;
    assert!(post_needs_sign_in(&[gated], "DGated1"));
    assert!(!post_needs_sign_in(&[LOGGED_OUT_REEL], "DReel123"));
    // the key has to be there and null: missing is not gated
    assert!(!post_needs_sign_in(&[r#"{"code":"DGated1"}"#], "DGated1"));
    assert!(logged_out_view(&[LOGGED_OUT_REEL]));
    assert!(!logged_out_view(&[CAROUSEL]));
}

#[test]
fn finds_a_storys_reel_and_marks_the_shared_item() {
    let found = story_items(
        &[STORY_REEL],
        &story("someone", Some("4010000000000000002")),
    );
    assert_eq!(kinds(&found), vec![Video, Image]);
    assert_eq!(
        found
            .iter()
            .map(|i| i.shared.unwrap_or(false))
            .collect::<Vec<_>>(),
        vec![false, true]
    );
    assert_eq!(file(&found[0].url), "story_one.mp4");
    assert_eq!((found[0].width, found[0].height), (Some(640), Some(1136)));
    assert_eq!(found[0].duration, Some(20.0));
    assert_eq!(file(&found[1].url), "story_two_1080.jpg");
}

#[test]
fn finds_an_accounts_current_stories_by_its_name_marking_none_as_shared() {
    let found = story_items(&[STORY_REEL], &story("someone", None));
    assert_eq!(files(&found), vec!["story_one.mp4", "story_two_1080.jpg"]);
    assert_eq!(
        found
            .iter()
            .map(|i| i.shared.unwrap_or(false))
            .collect::<Vec<_>>(),
        vec![false, false]
    );
    assert_eq!(
        found.iter().map(|i| i.owner.as_deref()).collect::<Vec<_>>(),
        vec![Some("someone"), Some("someone")]
    );
    assert_eq!(
        story_items(&[STORY_REEL], &story("someone_else", None)),
        vec![]
    );
}

#[test]
fn finds_a_highlight_in_reels_media_and_in_the_connection_a_share_links_page_uses() {
    assert_eq!(
        files(&story_items(&[STORY_REEL], &highlight("17900000000000001"))),
        vec!["highlight_one_1080.jpg"]
    );
    let summer = story_items(&[HIGHLIGHT_SHARE], &highlight("17900000000000002"));
    assert_eq!(kinds(&summer), vec![Video, Image]);
    assert_eq!(file(&summer[0].url), "summer_one.mp4");
    assert_eq!(summer[0].duration, Some(9.5));
    assert_eq!(
        files(&story_items(
            &[HIGHLIGHT_SHARE],
            &highlight("17900000000000003")
        )),
        vec!["winter_one_1080.jpg"]
    );
}

#[test]
fn keeps_each_storys_pk() {
    let found = story_items(&[HIGHLIGHT_SHARE], &highlight("17900000000000002"));
    assert_eq!(
        found
            .iter()
            .map(|i| i.media_id.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("3900000000000000011"), Some("3900000000000000012")]
    );
}

#[test]
fn finds_nothing_before_the_data_arrives() {
    let none: [&str; 0] = [];
    assert_eq!(
        story_items(&none, &story("someone", Some("4010000000000000002"))),
        vec![]
    );
}

#[test]
fn finds_no_story_items_for_links_that_are_not_stories() {
    assert_eq!(
        story_items(&[STORY_REEL], &InstagramLink::Post { code: "DS1".into() }),
        vec![]
    );
}

#[test]
fn names_the_account_a_post_a_story_and_a_highlight_belong_to() {
    assert_eq!(
        post_items(&[CAROUSEL], "C1abcDEF")
            .iter()
            .map(|i| i.owner.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("someone"); 3]
    );
    assert_eq!(
        story_items(&[HIGHLIGHT_SHARE], &highlight("17900000000000003"))
            .iter()
            .map(|i| i.owner.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("someone")]
    );
}

#[test]
fn reads_a_posts_time_caption_owner_and_tagged_users_from_its_signed_out_page() {
    // the page holds stub copies of the post first; only the full one carries a time
    assert_eq!(
        post_details(&[POST_DETAILS_PAGE], "P1detail"),
        PostDetails {
            taken_at: Some(1790000400),
            caption: Some("A synthetic caption #test".into()),
            owner: Some("someone".into()),
            tagged_users: vec!["friend_one".into(), "friend_two".into()],
            pinned: None,
        }
    );
}

#[test]
fn prefers_the_copy_with_taken_at_over_a_stub_whose_caption_has_created_at() {
    // the page's timeline stub comes first, with a caption time but no tags
    let found = post_details(&[POST_DETAILS_PAGE], "P1detail");
    assert_eq!(found.taken_at, Some(1790000400));
    assert_eq!(found.tagged_users, vec!["friend_one", "friend_two"]);
}

#[test]
fn falls_back_to_the_captions_time_and_leaves_the_time_out_without_either() {
    let post = |extra: &str| format!(r#"{{"code":"P2","user":{{"username":"someone"}},{extra}}}"#);
    assert_eq!(
        post_details(
            &[post(r#""caption":{"text":"hi","created_at":1790000500}"#)],
            "P2"
        )
        .taken_at,
        Some(1790000500)
    );
    assert_eq!(
        post_details(&[post(r#""caption":{"text":"hi"}"#)], "P2"),
        PostDetails {
            taken_at: None,
            caption: Some("hi".into()),
            owner: Some("someone".into()),
            tagged_users: vec![],
            pinned: None,
        }
    );
}

#[test]
fn reads_a_pinned_posts_flag_when_the_object_carries_the_pin_list() {
    let page = r#"{"code":"P3","taken_at":1790000600,"user":{"username":"someone"},"timeline_pinned_user_ids":["1"]}"#;
    assert_eq!(post_details(&[page], "P3").pinned, Some(true));
}

#[test]
fn gives_empty_details_for_a_post_that_isnt_on_the_page() {
    assert_eq!(
        post_details(&[POST_DETAILS_PAGE], "Pmissing"),
        PostDetails::default()
    );
}

#[test]
fn takes_the_first_copy_in_sorted_key_order_not_in_the_order_written() {
    // both copies carry taken_at; `a` sorts before `z` though `z` is written first
    let page = r#"{"z":{"code":"P4","taken_at":1,"caption":{"text":"z"}},"a":{"code":"P4","taken_at":2,"caption":{"text":"a"}}}"#;
    let found = post_details(&[page], "P4");
    assert_eq!(
        (found.taken_at, found.caption.as_deref()),
        (Some(2), Some("a"))
    );
    // an object comes before what it holds
    let nested = r#"{"code":"P5","taken_at":1,"inner":{"code":"P5","taken_at":2}}"#;
    assert_eq!(post_details(&[nested], "P5").taken_at, Some(1));
}

#[test]
fn leaves_empty_captions_owners_and_tags_out() {
    let page = r#"{"code":"P6","taken_at":1,"caption":{"text":""},"user":{"username":""},"usertags":{"in":[{"user":{"username":""}},{"user":{"username":"x"}},{"user":{"username":"x"}}]}}"#;
    assert_eq!(
        post_details(&[page], "P6"),
        PostDetails {
            taken_at: Some(1),
            caption: None,
            owner: None,
            tagged_users: vec!["x".into()],
            pinned: None
        }
    );
}

#[test]
fn knows_instagrams_sign_in_and_check_pages() {
    assert!(is_sign_in_path("/accounts/login/"));
    assert!(is_sign_in_path("/accounts/login/?next=/"));
    assert!(is_sign_in_path("/challenge/action/"));
    assert!(!is_sign_in_path("/accounts/edit/"));
    assert!(!is_sign_in_path("/sample.user/"));
}

#[test]
fn serializes_items_and_details_as_the_typescript_shapes() {
    let item = InstagramItem {
        kind: Video,
        url: "https://cdn.example/v.mp4".into(),
        width: Some(720),
        height: Some(1280),
        duration: Some(12.5),
        thumbnail: Some("https://cdn.example/t.jpg".into()),
        media_id: Some("3900000000000000011".into()),
        shared: Some(true),
        owner: Some("someone".into()),
    };
    let text = r#"{"kind":"video","url":"https://cdn.example/v.mp4","width":720,"height":1280,"duration":12.5,"thumbnail":"https://cdn.example/t.jpg","mediaId":"3900000000000000011","shared":true,"owner":"someone"}"#;
    assert_eq!(serde_json::to_string(&item).unwrap(), text);
    assert_eq!(serde_json::from_str::<InstagramItem>(text).unwrap(), item);
    let bare = InstagramItem {
        kind: Image,
        url: "https://cdn.example/p.jpg".into(),
        width: None,
        height: None,
        duration: None,
        thumbnail: None,
        media_id: None,
        shared: None,
        owner: None,
    };
    assert_eq!(
        serde_json::to_string(&bare).unwrap(),
        r#"{"kind":"image","url":"https://cdn.example/p.jpg"}"#
    );
    // fields a newer build writes are ignored
    assert_eq!(
        serde_json::from_str::<InstagramItem>(
            r#"{"kind":"image","url":"https://cdn.example/p.jpg","later":1}"#
        )
        .unwrap(),
        bare
    );
    let details = PostDetails {
        taken_at: Some(1),
        caption: Some("c".into()),
        tagged_users: vec!["a".into()],
        owner: None,
        pinned: Some(true),
    };
    assert_eq!(
        serde_json::to_string(&details).unwrap(),
        r#"{"takenAt":1,"caption":"c","taggedUsers":["a"],"pinned":true}"#
    );
}
