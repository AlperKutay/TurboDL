//! The jobs API's contract: its request parsers (TS `test/api-routes.test.ts`'s parse cases, the routes' half comes
//! with the bridge), `parseIsoTime` (TS `packages/shared/src/api.test.ts`), and the JSON shapes clients read.

use serde_json::{Value, json};
use turbodl_core::api::{
    API_FILE, API_VERSION, ApiFile, ApiInfo, ApiLaunch, InstagramLoginResult, ListOptions,
    ListRequest, api_features, parse_iso_time, parse_iso_time_ms, parse_job_request,
    parse_list_request, posix_is_absolute, since_seconds, win32_is_absolute,
};
use turbodl_core::instagram::media::InstagramMediaKind;
use turbodl_core::instagram::options::{JobOptions, ProfileSaveOptions};
use turbodl_core::instagram::post_list::{InstagramPostInfo, InstagramPostItem};
use turbodl_core::instagram::profile_list::ListWait;
use turbodl_core::jobs::model::{
    Job, JobEvent, JobEventBody, JobKind, JobProgress, JobReason, JobRequest, JobState,
};

/// An absolute folder on this platform, as Node's `path.isAbsolute` reads it here.
const DIR: &str = if cfg!(windows) {
    "C:\\downloads"
} else {
    "/downloads"
};

fn job_error(body: Value) -> String {
    parse_job_request(&body).expect_err(&body.to_string())
}

fn list_error(body: Value) -> String {
    parse_list_request(&body).expect_err(&body.to_string())
}

// --- parseIsoTime ---

#[test]
fn accepts_iso_times() {
    for (input, expected) in [
        ("2026-10-01", "2026-10-01T00:00:00.000Z"),
        ("2026-10-01T12:30Z", "2026-10-01T12:30:00.000Z"),
        ("2026-10-01T12:30:15.5+03:00", "2026-10-01T09:30:15.500Z"),
    ] {
        assert_eq!(parse_iso_time(input).as_deref(), Some(expected), "{input}");
    }
}

#[test]
fn rejects_anything_else_as_a_time() {
    for input in [
        "1",
        "2026",
        "October 1",
        "1/2/2026",
        "2026-01-01T00:00:00",
        "2026-13-01",
        "2026-02-30",
        "2026-02-30T10:00Z",
        "",
    ] {
        assert_eq!(parse_iso_time(input), None, "{input:?}");
    }
}

/// What V8 gives for the edges the TS tests leave out (pinned with `node -e`): a fraction past 3 digits is cut, not
/// rounded; an offset may carry the time out of the 4-digit years; hours, minutes, seconds and offsets out of range,
/// and digits that aren't ASCII, are refused.
#[test]
fn reads_times_at_their_edges_as_javascript_does() {
    for (input, expected) in [
        (
            "2026-10-01T12:30:15.123456789Z",
            Some("2026-10-01T12:30:15.123Z"),
        ),
        (
            "2026-10-01T12:30:15.9999Z",
            Some("2026-10-01T12:30:15.999Z"),
        ),
        (
            "0000-01-01T00:30+01:00",
            Some("-000001-12-31T23:30:00.000Z"),
        ),
        (
            "9999-12-31T23:30-01:00",
            Some("+010000-01-01T00:30:00.000Z"),
        ),
        ("2024-02-29", Some("2024-02-29T00:00:00.000Z")),
        (
            "2026-10-01T23:59:59-23:59",
            Some("2026-10-02T23:58:59.000Z"),
        ),
        ("2026-10-01T12:30-00:00", Some("2026-10-01T12:30:00.000Z")),
        ("0000-02-29", Some("0000-02-29T00:00:00.000Z")),
        ("2000-02-29T00:00Z", Some("2000-02-29T00:00:00.000Z")),
        ("1900-02-29T00:00Z", None),
        ("2026-02-29", None),
        ("2026-04-31T10:00Z", None),
        ("2026-00-01", None),
        ("2026-10-00", None),
        ("2026-10-01T24:00Z", None),
        ("2026-10-01T12:60Z", None),
        ("2026-10-01T12:30:60Z", None),
        ("2026-10-01T12:30+24:00", None),
        ("2026-10-01T12:30+03:60", None),
        ("2026-10-01T12:30:15.1234567890Z", None),
        ("2026-10-01T12:30:15.Z", None),
        ("2026-10-01T12:30z", None),
        ("2026-10-01 12:30Z", None),
        ("2026-10-01\n", None),
        ("２０２６-10-01", None),
    ] {
        assert_eq!(parse_iso_time(input).as_deref(), expected, "{input:?}");
    }
}

/// `parse_iso_time`'s time in ms, for what it reads, and nothing for what it refuses.
#[test]
fn gives_the_times_it_reads_in_ms() {
    assert_eq!(
        parse_iso_time_ms("2026-10-10T03:00+03:00"),
        Some(1_791_590_400_000)
    );
    assert_eq!(parse_iso_time_ms("2026-10-10"), Some(1_791_590_400_000));
    assert_eq!(
        parse_iso_time_ms("0000-01-01T00:30:00+01:00"),
        Some(-62_167_221_000_000)
    );
    assert_eq!(parse_iso_time_ms("2026-02-30"), None);
    assert_eq!(parse_iso_time_ms("+010000-01-01T00:30:00.000Z"), None);
}

/// A post list's `since` (the text `parse_iso_time` kept) in Unix seconds, as the TS
/// `Math.floor(Date.parse(since) / 1000)`: years written with six digits are read too, and a time before 1970 rounds
/// down. Every value pinned with `node`.
#[test]
fn reads_a_lists_since_as_javascripts_date_parse_does() {
    for (since, seconds) in [
        ("2026-10-10T00:00:00.000Z", Some(1_791_590_400)),
        ("-000001-12-31T23:30:00.000Z", Some(-62_167_221_000)),
        ("+010000-01-01T00:30:00.000Z", Some(253_402_302_600)),
        ("1969-12-31T23:59:59.500Z", Some(-1)),
        ("1969-12-31T23:59:59.999Z", Some(-1)),
        ("0000-01-01T00:00:00.000Z", Some(-62_167_219_200)),
        ("-271821-04-20T00:00:00.000Z", Some(-8_640_000_000_000)),
        ("+275760-09-13T00:00:00.000Z", Some(8_640_000_000_000)),
        ("2026-10-10", Some(1_791_590_400)),
        ("nonsense", None),
        // what JS refuses, or what no JS date holds
        ("-000000-01-01T00:00:00.000Z", None),
        ("+275760-09-13T00:00:00.001Z", None),
    ] {
        assert_eq!(since_seconds(since), seconds, "{since}");
    }
    // each text `parse_iso_time` writes reads back as the time it was given
    for input in ["0000-01-01T00:30:00+01:00", "9999-12-31T23:30:00-01:00"] {
        let ms = parse_iso_time_ms(input).unwrap();
        assert_eq!(
            since_seconds(&parse_iso_time(input).unwrap()),
            Some(ms.div_euclid(1000)),
            "{input}"
        );
    }
}

// --- path.isAbsolute ---

#[test]
fn reads_absolute_paths_as_node_does_on_each_platform() {
    for (path, absolute) in [
        ("C:\\x", true),
        ("c:/x", true),
        ("\\x", true),
        ("/x", true),
        ("\\\\server\\share", true),
        ("C:", false),
        ("C:x", false),
        ("x\\y", false),
        ("relative/dir", false),
        ("", false),
    ] {
        assert_eq!(win32_is_absolute(path), absolute, "win32 {path:?}");
    }
    for (path, absolute) in [
        ("/x", true),
        ("/", true),
        ("C:\\x", false),
        ("\\x", false),
        ("relative/dir", false),
        ("", false),
    ] {
        assert_eq!(posix_is_absolute(path), absolute, "posix {path:?}");
    }
}

// --- parseJobRequest ---

#[test]
fn reads_a_job_request_and_leaves_out_what_it_does_not_know() {
    let request = parse_job_request(&json!({
        "url": "https://example.com/a.zip",
        "dir": DIR,
        "name": "a.zip",
        "options": { "audio": true },
        "extra": 1,
    }))
    .unwrap();
    assert_eq!(
        request,
        JobRequest {
            url: "https://example.com/a.zip".into(),
            dir: Some(DIR.into()),
            name: Some("a.zip".into()),
            options: Some(JobOptions {
                audio: Some(true),
                ..JobOptions::default()
            }),
        }
    );
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({ "url": "https://example.com/a.zip", "dir": DIR, "name": "a.zip", "options": { "audio": true } })
    );
    assert_eq!(
        parse_job_request(&json!({ "url": "http://example.com/a" })).unwrap(),
        JobRequest::url("http://example.com/a")
    );
}

#[test]
fn answers_400_for_a_bad_url_a_relative_dir_a_bad_max_height_and_conflicting_options() {
    let url = "https://example.com/a";
    for (body, error) in [
        (json!({ "url": "ftp://example.com/a" }), "url"),
        (
            json!({ "url": url, "dir": "relative/dir" }),
            "dir must be an absolute path",
        ),
        (json!({ "url": url, "name": "" }), "name"),
        (json!({ "url": url, "options": "x" }), "options"),
        (
            json!({ "url": url, "options": { "audio": "yes" } }),
            "options",
        ),
        (
            json!({ "url": url, "options": { "maxHeight": 0 } }),
            "maxHeight",
        ),
        (
            json!({ "url": url, "options": { "maxHeight": 720.5 } }),
            "maxHeight",
        ),
        (
            json!({ "url": url, "options": { "collections": [] } }),
            "collections",
        ),
        (
            json!({ "url": url, "options": { "highlights": true, "highlightsOnly": true } }),
            "highlights and highlightsOnly can't both be set",
        ),
        (
            json!({ "url": url, "options": { "collections": ["a"], "allCollections": true } }),
            "collections and allCollections can't both be set",
        ),
    ] {
        assert_eq!(job_error(body), error);
    }
}

#[test]
fn refuses_profile_options_that_save_nothing_or_contradict_each_other() {
    let err =
        |options: Value| job_error(json!({ "url": "https://example.com/a", "options": options }));
    assert_eq!(
        err(json!({ "photos": false, "videos": false })),
        "photos and videos can't both be off"
    );
    assert_eq!(
        err(json!({ "posts": false })),
        "nothing to save: posts is off and neither highlights nor tagged is on"
    );
    assert_eq!(
        err(json!({ "highlightsOnly": true, "posts": false })),
        "highlightsOnly can't be combined with posts"
    );
    assert_eq!(
        err(json!({ "highlightsOnly": true, "posts": true })),
        "highlightsOnly can't be combined with posts"
    );
    for extra in [
        json!({ "posts": true }),
        json!({ "tagged": true }),
        json!({ "photos": false }),
        json!({ "videos": false }),
    ] {
        let mut options = extra.as_object().unwrap().clone();
        options.insert("postsOnly".into(), json!(true));
        assert_eq!(
            err(Value::Object(options)),
            "postsOnly can't be combined with posts, tagged, photos or videos"
        );
    }
    assert_eq!(err(json!({ "posts": "no" })), "options");
}

#[test]
fn accepts_profile_options_that_leave_something_to_save() {
    for options in [
        json!({ "posts": false, "tagged": true }),
        json!({ "posts": false, "highlights": true }),
        json!({ "photos": false }),
        json!({ "videos": false, "tagged": false }),
    ] {
        let request =
            parse_job_request(&json!({ "url": "https://example.com/a", "options": options }))
                .unwrap();
        assert_eq!(
            serde_json::to_value(request.options.unwrap()).unwrap(),
            options
        );
    }
}

#[test]
fn accepts_a_posts_only_request_with_since_limit_and_known() {
    let request = parse_job_request(&json!({
        "url": "https://www.instagram.com/someone/",
        "options": { "postsOnly": true, "since": "2026-01-02T03:04:05+02:00", "limit": 50, "known": ["abc", "def"] },
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({
            "url": "https://www.instagram.com/someone/",
            "options": { "postsOnly": true, "since": "2026-01-02T01:04:05.000Z", "limit": 50, "known": ["abc", "def"] },
        })
    );
    let options = request.options.unwrap();
    assert_eq!(
        (options.posts_only, options.limit, options.known.as_deref()),
        (
            Some(true),
            Some(50),
            Some(&["abc".to_string(), "def".to_string()][..])
        )
    );
}

#[test]
fn answers_400_for_a_bad_posts_only_request() {
    let known_over: Vec<&str> = vec!["a"; 10_001];
    for (name, options, error) in [
        (
            "a since nobody can read",
            json!({ "postsOnly": true, "since": "not a date" }),
            "since",
        ),
        (
            "a non-string since",
            json!({ "postsOnly": true, "since": 5 }),
            "since",
        ),
        (
            "a numeric-string since",
            json!({ "postsOnly": true, "since": "1" }),
            "since",
        ),
        (
            "a non-ISO since",
            json!({ "postsOnly": true, "since": "October 1" }),
            "since",
        ),
        (
            "a since without an offset",
            json!({ "postsOnly": true, "since": "2026-01-01T00:00:00" }),
            "since",
        ),
        (
            "a zero limit",
            json!({ "postsOnly": true, "limit": 0 }),
            "limit",
        ),
        (
            "a fractional limit",
            json!({ "postsOnly": true, "limit": 1.5 }),
            "limit",
        ),
        (
            "a limit over 100000",
            json!({ "postsOnly": true, "limit": 100_001 }),
            "limit",
        ),
        (
            "known that is not an array",
            json!({ "postsOnly": true, "known": "abc" }),
            "known",
        ),
        (
            "known with an empty code",
            json!({ "postsOnly": true, "known": [""] }),
            "known",
        ),
        (
            "known with a code over 64 characters",
            json!({ "postsOnly": true, "known": ["a".repeat(65)] }),
            "known",
        ),
        (
            "known with a non-string",
            json!({ "postsOnly": true, "known": [1] }),
            "known",
        ),
        (
            "known with over 10000 codes",
            json!({ "postsOnly": true, "known": known_over }),
            "known",
        ),
        (
            "since without postsOnly",
            json!({ "since": "2026-01-01" }),
            "since, limit and known need postsOnly",
        ),
        (
            "limit without postsOnly",
            json!({ "limit": 5 }),
            "since, limit and known need postsOnly",
        ),
        (
            "known without postsOnly",
            json!({ "known": ["a"] }),
            "since, limit and known need postsOnly",
        ),
        (
            "postsOnly with highlights",
            json!({ "postsOnly": true, "highlights": true }),
            "postsOnly can't be combined with highlights or collections",
        ),
        (
            "postsOnly with highlightsOnly",
            json!({ "postsOnly": true, "highlightsOnly": true }),
            "postsOnly can't be combined with highlights or collections",
        ),
        (
            "postsOnly with collections",
            json!({ "postsOnly": true, "collections": ["a"] }),
            "postsOnly can't be combined with highlights or collections",
        ),
        (
            "postsOnly with allCollections",
            json!({ "postsOnly": true, "allCollections": true }),
            "postsOnly can't be combined with highlights or collections",
        ),
    ] {
        assert_eq!(
            job_error(json!({ "url": "https://www.instagram.com/someone/", "options": options })),
            error,
            "{name}"
        );
    }
}

/// What the TS reads that its tests leave out: a field set to `null` is not a field left out, numbers are JS numbers
/// (`1080.0` is a whole number), lengths count UTF-16 units, the first wrong field in the TS order answers, and the
/// combinations go by a value's presence or its truth as the TS writes them.
#[test]
fn reads_a_job_request_as_the_typescript_does_where_its_tests_do_not_look() {
    let url = "https://example.com/a";
    for (body, error) in [
        (json!([]), "body"),
        (json!("x"), "body"),
        (json!(null), "body"),
        (json!({}), "url"),
        (json!({ "url": 5 }), "url"),
        (json!({ "url": "not a link" }), "url"),
        (
            json!({ "url": format!("https://example.com/{}", "a".repeat(16_000)) }),
            "url",
        ),
        (
            json!({ "url": url, "dir": null }),
            "dir must be an absolute path",
        ),
        (
            json!({ "url": url, "dir": "" }),
            "dir must be an absolute path",
        ),
        (
            json!({ "url": url, "dir": 5 }),
            "dir must be an absolute path",
        ),
        (json!({ "url": url, "name": null }), "name"),
        (json!({ "url": url, "name": "x".repeat(256) }), "name"),
        (json!({ "url": url, "options": null }), "options"),
        (json!({ "url": url, "options": [] }), "options"),
        (
            json!({ "url": url, "options": { "audio": null } }),
            "options",
        ),
        (
            json!({ "url": url, "options": { "maxHeight": null } }),
            "maxHeight",
        ),
        (
            json!({ "url": url, "options": { "maxHeight": "720" } }),
            "maxHeight",
        ),
        (
            json!({ "url": url, "options": { "maxHeight": 100_001 } }),
            "maxHeight",
        ),
        (
            json!({ "url": url, "options": { "maxHeight": -720 } }),
            "maxHeight",
        ),
        // the booleans come first, then maxHeight, collections, since, limit and known
        (
            json!({ "url": url, "options": { "maxHeight": 0, "videos": "no" } }),
            "options",
        ),
        (
            json!({ "url": url, "options": { "collections": [], "maxHeight": 0 } }),
            "maxHeight",
        ),
        (
            json!({ "url": url, "options": { "since": "x", "collections": [] } }),
            "collections",
        ),
        (
            json!({ "url": url, "options": { "limit": 0, "since": "x" } }),
            "since",
        ),
        (
            json!({ "url": url, "options": { "known": [""], "limit": 0 } }),
            "limit",
        ),
        (
            json!({ "url": url, "options": { "collections": ["a".repeat(201)] } }),
            "collections",
        ),
        (
            json!({ "url": url, "options": { "collections": vec!["a"; 51] } }),
            "collections",
        ),
        (
            json!({ "url": url, "options": { "collections": [1] } }),
            "collections",
        ),
        (
            json!({ "url": url, "options": { "postsOnly": true, "since": "x".repeat(101) } }),
            "since",
        ),
        (
            json!({ "url": url, "options": { "postsOnly": true, "since": null } }),
            "since",
        ),
        (
            json!({ "url": url, "options": { "known": [] } }),
            "since, limit and known need postsOnly",
        ),
        (
            json!({ "url": url, "options": { "postsOnly": false, "limit": 5 } }),
            "since, limit and known need postsOnly",
        ),
        (
            json!({ "url": url, "options": { "highlightsOnly": true, "posts": true, "photos": false, "videos": false } }),
            "highlightsOnly can't be combined with posts",
        ),
    ] {
        assert_eq!(job_error(body.clone()), error, "{body}");
    }
    // a value that is false is no conflict where the TS asks for its truth
    let options = |options: Value| {
        parse_job_request(&json!({ "url": url, "options": options }))
            .map(|r| serde_json::to_value(r.options.unwrap()).unwrap())
    };
    for ok in [
        json!({ "postsOnly": true, "highlights": false, "highlightsOnly": false, "allCollections": false }),
        json!({ "postsOnly": true, "known": [] }),
        json!({ "highlights": false, "highlightsOnly": true }),
        json!({ "collections": ["a"], "allCollections": false }),
        json!({ "posts": false, "tagged": true, "highlights": false }),
        json!({ "maxHeight": 1080.0, "audio": false }),
        json!({ "maxHeight": 100_000 }),
        json!({ "collections": ["a".repeat(200)] }),
        json!({ "postsOnly": true, "known": ["a".repeat(64)], "limit": 100_000 }),
    ] {
        let got = options(ok.clone()).unwrap_or_else(|e| panic!("{ok}: {e}"));
        // whole numbers are written as JS writes them
        assert_eq!(
            got,
            serde_json::from_str::<Value>(&ok.to_string().replace("1080.0", "1080")).unwrap(),
            "{ok}"
        );
    }
    // a name and a code count UTF-16 units: one emoji is two
    assert_eq!(
        job_error(json!({ "url": url, "name": "😀".repeat(128) })),
        "name"
    );
    assert!(parse_job_request(&json!({ "url": url, "name": "😀".repeat(127) })).is_ok());
    assert_eq!(
        job_error(
            json!({ "url": url, "options": { "postsOnly": true, "known": ["😀".repeat(33)] } })
        ),
        "known"
    );
}

#[test]
fn takes_a_dir_that_node_reads_as_absolute_here() {
    let dirs: &[&str] = if cfg!(windows) {
        &["C:\\x", "D:/x", "\\x", "/x"]
    } else {
        &["/x", "/"]
    };
    for dir in dirs {
        let request =
            parse_job_request(&json!({ "url": "https://example.com/a", "dir": dir })).unwrap();
        assert_eq!(request.dir.as_deref(), Some(*dir));
    }
    let relative: &[&str] = if cfg!(windows) {
        &["C:x", "x\\y"]
    } else {
        &["C:\\x", "\\x", "x/y"]
    };
    for dir in relative {
        assert_eq!(
            job_error(json!({ "url": "https://example.com/a", "dir": dir })),
            "dir must be an absolute path"
        );
    }
}

// --- parseListRequest ---

const WAIT_TEXT: &str = "Waits are whole minutes from 0 to 1440, the most at least the least.";

#[test]
fn starts_a_list_with_the_defaults() {
    let list = parse_list_request(
        &json!({ "profiles": ["@Alice", "https://www.instagram.com/bob/", "alice"] }),
    )
    .unwrap();
    assert_eq!(list.name, "API list");
    assert_eq!(list.usernames, ["alice", "bob"]);
    assert_eq!(
        list.options,
        ProfileSaveOptions {
            posts: true,
            highlights: true,
            tagged: false,
            photos: true,
            videos: true,
        }
    );
    assert_eq!(list.wait, ListWait { min: 2, max: 5 });
}

#[test]
fn takes_options_a_wait_and_a_name_and_fills_the_options_it_was_not_given() {
    let list = parse_list_request(&json!({
        "profiles": ["a"],
        "name": "Friends",
        "wait": { "min": 0, "max": 1 },
        "options": { "tagged": true, "videos": false },
    }))
    .unwrap();
    assert_eq!(list.name, "Friends");
    assert_eq!(list.usernames, ["a"]);
    assert_eq!(
        list.options,
        ProfileSaveOptions {
            posts: true,
            highlights: true,
            tagged: true,
            photos: true,
            videos: false,
        }
    );
    assert_eq!(list.wait, ListWait { min: 0, max: 1 });
    // whole numbers as JS reads them
    let list =
        parse_list_request(&json!({ "profiles": ["a"], "wait": { "min": 1.0, "max": 1440 } }))
            .unwrap();
    assert_eq!(list.wait, ListWait { min: 1, max: 1440 });
}

#[test]
fn answers_400_for_a_bad_list_request() {
    let over: Vec<String> = (0..1001).map(|i| format!("user{i}")).collect();
    for (name, body, error) in [
        ("no profiles field", json!({}), "profiles"),
        (
            "profiles that is not an array",
            json!({ "profiles": "a" }),
            "profiles",
        ),
        (
            "an empty profiles",
            json!({ "profiles": [] }),
            "The list has no profiles.",
        ),
        (
            "a non-string profile",
            json!({ "profiles": [1] }),
            "The list holds something that isn't a profile's name.",
        ),
        (
            "a profile that is not a name",
            json!({ "profiles": ["a", "not a profile!"] }),
            "\"not a profile!\" isn't a profile.",
        ),
        (
            "over 1000 profiles",
            json!({ "profiles": over }),
            "A list can hold at most 1,000 profiles.",
        ),
        (
            "options that is not an object",
            json!({ "profiles": ["a"], "options": "x" }),
            "options",
        ),
        (
            "an option that is not a boolean",
            json!({ "profiles": ["a"], "options": { "posts": "yes" } }),
            "options",
        ),
        (
            "an unknown option",
            json!({ "profiles": ["a"], "options": { "audio": true } }),
            "options",
        ),
        (
            "a profile job's option the list lacks",
            json!({ "profiles": ["a"], "options": { "postsOnly": true } }),
            "options",
        ),
        (
            "a wait that is not an object",
            json!({ "profiles": ["a"], "wait": 5 }),
            WAIT_TEXT,
        ),
        (
            "a wait with the most under the least",
            json!({ "profiles": ["a"], "wait": { "min": 5, "max": 2 } }),
            WAIT_TEXT,
        ),
        (
            "a wait over a day",
            json!({ "profiles": ["a"], "wait": { "min": 0, "max": 1441 } }),
            WAIT_TEXT,
        ),
        (
            "an empty name",
            json!({ "profiles": ["a"], "name": "" }),
            "name",
        ),
        (
            "a name over 255 characters",
            json!({ "profiles": ["a"], "name": "x".repeat(256) }),
            "name",
        ),
        (
            "a name that is not text",
            json!({ "profiles": ["a"], "name": 3 }),
            "name",
        ),
        // what the TS reads that its tests leave out
        ("a body that is not an object", json!([]), "body"),
        (
            "profiles set to null",
            json!({ "profiles": null }),
            "profiles",
        ),
        (
            "options set to null",
            json!({ "profiles": ["a"], "options": null }),
            "options",
        ),
        (
            "a wait set to null",
            json!({ "profiles": ["a"], "wait": null }),
            WAIT_TEXT,
        ),
        (
            "a wait without its most",
            json!({ "profiles": ["a"], "wait": { "min": 1 } }),
            WAIT_TEXT,
        ),
        (
            "a wait of part minutes",
            json!({ "profiles": ["a"], "wait": { "min": 1.5, "max": 2 } }),
            WAIT_TEXT,
        ),
        (
            "a name set to null",
            json!({ "profiles": ["a"], "name": null }),
            "name",
        ),
        // the profiles answer before the options, the options before the wait, the wait before the name
        (
            "bad profiles and options",
            json!({ "profiles": [], "options": "x" }),
            "The list has no profiles.",
        ),
        (
            "bad options and wait",
            json!({ "profiles": ["a"], "options": "x", "wait": 5 }),
            "options",
        ),
        (
            "bad wait and name",
            json!({ "profiles": ["a"], "wait": 5, "name": "" }),
            WAIT_TEXT,
        ),
    ] {
        assert_eq!(list_error(body), error, "{name}");
    }
}

// --- the JSON shapes clients read ---

fn every_field_job() -> Job {
    Job {
        id: "j1".into(),
        url: "https://example.com/a.zip".into(),
        kind: JobKind::InstagramProfile,
        state: JobState::Done,
        reason: Some(JobReason::SignInRequired),
        error: Some("e".into()),
        limited: Some(true),
        warnings: vec!["w".into()],
        files: vec!["/x/a.jpg".into()],
        failed_items: 2,
        missed_items: Some(3),
        progress: JobProgress {
            done: 1,
            total: Some(4),
            bytes: Some(5),
            total_bytes: Some(6),
            speed: Some(7.5),
            note: Some("n".into()),
        },
        created_at: 1000,
        ended_at: Some(2000),
    }
}

fn every_field_job_json() -> Value {
    json!({
        "id": "j1",
        "url": "https://example.com/a.zip",
        "kind": "instagramProfile",
        "state": "done",
        "reason": "signInRequired",
        "error": "e",
        "limited": true,
        "warnings": ["w"],
        "files": ["/x/a.jpg"],
        "failedItems": 2,
        "missedItems": 3,
        "progress": { "done": 1, "total": 4, "bytes": 5, "totalBytes": 6, "speed": 7.5, "note": "n" },
        "createdAt": 1000,
        "endedAt": 2000,
    })
}

#[test]
fn writes_a_job_with_every_field_in_the_apis_shape() {
    let job = every_field_job();
    let value = serde_json::to_value(&job).unwrap();
    assert_eq!(value, every_field_job_json());
    assert_eq!(serde_json::from_value::<Job>(value).unwrap(), job);
    for (kind, text) in [
        (JobKind::File, "file"),
        (JobKind::Media, "media"),
        (JobKind::InstagramPost, "instagramPost"),
        (JobKind::InstagramStory, "instagramStory"),
        (JobKind::InstagramHighlight, "instagramHighlight"),
        (JobKind::InstagramProfile, "instagramProfile"),
        (JobKind::InstagramSaved, "instagramSaved"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(text));
    }
    for (state, text) in [
        (JobState::Queued, "queued"),
        (JobState::Running, "running"),
        (JobState::Done, "done"),
        (JobState::Failed, "failed"),
        (JobState::Cancelled, "cancelled"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), json!(text));
    }
    for (reason, text) in [
        (JobReason::SignInRequired, "signInRequired"),
        (JobReason::RateLimited, "rateLimited"),
        (JobReason::Private, "private"),
        (JobReason::NotFound, "notFound"),
        (JobReason::Unsupported, "unsupported"),
        (JobReason::Stopped, "stopped"),
        (JobReason::Error, "error"),
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), json!(text));
    }
}

fn post_info() -> InstagramPostInfo {
    InstagramPostInfo {
        code: "C1".into(),
        url: "https://www.instagram.com/p/C1/".into(),
        taken_at: None,
        pinned: false,
        owner: Some("u".into()),
        caption: None,
        tagged_users: Vec::new(),
        sign_in_only: None,
        known: None,
        items: vec![InstagramPostItem {
            kind: InstagramMediaKind::Image,
            url: "https://cdn.example/1.jpg".into(),
            media_id: None,
            width: Some(1080),
            height: None,
            duration: None,
        }],
    }
}

#[test]
fn writes_each_event_in_the_apis_shape() {
    let event = |body: JobEventBody| {
        serde_json::to_value(JobEvent {
            body,
            job_id: "j1".into(),
        })
        .unwrap()
    };
    let mut job_line = json!({ "type": "job", "jobId": "j1" });
    job_line["job"] = every_field_job_json();
    assert_eq!(
        event(JobEventBody::Job {
            job: Box::new(every_field_job())
        }),
        job_line
    );
    assert_eq!(
        event(JobEventBody::State {
            state: JobState::Running
        }),
        json!({ "type": "state", "state": "running", "jobId": "j1" })
    );
    assert_eq!(
        event(JobEventBody::Progress {
            progress: JobProgress {
                done: 1,
                ..JobProgress::default()
            }
        }),
        json!({ "type": "progress", "progress": { "done": 1 }, "jobId": "j1" })
    );
    assert_eq!(
        event(JobEventBody::File {
            path: "/x/a.jpg".into(),
            existing: Some(true)
        }),
        json!({ "type": "file", "path": "/x/a.jpg", "existing": true, "jobId": "j1" })
    );
    assert_eq!(
        event(JobEventBody::File {
            path: "/x/a.jpg".into(),
            existing: None
        }),
        json!({ "type": "file", "path": "/x/a.jpg", "jobId": "j1" })
    );
    assert_eq!(
        event(JobEventBody::Post {
            post: Box::new(post_info())
        }),
        json!({
            "type": "post",
            "post": {
                "code": "C1",
                "url": "https://www.instagram.com/p/C1/",
                "takenAt": null,
                "pinned": false,
                "owner": "u",
                "taggedUsers": [],
                "items": [{ "kind": "image", "url": "https://cdn.example/1.jpg", "width": 1080 }],
            },
            "jobId": "j1",
        })
    );
    assert_eq!(
        event(JobEventBody::Warning {
            message: "careful".into()
        }),
        json!({ "type": "warning", "message": "careful", "jobId": "j1" })
    );
    let mut end_line = json!({ "type": "end", "jobId": "j1" });
    end_line["job"] = every_field_job_json();
    assert_eq!(
        event(JobEventBody::End {
            job: Box::new(every_field_job())
        }),
        end_line
    );
    // and back, as a client reads its stream
    let line = serde_json::to_string(&JobEvent {
        body: JobEventBody::Post {
            post: Box::new(post_info()),
        },
        job_id: "j1".into(),
    })
    .unwrap();
    let back: JobEvent = serde_json::from_str(&line).unwrap();
    assert_eq!(
        back.body,
        JobEventBody::Post {
            post: Box::new(post_info())
        }
    );
}

#[test]
fn writes_the_info_the_api_file_and_a_list_request_in_their_shapes() {
    assert_eq!((API_VERSION, API_FILE), (1, "api.json"));
    // tagged is available in this version; Telegram only when the app has a bot
    assert_eq!(
        api_features(false),
        ["posts", "profileOptions", "lists", "tagged", "profile"]
    );
    assert_eq!(
        api_features(true),
        [
            "posts",
            "profileOptions",
            "lists",
            "tagged",
            "profile",
            "telegram"
        ]
    );
    let info = ApiInfo {
        app: "turbodl".into(),
        version: "0.12.0".into(),
        api: API_VERSION,
        instagram: InstagramLoginResult {
            signed_in: false,
            username: None,
        },
        features: api_features(false),
    };
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({
            "app": "turbodl",
            "version": "0.12.0",
            "api": 1,
            "instagram": { "signedIn": false },
            "features": ["posts", "profileOptions", "lists", "tagged", "profile"],
        })
    );
    assert_eq!(
        serde_json::to_value(InstagramLoginResult {
            signed_in: true,
            username: Some("someone".into())
        })
        .unwrap(),
        json!({ "signedIn": true, "username": "someone" })
    );
    let file = ApiFile {
        api: API_VERSION,
        version: "0.12.0".into(),
        port: None,
        error: Some("taken".into()),
        token: "t".into(),
        launch: ApiLaunch {
            file: "/app/turbodl-app".into(),
            args: vec!["--hidden".into()],
        },
    };
    let value = serde_json::to_value(&file).unwrap();
    assert_eq!(
        value,
        json!({
            "api": 1,
            "version": "0.12.0",
            "port": null,
            "error": "taken",
            "token": "t",
            "launch": { "file": "/app/turbodl-app", "args": ["--hidden"] },
        })
    );
    assert_eq!(serde_json::from_value::<ApiFile>(value).unwrap(), file);
    let open = ApiFile {
        port: Some(47123),
        error: None,
        ..file
    };
    let value = serde_json::to_value(&open).unwrap();
    assert_eq!(value["port"], json!(47123));
    assert!(value.get("error").is_none());
    assert_eq!(
        serde_json::to_value(ListRequest {
            profiles: vec!["a".into()],
            options: Some(ListOptions {
                tagged: Some(true),
                ..ListOptions::default()
            }),
            wait: Some(ListWait { min: 0, max: 1 }),
            name: None,
        })
        .unwrap(),
        json!({ "profiles": ["a"], "options": { "tagged": true }, "wait": { "min": 0, "max": 1 } })
    );
    assert_eq!(
        serde_json::to_value(ListRequest {
            profiles: vec!["a".into()],
            ..ListRequest::default()
        })
        .unwrap(),
        json!({ "profiles": ["a"] })
    );
}

/// Speeds and durations are doubles: a whole one goes on the wire as JavaScript's `JSON.stringify` writes it, `7` and
/// not serde's `7.0`. Anything else stays serde_json's own text, mostly JS's. The JS rows were pinned with
/// `node -e "console.log(JSON.stringify([...]))"`. Two gaps, same values in other words (no speed or duration meets
/// them): whole numbers from 2^64 to 1e21, which JS writes as digits and serde_json's `Value` holds only as a double;
/// and 1e-6 ≤ |n| < 1e-5, which JS writes as plain digits and serde_json with an exponent.
#[test]
fn writes_whole_speeds_and_durations_as_javascript_does() {
    let progress = |speed: f64| JobProgress {
        speed: Some(speed),
        ..JobProgress::default()
    };
    let js_rows = [
        (7.0, "7"),
        (7.5, "7.5"),
        (-0.0, "0"),
        (0.0, "0"),
        (-3.0, "-3"),
        (9_007_199_254_740_992.0, "9007199254740992"),
        (9_007_199_254_740_994.0, "9007199254740994"),
        (18_014_398_509_481_984.0, "18014398509481984"),
        (2f64.powi(60), "1152921504606847000"),
        (1e19, "10000000000000000000"),
        (1e21, "1e+21"),
        (1.5e300, "1.5e+300"),
        (1e-7, "1e-7"),
        (1e-5, "0.00001"),
        (1.5e-5, "0.000015"),
        (0.1, "0.1"),
        (f64::NAN, "null"),
        (f64::INFINITY, "null"),
    ];
    // JS: 18446744073709552000, 73786976294838210000, 100000000000000000000, 0.000001, 0.0000015, -0.000001,
    // 0.00000999
    let gap_rows = [
        (2f64.powi(64), "1.8446744073709552e+19"),
        (2f64.powi(66), "7.378697629483821e+19"),
        (1e20, "1e+20"),
        (1e-6, "1e-6"),
        (1.5e-6, "1.5e-6"),
        (-1e-6, "-1e-6"),
        (9.99e-6, "9.99e-6"),
    ];
    for (value, text) in js_rows.into_iter().chain(gap_rows) {
        let wanted = format!("{{\"done\":0,\"speed\":{text}}}");
        assert_eq!(
            serde_json::to_string(&progress(value)).unwrap(),
            wanted,
            "{value}"
        );
        // as the routes' `json!` bodies write it too
        let value_text = serde_json::to_value(progress(value))
            .map(|v| v.to_string())
            .ok();
        assert_eq!(value_text, Some(wanted), "{value}");
    }
    let mut post = post_info();
    post.items[0].duration = Some(12.0);
    let line = serde_json::to_string(&post).unwrap();
    assert!(line.contains("\"duration\":12}"), "{line}");
    post.items[0].duration = Some(12.25);
    assert!(
        serde_json::to_string(&post)
            .unwrap()
            .contains("\"duration\":12.25}")
    );
    // and both read back
    let progress: JobProgress = serde_json::from_str("{\"done\":0,\"speed\":7}").unwrap();
    assert_eq!(progress.speed, Some(7.0));
    let back: InstagramPostInfo = serde_json::from_str(&line).unwrap();
    assert_eq!(back.items[0].duration, Some(12.0));
}
