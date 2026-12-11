//! Profile save options and profile names (TS `packages/shared/src/instagram/options.test.ts`).

use turbodl_core::instagram::media::InstagramMediaKind::{Image, Video};
use turbodl_core::instagram::options::{
    DEFAULT_SAVE_OPTIONS, JobOptions, MEDIA_KINDS, ProfileSaveOptions, TAGGED_AVAILABLE,
    effective_save_options, media_kinds, profile_name, profile_url, save_job_options,
    save_options_problem,
};

#[test]
fn maps_photos_and_videos_to_media_kinds() {
    assert_eq!(media_kinds(true, false), vec![Image]);
    assert_eq!(media_kinds(true, true), vec![Image, Video]);
    assert_eq!(media_kinds(false, false), vec![]);
    assert_eq!(MEDIA_KINDS, [Image, Video]);
}

#[test]
fn names_why_a_backup_cannot_start() {
    assert_eq!(save_options_problem(&DEFAULT_SAVE_OPTIONS), None);
    assert_eq!(
        save_options_problem(&ProfileSaveOptions {
            posts: false,
            highlights: false,
            tagged: false,
            ..DEFAULT_SAVE_OPTIONS
        }),
        Some("Pick at least one of posts, highlights and tagged posts.")
    );
    assert_eq!(
        save_options_problem(&ProfileSaveOptions {
            photos: false,
            videos: false,
            ..DEFAULT_SAVE_OPTIONS
        }),
        Some("Pick photos, videos or both.")
    );
}

// backups can save tagged posts
const _: () = assert!(TAGGED_AVAILABLE);

#[test]
fn takes_tagged_posts_only_with_a_session() {
    assert!(!effective_save_options(&DEFAULT_SAVE_OPTIONS, false).tagged);
    assert!(effective_save_options(&DEFAULT_SAVE_OPTIONS, true).tagged);
    assert_eq!(
        effective_save_options(
            &ProfileSaveOptions {
                tagged: false,
                ..DEFAULT_SAVE_OPTIONS
            },
            true
        ),
        ProfileSaveOptions {
            tagged: false,
            ..DEFAULT_SAVE_OPTIONS
        }
    );
}

#[test]
fn turns_save_options_into_job_options_leaving_out_the_apis_defaults() {
    assert_eq!(
        save_job_options(&DEFAULT_SAVE_OPTIONS),
        JobOptions {
            highlights: Some(true),
            tagged: Some(true),
            ..JobOptions::default()
        }
    );
    assert_eq!(
        save_job_options(&ProfileSaveOptions {
            posts: false,
            tagged: false,
            videos: false,
            ..DEFAULT_SAVE_OPTIONS
        }),
        JobOptions {
            posts: Some(false),
            highlights: Some(true),
            videos: Some(false),
            ..JobOptions::default()
        }
    );
    assert_eq!(
        serde_json::to_string(&save_job_options(&ProfileSaveOptions {
            posts: false,
            tagged: false,
            videos: false,
            ..DEFAULT_SAVE_OPTIONS
        }))
        .unwrap(),
        r#"{"highlights":true,"posts":false,"videos":false}"#
    );
}

#[test]
fn takes_a_profile_link_or_a_username_typed_in_and_nothing_else() {
    assert_eq!(profile_name("@Sample.User").as_deref(), Some("sample.user"));
    assert_eq!(
        profile_name("https://www.instagram.com/Sample.User/?igsh=x").as_deref(),
        Some("sample.user")
    );
    assert_eq!(
        profile_name(" @sample_user.2 ").as_deref(),
        Some("sample_user.2")
    );
    assert_eq!(profile_name("sample.user").as_deref(), Some("sample.user"));
    for text in [
        "https://www.instagram.com/p/C1abcDEF/",
        "https://example.com/sample.user",
        "a-b",
        "not a name!",
        "",
        "@",
    ] {
        assert_eq!(profile_name(text), None, "{text:?}");
    }
}

#[test]
fn reads_names_with_ascii_letters_only_and_any_scheme_case() {
    // the Kelvin sign and the long s match [a-z] under Unicode case folding, not in JavaScript
    assert_eq!(profile_name("\u{212a}elvin"), None);
    assert_eq!(profile_name("\u{17f}ample"), None);
    assert_eq!(
        profile_name("HTTPS://instagram.com/Sample"),
        Some("sample".into())
    );
    assert_eq!(
        profile_name("\u{feff}sample\u{3000}"),
        Some("sample".into())
    );
    assert_eq!(profile_name(&"a".repeat(30)), Some("a".repeat(30)));
    assert_eq!(profile_name(&"a".repeat(31)), None);
}

#[test]
fn encodes_the_name() {
    assert_eq!(
        profile_url("demo.person"),
        "https://www.instagram.com/demo.person/"
    );
    assert_eq!(profile_url("a b"), "https://www.instagram.com/a%20b/");
    assert_eq!(
        profile_url("a/b?c#d"),
        "https://www.instagram.com/a%2Fb%3Fc%23d/"
    );
    assert_eq!(
        profile_url("-_.!~*'()é"),
        "https://www.instagram.com/-_.!~*'()%C3%A9/"
    );
}

#[test]
fn serializes_save_options_as_the_typescript_shape() {
    let text = r#"{"posts":true,"highlights":false,"tagged":true,"photos":true,"videos":false}"#;
    let options = ProfileSaveOptions {
        highlights: false,
        videos: false,
        ..DEFAULT_SAVE_OPTIONS
    };
    assert_eq!(serde_json::to_string(&options).unwrap(), text);
    assert_eq!(
        serde_json::from_str::<ProfileSaveOptions>(text).unwrap(),
        options
    );
    assert_eq!(ProfileSaveOptions::default(), DEFAULT_SAVE_OPTIONS);
}
