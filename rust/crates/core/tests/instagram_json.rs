//! Instagram JSON reading (TS `packages/shared/src/instagram/json.ts`; the parseDocument and ids cases of
//! `media.test.ts`), plus the cases the Rust port has to get right on its own: long ids, key order, JS number rules.

use turbodl_core::instagram::json::{
    Json, JsonObject, MAX_DEPTH, arr, dict, int, nests_too_deep, num, objects_in,
    objects_in_documents, parse_document, parse_documents, str, url,
};

const FIXTURES: [&str; 16] = [
    include_str!(
        "../../../../packages/shared/src/instagram/fixtures/instagram-collection-page.json"
    ),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-collections-1.json"),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-collections-2.json"),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-graph-sidecar.json"),
    include_str!(
        "../../../../packages/shared/src/instagram/fixtures/instagram-highlight-share.json"
    ),
    include_str!(
        "../../../../packages/shared/src/instagram/fixtures/instagram-post-details-loggedout.json"
    ),
    include_str!(
        "../../../../packages/shared/src/instagram/fixtures/instagram-profile-locked.json"
    ),
    include_str!(
        "../../../../packages/shared/src/instagram/fixtures/instagram-profile-loggedout.json"
    ),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-next.json"),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-page.json"),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-saved-page.json"),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-story-reel.json"),
    include_str!(
        "../../../../packages/shared/src/instagram/fixtures/instagram-tagged-graphql.json"
    ),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-tagged-rest.json"),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-v1-carousel.json"),
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-v1-reel.json"),
];

fn object(pairs: &[(&str, Json)]) -> Json {
    let mut map = JsonObject::new();
    for (k, v) in pairs {
        map.insert((*k).to_string(), v.clone());
    }
    Json::Object(map)
}

fn n(v: f64) -> Json {
    Json::Number(v)
}

fn s(v: &str) -> Json {
    Json::String(v.to_string())
}

fn parsed_object(text: &str) -> JsonObject {
    match parse_document(text) {
        Json::Object(o) => o,
        other => panic!("not an object: {other:?}"),
    }
}

/// Same structure as serde_json's reading, a long id held as its digits on our side.
fn same(ours: &Json, theirs: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (ours, theirs) {
        (Json::Null, Value::Null) => true,
        (Json::Bool(a), Value::Bool(b)) => a == b,
        (Json::Number(a), Value::Number(b)) => b.as_f64() == Some(*a),
        (Json::String(a), Value::String(b)) => a == b,
        (Json::String(a), Value::Number(b)) => b.is_u64() && *a == b.to_string(),
        (Json::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y))
        }
        (Json::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        _ => false,
    }
}

#[test]
fn reads_guarded_json_and_one_value_per_line() {
    assert_eq!(
        parse_document(r#"for (;;);{"a":1}"#),
        object(&[("a", n(1.0))])
    );
    assert_eq!(
        parse_document(r#"while(1);{"a":2}"#),
        object(&[("a", n(2.0))])
    );
    assert_eq!(
        parse_document("{\"a\":1}\n{\"b\":2}"),
        Json::Array(vec![object(&[("a", n(1.0))]), object(&[("b", n(2.0))])])
    );
    assert_eq!(parse_document("<html>"), Json::Null);
}

#[test]
fn strips_the_guards_once_each_in_order_after_js_whitespace() {
    assert_eq!(
        parse_document("\u{feff}\u{a0} for (;;);{\"a\":1}"),
        object(&[("a", n(1.0))])
    );
    assert_eq!(
        parse_document("for (;;);while(1);{\"a\":1}"),
        object(&[("a", n(1.0))])
    );
    // `while(1);` is looked for after `for (;;);`, never the other way round
    assert_eq!(parse_document("while(1);for (;;);{\"a\":1}"), Json::Null);
    // U+0085 is whitespace to Rust, not to JS
    assert_eq!(parse_document("\u{85}{\"a\":1}"), Json::Null);
}

#[test]
fn reads_lines_split_on_crlf_and_skips_lines_that_do_not_parse() {
    assert_eq!(
        parse_document("for (;;);{\"a\":1}\r\n<junk>\r\nfor (;;);{\"b\":2}"),
        Json::Array(vec![object(&[("a", n(1.0))]), object(&[("b", n(2.0))])])
    );
    // a value on a line of its own, null included
    assert_eq!(parse_document("x\nnull"), Json::Array(vec![Json::Null]));
}

#[test]
fn takes_top_level_scalars_and_leaves_null_documents_out() {
    assert_eq!(parse_document("5"), n(5.0));
    assert_eq!(parse_document(" \"x\" "), s("x"));
    assert_eq!(parse_document("null"), Json::Null);
    assert_eq!(
        parse_documents(&["null", "{}", "nope"]),
        vec![Json::Object(JsonObject::new())]
    );
}

#[test]
fn keeps_ids_past_a_double_as_their_digits() {
    let huge = format!("1{}", "0".repeat(300));
    let o = parsed_object(&format!(
        r#"{{"safe":9007199254740991,"edge":9007199254740992,"pk":3700000000000000002,"neg":-3700000000000000002,"twenty":12345678901234567890,"huge":{huge}}}"#
    ));
    assert_eq!(o["safe"], n(9007199254740991.0));
    assert_eq!(o["edge"], s("9007199254740992"));
    assert_eq!(o["pk"], s("3700000000000000002"));
    assert_eq!(o["neg"], s("-3700000000000000002"));
    assert_eq!(o["twenty"], s("12345678901234567890"));
    assert_eq!(o["huge"], s(&huge));
}

#[test]
fn leaves_numbers_written_with_a_point_or_an_exponent_as_numbers() {
    let o = parsed_object(
        r#"{"half":1.5,"big":1e30,"point":12345678901234567890.0,"inf":1e400,"zero":-0,"small":2.5e-3}"#,
    );
    assert_eq!(o["half"], n(1.5));
    assert_eq!(o["big"], n(1e30));
    assert_eq!(o["point"], n(12345678901234567890.0));
    assert_eq!(o["inf"], n(f64::INFINITY));
    assert!(matches!(o["zero"], Json::Number(z) if z == 0.0 && z.is_sign_negative()));
    assert_eq!(o["small"], n(0.0025));
}

#[test]
fn keeps_every_digit_of_instagram_ids() {
    // media.test.ts "Instagram ids"
    let ids: Vec<Option<String>> = objects_in_documents(
        &[r#"{"items":[{"pk":3700000000000000002},{"pk":3700000000000000004}]}"#],
        |o| o.contains_key("pk"),
    )
    .iter()
    .map(|o| str(o.get("pk")))
    .collect();
    assert_eq!(
        ids,
        vec![
            Some("3700000000000000002".to_string()),
            Some("3700000000000000004".to_string())
        ]
    );
}

#[test]
fn reads_strings_as_json_parse_does() {
    let o = parsed_object(
        r#"{"esc":"a\"b\\c\/d\b\f\n\r\t","u":"\u00e9\u20AC","pair":"\ud83d\ude00","lone":"x\ud83dy","low":"\ude00","raw":"çé😀"}"#,
    );
    assert_eq!(o["esc"], s("a\"b\\c/d\u{8}\u{c}\n\r\t"));
    assert_eq!(o["u"], s("é€"));
    assert_eq!(o["pair"], s("😀"));
    // JS keeps a lone surrogate; a Rust string cannot hold one, so it becomes U+FFFD
    assert_eq!(o["lone"], s("x\u{fffd}y"));
    assert_eq!(o["low"], s("\u{fffd}"));
    assert_eq!(o["raw"], s("çé😀"));
}

#[test]
fn refuses_what_json_parse_refuses() {
    for bad in [
        "{\"a\":1,}",
        "[1,]",
        "{'a':1}",
        "01",
        "1.",
        ".5",
        "+1",
        "1e",
        "-",
        "\"tab\there\"",
        "\"\\x\"",
        "\"\\u12\"",
        "{\"a\" 1}",
        "[1 2]",
        "tru",
        "NaN",
        "Infinity",
        "{} {}",
        "",
    ] {
        assert_eq!(parse_document(bad), Json::Null, "{bad:?}");
    }
}

#[test]
fn keeps_the_first_position_and_the_last_value_of_a_repeated_key() {
    let o = parsed_object(r#"{"b":1,"a":2,"b":3}"#);
    assert_eq!(o.keys().collect::<Vec<_>>(), vec!["b", "a"]);
    assert_eq!(o["b"], n(3.0));
}

#[test]
fn gives_up_on_documents_nested_past_the_limit() {
    let deep = |levels: usize| format!("{}{}", "[".repeat(levels), "]".repeat(levels));
    assert_ne!(parse_document(&deep(200)), Json::Null);
    assert_eq!(parse_document(&deep(100_000)), Json::Null);
}

#[test]
fn tells_a_document_nested_past_the_limit_from_one_that_is_no_json() {
    let deep = |levels: usize| format!("{}{}", "[".repeat(levels), "]".repeat(levels));
    // the same boundary as the parser's: the outermost value is at depth 0, so MAX_DEPTH + 1 brackets still read,
    // and a value inside the innermost of them doesn't
    let holding =
        |levels: usize, value: &str| format!("{}{value}{}", "[".repeat(levels), "]".repeat(levels));
    for (text, too_deep) in [
        (deep(MAX_DEPTH), false),
        (deep(MAX_DEPTH + 1), false),
        (deep(MAX_DEPTH + 2), true),
        (holding(MAX_DEPTH, "1"), false),
        (holding(MAX_DEPTH + 1, "1"), true),
        (holding(MAX_DEPTH + 1, r#""x""#), true),
        (holding(MAX_DEPTH + 1, "null"), true),
        (holding(MAX_DEPTH + 1, "-2"), true),
    ] {
        assert_eq!(nests_too_deep(&text), too_deep, "{}", text.len());
        assert_eq!(
            parse_document(&text) == Json::Null,
            too_deep,
            "{}",
            text.len()
        );
    }
    assert!(nests_too_deep(&format!(r#"{{"a":{}}}"#, deep(100_000))));
    // brackets in strings are text
    let quoted = format!(r#"{{"a":"{}\"{}"}}"#, "[".repeat(1000), "{".repeat(1000));
    assert!(!nests_too_deep(&quoted));
    assert!(!nests_too_deep("<!DOCTYPE html><html>Log in</html>"));
}

#[test]
fn reads_and_searches_the_deepest_document_it_takes_on_half_a_megabyte_of_stack() {
    let nested = |levels: usize| {
        format!(
            "{}{{}}{}",
            r#"{"a":"#.repeat(levels - 1),
            "}".repeat(levels - 1)
        )
    };
    std::thread::Builder::new()
        .stack_size(1 << 19)
        .spawn(move || {
            let deepest = parse_documents(&[nested(MAX_DEPTH + 1)]);
            assert_eq!(objects_in(&deepest, |_| true).len(), MAX_DEPTH + 1);
            assert_eq!(parse_document(&nested(MAX_DEPTH + 2)), Json::Null);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn reads_every_fixture_with_the_structure_serde_json_sees() {
    for fixture in FIXTURES {
        let ours = parse_document(fixture);
        let theirs: serde_json::Value = serde_json::from_str(fixture).expect("fixture parses");
        assert!(
            same(&ours, &theirs),
            "{}",
            &fixture[..60.min(fixture.len())]
        );
    }
    let reel = include_str!(
        "../../../../packages/shared/src/instagram/fixtures/instagram-reel-loggedout.txt"
    );
    match parse_document(reel) {
        Json::Array(lines) => {
            let theirs: Vec<serde_json::Value> = reel
                .lines()
                .map(|l| serde_json::from_str(l.trim_start_matches("for (;;);")).unwrap())
                .collect();
            assert_eq!(lines.len(), theirs.len());
            assert!(lines.iter().zip(&theirs).all(|(a, b)| same(a, b)));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn searches_depth_first_each_object_before_its_children_keys_sorted() {
    let doc = r#"{"z":{"k":"z","inner":{"k":"z.inner"}},"a":{"k":"a"},"k":"root","m":[{"k":"m0"},{"k":"m1"}]}"#;
    let found: Vec<String> = objects_in_documents(&[doc], |o| o.contains_key("k"))
        .iter()
        .map(|o| str(o.get("k")).unwrap())
        .collect();
    assert_eq!(found, vec!["root", "a", "m0", "m1", "z", "z.inner"]);
}

#[test]
fn sorts_keys_by_utf16_code_units_as_javascript_does() {
    // U+FF61 sorts after an emoji's surrogates in UTF-16 but before its bytes in UTF-8
    let doc = r#"{"｡":{"k":"halfwidth"},"😀":{"k":"emoji"}}"#;
    let found: Vec<String> = objects_in_documents(&[doc], |o| o.contains_key("k"))
        .iter()
        .map(|o| str(o.get("k")).unwrap())
        .collect();
    assert_eq!(found, vec!["emoji", "halfwidth"]);
}

#[test]
fn searches_roots_and_arrays_in_order() {
    let roots = parse_documents(&[r#"[{"k":2},{"k":1}]"#, r#"{"k":0}"#]);
    let found: Vec<Option<i64>> = objects_in(&roots, |o| o.contains_key("k"))
        .iter()
        .map(|o| int(o.get("k")))
        .collect();
    assert_eq!(found, vec![Some(2), Some(1), Some(0)]);
}

#[test]
fn str_takes_strings_and_whole_numbers_written_as_javascript_writes_them() {
    assert_eq!(str(Some(&s("x"))), Some("x".to_string()));
    assert_eq!(str(Some(&s(""))), Some(String::new()));
    assert_eq!(str(Some(&n(12.0))), Some("12".to_string()));
    assert_eq!(str(Some(&n(-0.0))), Some("0".to_string()));
    assert_eq!(
        str(Some(&n(2f64.powi(60)))),
        Some("1152921504606847000".to_string())
    );
    assert_eq!(str(Some(&n(1e21))), Some("1e+21".to_string()));
    assert_eq!(str(Some(&n(-1.5e300))), Some("-1.5e+300".to_string()));
    assert_eq!(str(Some(&n(1.5))), None);
    assert_eq!(str(Some(&n(f64::INFINITY))), None);
    assert_eq!(str(Some(&Json::Bool(true))), None);
    assert_eq!(str(Some(&Json::Null)), None);
    assert_eq!(str(None), None);
}

#[test]
fn num_and_int_read_numbers_and_numeric_strings_as_javascript_number_does() {
    let cases: [(&str, Option<f64>); 16] = [
        ("12", Some(12.0)),
        (" 12\n", Some(12.0)),
        ("\u{feff}7", Some(7.0)),
        ("1e3", Some(1000.0)),
        (".5", Some(0.5)),
        ("5.", Some(5.0)),
        ("+5", Some(5.0)),
        ("-2.5", Some(-2.5)),
        ("0x10", Some(16.0)),
        ("0b101", Some(5.0)),
        ("0o17", Some(15.0)),
        ("-0x10", None),
        ("1_000", None),
        ("inf", None),
        ("Infinity", None),
        ("  ", None),
    ];
    for (text, want) in cases {
        assert_eq!(num(Some(&s(text))), want, "{text:?}");
    }
    assert_eq!(num(Some(&s("nan"))), None);
    assert_eq!(num(Some(&s("1e"))), None);
    assert_eq!(num(Some(&n(2.5))), Some(2.5));
    assert_eq!(num(Some(&n(f64::INFINITY))), None);
    assert_eq!(num(Some(&Json::Bool(true))), None);
    assert_eq!(num(Some(&Json::Null)), None);
    assert_eq!(int(Some(&n(12.7))), Some(12));
    assert_eq!(int(Some(&n(-12.7))), Some(-12));
    assert_eq!(int(Some(&s("12.7"))), Some(12));
    assert_eq!(int(None), None);
}

#[test]
fn dict_arr_and_url_pick_out_objects_and_addresses() {
    let root = parse_document(r#"{"a":{"b":{"c":1}},"list":[{"x":1},2,"s",null,{"y":2}],"n":3}"#);
    assert!(dict(Some(&root), &["a", "b"]).is_some_and(|o| o.contains_key("c")));
    assert!(dict(Some(&root), &["a", "missing"]).is_none());
    assert!(dict(Some(&root), &["n"]).is_none());
    assert!(dict(None, &[]).is_none());
    let list = match &root {
        Json::Object(o) => arr(o.get("list")),
        _ => unreachable!(),
    };
    assert_eq!(list.len(), 2);
    assert!(arr(Some(&root)).is_empty());
    assert_eq!(
        url(Some(&s("HTTPS://cdn.example/a.jpg"))),
        Some("HTTPS://cdn.example/a.jpg".to_string())
    );
    assert_eq!(url(Some(&s("http://x"))), Some("http://x".to_string()));
    assert_eq!(url(Some(&s("ftp://x"))), None);
    assert_eq!(url(Some(&s("/relative"))), None);
    assert_eq!(url(Some(&n(1.0))), None);
}

/// The profile fixtures are arrays of documents, each a JSON text of its own: every one of them is read the same way.
#[test]
fn reads_every_inner_document_of_the_profile_fixtures_with_the_structure_serde_json_sees() {
    let pages = [
        include_str!(
            "../../../../packages/shared/src/instagram/fixtures/instagram-profile-page.json"
        ),
        include_str!(
            "../../../../packages/shared/src/instagram/fixtures/instagram-profile-loggedout.json"
        ),
        include_str!(
            "../../../../packages/shared/src/instagram/fixtures/instagram-profile-locked.json"
        ),
    ];
    for page in pages {
        let documents: Vec<String> =
            serde_json::from_str(page).expect("fixture is an array of texts");
        assert!(!documents.is_empty());
        for document in &documents {
            let theirs: serde_json::Value =
                serde_json::from_str(document).expect("document parses");
            assert!(
                same(&parse_document(document), &theirs),
                "{}",
                &document[..60.min(document.len())]
            );
        }
    }
}

#[test]
fn reads_a_generated_corpus_with_the_structure_serde_json_sees() {
    let corpus = [
        // nested arrays, empty and mixed
        r#"[[],[[]],[[1,[2,[3,[4]]]],"a",null,true,false],{"a":[[{"b":[]}]]}]"#,
        // big integers inside arrays and objects (ids past a double stay their digits)
        r#"[12345678901234567890,9007199254740993,[3400000000000000001,[18446744073709551615]]]"#,
        r#"{"ids":[3400000000000000001,3400000000000000002],"nested":{"pk":9007199254740993,"list":[[9007199254740993]]}}"#,
        // escapes, including surrogate pairs, escaped quotes and backslashes
        r#"["Aé中","😀","a\"b\\c\/d","\b\f\n\r\t","\u0000"]"#,
        r#"{"k😀":"v😀w","emoji":"😀 ünï"}"#,
        // numbers that stay numbers
        r#"[0,-1,1.5,-0.25,1e3,1E-2,2.5e+10]"#,
        // whitespace in odd places
        " \n\t[ 1 , { \"a\" : [ 2 , 3 ] } ]\r\n",
    ];
    for text in corpus {
        let theirs: serde_json::Value = serde_json::from_str(text).expect("corpus text parses");
        assert!(same(&parse_document(text), &theirs), "{text}");
    }
    // generated: arrays nested to varying depths, each holding a big id and a surrogate pair
    for depth in 1..=40 {
        let text = format!(
            "{}12345678901234567890,\"\\ud83d\\ude00\"{}",
            "[1,".repeat(depth),
            "]".repeat(depth)
        );
        let theirs: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(same(&parse_document(&text), &theirs), "depth {depth}");
    }
}
