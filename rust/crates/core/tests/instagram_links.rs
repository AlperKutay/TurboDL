//! Instagram addresses (TS `packages/shared/src/instagram/links.test.ts`).

use turbodl_core::instagram::links::{InstagramLink, parse_instagram_link};

fn ig(path: &str) -> Option<InstagramLink> {
    parse_instagram_link(&format!("https://www.instagram.com{path}"))
}

fn post(code: &str) -> Option<InstagramLink> {
    Some(InstagramLink::Post { code: code.into() })
}

fn story(username: &str, item: Option<&str>) -> Option<InstagramLink> {
    Some(InstagramLink::Story {
        username: username.into(),
        item: item.map(Into::into),
    })
}

fn highlight(id: &str) -> Option<InstagramLink> {
    Some(InstagramLink::Highlight { id: id.into() })
}

fn profile(username: &str) -> Option<InstagramLink> {
    Some(InstagramLink::Profile {
        username: username.into(),
    })
}

fn saved(username: &str) -> Option<InstagramLink> {
    Some(InstagramLink::Saved {
        username: username.into(),
    })
}

#[test]
fn tells_posts_stories_highlights_profiles_and_saved_pages_apart() {
    assert_eq!(ig("/p/C1abcDEF/"), post("C1abcDEF"));
    assert_eq!(ig("/reel/C2reel/?igsh=abc"), post("C2reel"));
    assert_eq!(ig("/reels/C2reel/"), post("C2reel"));
    assert_eq!(ig("/tv/C4tv/"), post("C4tv"));
    assert_eq!(ig("/sample.user/p/C1abcDEF/"), post("C1abcDEF"));
    assert_eq!(ig("/sample.user/reel/C2reel/"), post("C2reel"));
    assert_eq!(
        ig("/stories/sample.user/4010000000000000002?utm_source=ig_story_item_share"),
        story("sample.user", Some("4010000000000000002"))
    );
    assert_eq!(ig("/stories/Sample.User/"), story("sample.user", None));
    assert_eq!(
        ig("/stories/sample.user?igsh=abc"),
        story("sample.user", None)
    );
    assert_eq!(
        ig("/stories/highlights/17900000000000001/"),
        highlight("17900000000000001")
    );
    assert_eq!(
        ig("/s/aGlnaGxpZ2h0OjE3OTAwMDAwMDAwMDAwMDAy?obrf=b2JyZg"),
        highlight("17900000000000002")
    );
    assert_eq!(ig("/Sample.User/"), profile("sample.user"));
    assert_eq!(ig("/sample_user/reels/"), profile("sample_user"));
    assert_eq!(ig("/sample.user/tagged/"), profile("sample.user"));
    assert_eq!(ig("/sample.user/saved/"), saved("sample.user"));
    assert_eq!(ig("/sample.user/saved/all-posts/"), saved("sample.user"));
    assert_eq!(
        parse_instagram_link("https://instagram.com/sample.user"),
        profile("sample.user")
    );
}

#[test]
fn leaves_instagrams_own_pages_and_other_sites_alone() {
    for word in [
        "explore",
        "accounts",
        "direct",
        "about",
        "legal",
        "developer",
        "challenge",
        "reels",
        "stories",
        "p",
    ] {
        assert_eq!(ig(&format!("/{word}/")), None, "{word}");
    }
    assert_eq!(ig("/"), None);
    assert_eq!(ig("/stories/highlights/"), None);
    assert_eq!(ig("/stories/sample-user/"), None);
    assert_eq!(ig(&format!("/{}", "a".repeat(31))), None);
    assert_eq!(ig("/sample-user"), None);
    assert_eq!(
        parse_instagram_link("https://example.com/p/C1abcDEF/"),
        None
    );
    assert_eq!(parse_instagram_link("not a url"), None);
}

#[test]
fn decodes_share_codes_padded_or_not_url_safe_or_not() {
    let code = |c: &str| parse_instagram_link(&format!("https://www.instagram.com/s/{c}"));
    assert_eq!(
        code("aGlnaGxpZ2h0OjE3OTAwMDAwMDAwMDAwMDAyMQ=="),
        highlight("179000000000000021")
    );
    assert_eq!(
        code("aGlnaGxpZ2h0OjE3OTAwMDAwMDAwMDAwMDAyMQ"),
        highlight("179000000000000021")
    );
    assert_eq!(code("cmVlbDoxNzkwMDAwMDAwMDAwMDAwMg=="), None);
    assert_eq!(code("not-base64!"), None);
    assert_eq!(code("aGlnaGxpZ2h0Og"), None);
}

#[test]
fn decodes_share_codes_as_atob_does() {
    let code = |c: &str| parse_instagram_link(&format!("https://www.instagram.com/s/{c}"));
    // "highlight:1" with its last character's spare bits set: atob ignores them
    assert_eq!(code("aGlnaGxpZ2h0OjF"), highlight("1"));
    // URL-safe alphabet: "highlight:1>?" encodes with `+` and `/`, sent as `-` and `_`
    assert_eq!(code("aGlnaGxpZ2h0OjE-Pw"), highlight("1>?"));
    // bytes past ASCII come back one character each (Latin-1), as atob gives them
    assert_eq!(code("aGlnaGxpZ2h0Ov8"), highlight("\u{ff}"));
    // one character too many for base64
    assert_eq!(code("aGlnaGxpZ2h0OjE3O"), None);
}

#[test]
fn serializes_as_the_typescript_union() {
    let cases = [
        (
            InstagramLink::Post { code: "C1".into() },
            r#"{"kind":"post","code":"C1"}"#,
        ),
        (
            InstagramLink::Story {
                username: "a".into(),
                item: Some("1".into()),
            },
            r#"{"kind":"story","username":"a","item":"1"}"#,
        ),
        (
            InstagramLink::Story {
                username: "a".into(),
                item: None,
            },
            r#"{"kind":"story","username":"a"}"#,
        ),
        (
            InstagramLink::Highlight { id: "17".into() },
            r#"{"kind":"highlight","id":"17"}"#,
        ),
        (
            InstagramLink::Profile {
                username: "a".into(),
            },
            r#"{"kind":"profile","username":"a"}"#,
        ),
        (
            InstagramLink::Saved {
                username: "a".into(),
            },
            r#"{"kind":"saved","username":"a"}"#,
        ),
    ];
    for (link, text) in cases {
        assert_eq!(serde_json::to_string(&link).unwrap(), text);
        assert_eq!(serde_json::from_str::<InstagramLink>(text).unwrap(), link);
    }
}
