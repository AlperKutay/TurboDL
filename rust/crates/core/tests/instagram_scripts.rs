//! The signed-out queries' ids and the scripts sent to Instagram's pages (TS `signed-out.test.ts`,
//! `posts-request.test.ts`). The TS tests run the scripts in a JavaScript VM; there is none here, so the scripts are
//! compared with the text the TS builders produce for the same inputs (`golden/instagram-scripts.json`, made by
//! running the TS function bodies in Node), and the parts a VM would show are asserted on the text itself.

use indexmap::IndexMap;
use serde_json::Value;
use turbodl_core::instagram::js_json::{object, parse, string, stringify};
use turbodl_core::instagram::json::Json;
use turbodl_core::instagram::posts_request::{
    PagingRequest, SentRequest, posts_request, resend_script, tagged_request,
};
use turbodl_core::instagram::profile::{SIGNED_OUT_POSTS_QUERY, SIGNED_OUT_TRAY_QUERY};
use turbodl_core::instagram::signed_out::{
    NO_ANSWER, NO_LSD, OperationIds, STALE_SIGNED_OUT, STALE_SIGNED_OUT_TRAY, SignedOutQuery,
    operation_ids, signed_out_query_script,
};

fn golden(name: &str) -> String {
    let all: Value = serde_json::from_str(include_str!("golden/instagram-scripts.json")).unwrap();
    all[name].as_str().unwrap().to_string()
}

fn headers(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

// the ids

/// A script that defines `name`'s operation id the way Instagram's bundles do.
fn defines(name: &str, id: &str) -> String {
    format!(
        r#"__d("{name}_instagramRelayOperation",[],(function(t,n,r,o,a,i){{a.exports="{id}"}}),null);"#
    )
}

#[test]
fn finds_the_ids_in_the_scripts_the_page_loads_and_nothing_else() {
    let ids = OperationIds::new();
    ids.note(&format!(
        "x;{}y;{};{}",
        defines(SIGNED_OUT_POSTS_QUERY, "111"),
        defines(SIGNED_OUT_TRAY_QUERY, "222"),
        defines("PolarisOtherQuery", "333")
    ));
    assert_eq!(
        [
            ids.get(SIGNED_OUT_POSTS_QUERY),
            ids.get(SIGNED_OUT_TRAY_QUERY),
            ids.get("PolarisOtherQuery")
        ],
        [Some("111".to_string()), Some("222".to_string()), None]
    );
}

#[test]
fn keeps_a_known_id_when_a_later_script_doesnt_hold_it_and_takes_a_newer_one_when_it_does() {
    let ids = OperationIds::new();
    ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    ids.note("function nothing(){}");
    ids.note(&defines(
        &format!("{SIGNED_OUT_POSTS_QUERY}_connection"),
        "999",
    ));
    assert_eq!(ids.get(SIGNED_OUT_POSTS_QUERY).as_deref(), Some("111"));
    ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "444"));
    assert_eq!(ids.get(SIGNED_OUT_POSTS_QUERY).as_deref(), Some("444"));
}

#[test]
fn forgets_ids_one_by_one() {
    let ids = OperationIds::new();
    ids.note(&(defines(SIGNED_OUT_POSTS_QUERY, "111") + &defines(SIGNED_OUT_TRAY_QUERY, "222")));
    ids.forget(SIGNED_OUT_POSTS_QUERY, None);
    assert_eq!(
        [
            ids.get(SIGNED_OUT_POSTS_QUERY),
            ids.get(SIGNED_OUT_TRAY_QUERY)
        ],
        [None, Some("222".to_string())]
    );
}

#[test]
fn forgets_a_failed_id_only_while_it_is_still_the_one_known_not_one_noted_since() {
    let ids = OperationIds::new();
    ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "222"));
    ids.forget(SIGNED_OUT_POSTS_QUERY, Some("111"));
    assert_eq!(ids.get(SIGNED_OUT_POSTS_QUERY).as_deref(), Some("222"));
    ids.forget(SIGNED_OUT_POSTS_QUERY, Some("222"));
    assert_eq!(ids.get(SIGNED_OUT_POSTS_QUERY), None);
}

#[test]
fn wants_instagrams_cdn_scripts_scanned_only_while_an_id_is_missing() {
    let ids = OperationIds::new();
    let cdn = "https://static.cdninstagram.com/rsrc.php/v4/yX/r/abc.js";
    assert!(ids.missing());
    assert!(ids.wants(cdn, "application/javascript"));
    assert!(!ids.wants(cdn, "text/css"));
    assert!(!ids.wants("https://www.instagram.com/api/graphql", "text/javascript"));
    assert!(!ids.wants("https://cdn.example/x.js", "text/javascript"));
    ids.note(&defines(SIGNED_OUT_POSTS_QUERY, "111"));
    assert!(ids.wants(cdn, "text/javascript"));
    ids.note(&defines(SIGNED_OUT_TRAY_QUERY, "222"));
    assert_eq!(
        (ids.missing(), ids.wants(cdn, "text/javascript")),
        (false, false)
    );
    // a stale id opens the scripts again
    ids.forget(SIGNED_OUT_TRAY_QUERY, Some("222"));
    assert_eq!(
        (ids.missing(), ids.wants(cdn, "text/javascript")),
        (true, true)
    );
}

#[test]
fn keeps_one_set_of_ids_for_the_apps_run() {
    assert!(std::ptr::eq(operation_ids(), operation_ids()));
}

#[test]
fn says_instagram_changed_its_page_when_the_query_is_stale_and_that_it_didnt_answer_when_it_got_nothing()
 {
    assert_eq!(
        STALE_SIGNED_OUT,
        "Instagram changed its signed-out profile page; TurboDL couldn't read further posts."
    );
    assert_eq!(
        STALE_SIGNED_OUT_TRAY,
        "Instagram changed its signed-out profile page; TurboDL couldn't read further highlights."
    );
    assert_eq!(NO_ANSWER, "Instagram didn't answer.");
    assert_eq!(
        NO_LSD,
        "Instagram's signed-out profile page didn't give TurboDL the token its queries need."
    );
}

// a signed-out query sent from the page

fn variables() -> Json {
    object([
        ("after", string("c1")),
        ("first", Json::Number(12.0)),
        ("username", string("sample.user")),
        (
            "__relay_internal__pv__PolarisSEOIsCrawlerrelayprovider",
            Json::Bool(false),
        ),
    ])
}

fn query_script(lsd: &str, variables: &Json) -> String {
    signed_out_query_script(&SignedOutQuery {
        doc_id: "25773221932354322",
        lsd,
        name: SIGNED_OUT_POSTS_QUERY,
        variables,
    })
}

#[test]
fn is_a_form_post_to_the_pages_api_graphql_with_the_pages_credentials_and_instagrams_headers() {
    let script = query_script("AVq-abc_123", &variables());
    assert_eq!(script, golden("q1"));
    assert!(script.contains(r#"fetch("/api/graphql", { method: "POST", headers, body: ""#));
    assert!(script.contains(r#"credentials: "include""#));
    assert!(script.contains(r#"{"Content-Type":"application/x-www-form-urlencoded","X-FB-LSD":"AVq-abc_123","X-IG-App-ID":"936619743392459","X-FB-Friendly-Name":"PolarisLoggedOutDesktopWWWProfilePostsTabContentQuery"}"#));
    // the CSRF token is read in the page, and is empty when the page has none
    assert!(script.contains(r#""X-CSRFToken": csrf ? csrf[1] : """#));
}

#[test]
fn carries_the_queries_id_its_variables_the_lsd_and_relays_fields_in_its_form() {
    let script = query_script("AVq-abc_123", &variables());
    let literal = script
        .split("body: ")
        .nth(1)
        .and_then(|rest| rest.split(", credentials").next())
        .unwrap();
    let body: String = serde_json::from_str(literal).unwrap();
    let form: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let field = |name: &str| form.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    assert_eq!(
        form.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        [
            "doc_id",
            "variables",
            "lsd",
            "fb_api_req_friendly_name",
            "fb_api_caller_class",
            "server_timestamps"
        ]
    );
    assert_eq!(field("doc_id").as_deref(), Some("25773221932354322"));
    assert_eq!(field("lsd").as_deref(), Some("AVq-abc_123"));
    assert_eq!(field("fb_api_caller_class").as_deref(), Some("RelayModern"));
    assert_eq!(field("server_timestamps").as_deref(), Some("true"));
    assert_eq!(
        field("variables").unwrap(),
        r#"{"after":"c1","first":12,"username":"sample.user","__relay_internal__pv__PolarisSEOIsCrawlerrelayprovider":false}"#
    );
}

#[test]
fn cant_be_broken_out_of_by_quotes_in_what_instagram_sent_and_writes_numbers_and_keys_as_javascript_does()
 {
    let odd = "c\"'`${x}\n</script>";
    let vars = object([
        ("after", string(odd)),
        ("7", Json::Number(1.0)),
        (
            "b",
            Json::Array(vec![
                Json::Number(1.5),
                Json::Null,
                string("é\u{2028}\u{1f600}"),
            ]),
        ),
        ("big", Json::Number(12_345_678_901_234_567_890.0)),
        ("2", object([("z", Json::Number(1.0))])),
    ]);
    // integer-like keys first and ascending, a double past 2^53 as JavaScript writes it
    assert_eq!(query_script(odd, &vars), golden("q2"));
}

// the page's own posts request

const POSTS_ANSWER: &str = r#"{"data":{"xdt_api__v1__feed__user_timeline_graphql_connection":{"edges":[],"page_info":{"has_next_page":false}}}}"#;
const TAGGED_ANSWER: &str = r#"{"data":{"xdt_api__v1__usertags__user_id__feed_connection":{"edges":[],"page_info":{"has_next_page":false}}}}"#;
const GRAPHQL_URL: &str = "https://www.instagram.com/graphql/query";

fn body() -> String {
    golden("body")
}

fn paging() -> SentRequest {
    SentRequest {
        url: GRAPHQL_URL.to_string(),
        method: "POST".to_string(),
        headers: headers(&[
            ("Content-Type", "application/x-www-form-urlencoded"),
            (
                "X-FB-Friendly-Name",
                "PolarisProfilePostsTabContentQuery_connection",
            ),
            ("X-CSRFToken", "csrf"),
            ("Cookie", "sessionid=s"),
            ("User-Agent", "Chrome"),
            ("Referer", "https://www.instagram.com/sample.user/"),
            ("Origin", "https://www.instagram.com"),
        ]),
        body: Some(body()),
    }
}

fn own() -> IndexMap<String, String> {
    headers(&[
        ("Content-Type", "application/x-www-form-urlencoded"),
        (
            "X-FB-Friendly-Name",
            "PolarisProfilePostsTabContentQuery_connection",
        ),
        ("X-CSRFToken", "csrf"),
    ])
}

fn graphql_request() -> PagingRequest {
    PagingRequest::Graphql {
        url: GRAPHQL_URL.to_string(),
        headers: own(),
        body: body(),
    }
}

#[test]
fn is_the_graphql_post_with_a_cursor_whose_answer_holds_the_profiles_posts() {
    assert_eq!(
        posts_request(&paging(), POSTS_ANSWER),
        Some(graphql_request())
    );
}

#[test]
fn is_not_the_first_query_which_has_no_cursor() {
    let first = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(
            "variables",
            r#"{"data":{"count":12},"username":"sample.user"}"#,
        )
        .finish();
    let sent = SentRequest {
        body: Some(first),
        ..paging()
    };
    assert_eq!(posts_request(&sent, POSTS_ANSWER), None);
    // nor one whose variables aren't an object, aren't there, or aren't JSON
    for variables in ["[\"after\"]", "null", "{oops"] {
        let sent = SentRequest {
            body: Some(
                url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("variables", variables)
                    .finish(),
            ),
            ..paging()
        };
        assert_eq!(posts_request(&sent, POSTS_ANSWER), None, "{variables}");
    }
    for no_body in [None, Some(String::new()), Some("a=b".to_string())] {
        let sent = SentRequest {
            body: no_body,
            ..paging()
        };
        assert_eq!(posts_request(&sent, POSTS_ANSWER), None);
    }
}

#[test]
fn is_not_a_request_answered_with_something_else_nor_a_get() {
    assert_eq!(
        posts_request(
            &paging(),
            r#"{"data":{"xdt_api__v1__feed__timeline__connection":{}}}"#
        ),
        None
    );
    let get = SentRequest {
        method: "GET".to_string(),
        ..paging()
    };
    assert_eq!(posts_request(&get, POSTS_ANSWER), None);
    let elsewhere = SentRequest {
        url: "https://www.instagram.com/ajax/bz".to_string(),
        ..paging()
    };
    assert_eq!(posts_request(&elsewhere, POSTS_ANSWER), None);
    // the method's case doesn't matter
    let lower = SentRequest {
        method: "post".to_string(),
        ..paging()
    };
    assert!(posts_request(&lower, POSTS_ANSWER).is_some());
}

#[test]
fn keeps_only_the_headers_the_page_set_itself() {
    let request = posts_request(&paging(), POSTS_ANSWER).unwrap();
    assert_eq!(request.headers(), &own());
    assert_eq!(
        request.headers().keys().collect::<Vec<_>>(),
        ["Content-Type", "X-FB-Friendly-Name", "X-CSRFToken"]
    );
    // lower-case names count too
    let lower = SentRequest {
        headers: headers(&[("content-type", "a"), ("x-csrftoken", "b"), ("cookie", "c")]),
        ..paging()
    };
    assert_eq!(
        posts_request(&lower, POSTS_ANSWER).unwrap().headers(),
        &headers(&[("content-type", "a"), ("x-csrftoken", "b")])
    );
}

#[test]
fn is_sent_again_from_after_the_new_cursor_with_the_pages_credentials_everything_else_unchanged() {
    let request = posts_request(&paging(), POSTS_ANSWER).unwrap();
    let script = resend_script(&request, "cursor-2").unwrap();
    assert_eq!(script, golden("r1"));
    // what the TS test reads back out of the VM
    let literal = script.split(", ").nth(1).unwrap();
    assert!(literal.starts_with(r#"{"method":"POST","headers":{"Content-Type""#));
    assert!(script.contains(r#""credentials":"include"}"#));
    assert!(script.contains("variables=%7B%22after%22%3A%22cursor-2%22%2C%22before%22%3Anull"));
    assert!(script.contains("fb_dtsg=tok%3Aen"));
    assert!(script.contains("doc_id=9"));
    assert!(script.ends_with(".then(async (r) => ({ status: r.status, text: await r.text() }))"));
}

#[test]
fn cant_be_broken_out_of_by_quotes_in_what_instagram_sent_to_resend() {
    let request = PagingRequest::Graphql {
        url: "https://www.instagram.com/graphql/query?x=\"); throw 1; (\"".to_string(),
        headers: own(),
        body: body(),
    };
    assert_eq!(
        resend_script(&request, "c\"'`${x}\n").unwrap(),
        golden("r2")
    );
}

#[test]
fn cant_resend_what_isnt_a_request() {
    let not_object = PagingRequest::Graphql {
        url: GRAPHQL_URL.to_string(),
        headers: own(),
        body: "variables=%5B1%5D".to_string(),
    };
    assert_eq!(resend_script(&not_object, "c"), None);
    let bad_address = PagingRequest::Rest {
        url: "not an address".to_string(),
        headers: IndexMap::new(),
    };
    assert_eq!(resend_script(&bad_address, "c"), None);
}

// the tagged page's own request

fn rest_sent() -> SentRequest {
    SentRequest {
        url: "https://www.instagram.com/api/v1/usertags/123/feed/?count=12".to_string(),
        method: "GET".to_string(),
        headers: headers(&[
            ("X-IG-App-ID", "936"),
            ("X-CSRFToken", "csrf"),
            ("Cookie", "c"),
        ]),
        body: None,
    }
}

#[test]
fn is_the_tagged_graphql_post_with_a_cursor_whose_answer_holds_usertags() {
    assert_eq!(
        tagged_request(&paging(), TAGGED_ANSWER),
        Some(graphql_request())
    );
}

#[test]
fn is_not_the_first_graphql_query_nor_the_profiles_posts_request() {
    let first = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("variables", r#"{"first":12}"#)
        .finish();
    let sent = SentRequest {
        body: Some(first),
        ..paging()
    };
    assert_eq!(tagged_request(&sent, TAGGED_ANSWER), None);
    assert_eq!(tagged_request(&paging(), POSTS_ANSWER), None);
    assert!(posts_request(&paging(), POSTS_ANSWER).is_some());
    assert_eq!(posts_request(&paging(), TAGGED_ANSWER), None);
}

#[test]
fn is_not_a_profile_posts_answer_whose_media_merely_carry_a_usertags_field() {
    let media = r#"{"pk":"1","code":"A","usertags":{"in":[{"user":{"username":"x"}}]}}"#;
    let answer = format!(
        r#"{{"data":{{"xdt_api__v1__feed__user_timeline_graphql_connection":{{"edges":[{{"node":{media}}}],"page_info":{{"has_next_page":false}}}}}}}}"#
    );
    assert_eq!(tagged_request(&paging(), &answer), None);
    assert!(posts_request(&paging(), &answer).is_some());
}

#[test]
fn is_the_usertags_get_whose_answer_has_items() {
    assert_eq!(
        tagged_request(&rest_sent(), r#"{"items":[],"more_available":false}"#),
        Some(PagingRequest::Rest {
            url: rest_sent().url,
            headers: headers(&[("X-IG-App-ID", "936"), ("X-CSRFToken", "csrf")]),
        })
    );
    assert_eq!(tagged_request(&rest_sent(), r#"{"status":"ok"}"#), None);
    let saved = SentRequest {
        url: "https://www.instagram.com/api/v1/feed/saved/posts/".to_string(),
        ..rest_sent()
    };
    assert_eq!(tagged_request(&saved, r#"{"items":[]}"#), None);
    let post = SentRequest {
        method: "POST".to_string(),
        ..rest_sent()
    };
    assert_eq!(tagged_request(&post, r#"{"items":[]}"#), None);
    let odd = SentRequest {
        url: "not an address".to_string(),
        ..rest_sent()
    };
    assert_eq!(tagged_request(&odd, r#"{"items":[]}"#), None);
}

#[test]
fn is_sent_again_as_a_get_with_max_id_replaced_other_parameters_kept() {
    let request = PagingRequest::Rest {
        url: "https://www.instagram.com/api/v1/usertags/123/feed/?count=12&max_id=old".to_string(),
        headers: headers(&[("X-CSRFToken", "csrf")]),
    };
    let script = resend_script(&request, "abc").unwrap();
    assert_eq!(script.matches("max_id=abc").count(), 1);
    assert!(script.contains(r#""method":"GET""#));
    assert_eq!(script, golden("r3"));
    let added = PagingRequest::Rest {
        url: "https://www.instagram.com/api/v1/usertags/123/feed/?count=12".to_string(),
        headers: headers(&[("X-CSRFToken", "csrf")]),
    };
    assert_eq!(resend_script(&added, "a&b").unwrap(), golden("r4"));
    // the query is written again as a form (spaces as +, repeats of max_id folded into one), the fragment kept
    let busy = PagingRequest::Rest {
        url:
            "https://www.instagram.com/api/v1/usertags/123/feed/?q=a%20b~c*d&max_id=1&max_id=2#frag"
                .to_string(),
        headers: IndexMap::new(),
    };
    assert_eq!(resend_script(&busy, "é +").unwrap(), golden("r5"));
}

// the JavaScript JSON helpers the scripts are built with

#[test]
fn reads_and_writes_json_as_javascript_does() {
    let text =
        r#"{"b":1,"10":[1.5,-0,1e21,12345678901234567890,"é😀 "],"a":{"z":null,"y":true},"2":2}"#;
    let value = parse(text).unwrap();
    // a number past a double is a double here (JSON.parse has no reviver), keys 2 and 10 come first, ascending
    assert_eq!(
        stringify(&value),
        "{\"2\":2,\"10\":[1.5,0,1e+21,12345678901234567000,\"é😀\u{2028}\"],\"b\":1,\"a\":{\"z\":null,\"y\":true}}"
    );
    assert_eq!(parse("{oops"), None);
    assert_eq!(stringify(&Json::Number(f64::NAN)), "null");
    assert_eq!(stringify(&Json::Array(vec![])), "[]");
}

#[test]
fn lists_only_canonical_digit_keys_first() {
    // "+7", "01", " 7" and "-1" are plain string keys in JavaScript, kept where they were written
    let value = parse(r#"{"+7":1,"01":2,"b":3," 7":4,"-1":5,"7":6,"3":7}"#).unwrap();
    assert_eq!(
        stringify(&value),
        r#"{"3":7,"7":6,"+7":1,"01":2,"b":3," 7":4,"-1":5}"#
    );
}
