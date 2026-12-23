use std::collections::HashSet;
use turbodl_core::filename::*;

#[test]
fn content_disposition_reads_quoted_and_bare_filenames() {
    assert_eq!(
        parse_content_disposition(Some(r#"attachment; filename="report.pdf""#)).as_deref(),
        Some("report.pdf")
    );
    assert_eq!(
        parse_content_disposition(Some("attachment; filename=plain.zip")).as_deref(),
        Some("plain.zip")
    );
    assert_eq!(
        parse_content_disposition(Some(r#"attachment; filename="a \"b\".txt""#)).as_deref(),
        Some(r#"a "b".txt"#)
    );
}

#[test]
fn content_disposition_prefers_rfc5987_filename_star() {
    assert_eq!(
        parse_content_disposition(Some(
            "attachment; filename*=UTF-8''r%C3%A9sum%C3%A9%20final.zip"
        ))
        .as_deref(),
        Some("résumé final.zip")
    );
    assert_eq!(
        parse_content_disposition(Some(
            r#"attachment; filename="fallback.zip"; filename*=UTF-8''na%C3%AFve.zip"#
        ))
        .as_deref(),
        Some("naïve.zip")
    );
}

#[test]
fn content_disposition_repairs_raw_utf8_bytes_that_arrived_as_latin1() {
    assert_eq!(
        parse_content_disposition(Some("attachment; filename=\"caf\u{c3}\u{a9}.zip\"")).as_deref(),
        Some("café.zip")
    );
}

#[test]
fn latin1_bytes_of_utf8_are_repaired() {
    assert_eq!(
        parse_content_disposition(Some("attachment; filename=\"Ã¼ber.txt\"")).as_deref(),
        Some("über.txt")
    );
}

#[test]
fn content_disposition_returns_none_without_filename() {
    assert_eq!(parse_content_disposition(None), None);
    assert_eq!(parse_content_disposition(Some("inline")), None);
}

#[test]
fn sanitize_replaces_characters_illegal_on_windows() {
    assert_eq!(
        sanitize_filename("a<b>c:d\"e/f\\g|h?i*j.txt"),
        "a_b_c_d_e_f_g_h_i_j.txt"
    );
}

#[test]
fn sanitize_handles_reserved_names_trailing_dots_and_empty_input() {
    assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
    assert_eq!(sanitize_filename("  name. . "), "name");
    assert_eq!(sanitize_filename(""), "download");
    assert_eq!(sanitize_filename("a\u{1}b.zip"), "ab.zip");
}

#[test]
fn sanitize_limits_the_length_but_keeps_the_extension() {
    let out = sanitize_filename(&format!("{}.zip", "x".repeat(300)));
    assert_eq!(out.chars().count(), 200);
    assert!(out.ends_with(".zip"));
}

#[test]
fn sanitize_keeps_non_ascii_characters() {
    assert_eq!(sanitize_filename("Résumé Ærø.pdf"), "Résumé Ærø.pdf");
}

#[test]
fn path_traversal_is_flattened() {
    assert_eq!(sanitize_filename("../../x.exe"), ".._.._x.exe");
}

#[test]
fn filename_from_url_decodes_the_last_path_segment() {
    assert_eq!(
        filename_from_url("https://x.com/dir/My%20File.zip?x=1").as_deref(),
        Some("My File.zip")
    );
}

#[test]
fn filename_from_url_returns_none_without_a_usable_segment() {
    assert_eq!(filename_from_url("https://x.com/"), None);
    assert_eq!(filename_from_url("not a url"), None);
}

#[test]
fn unique_name_adds_a_counter_before_the_extension() {
    let taken: HashSet<&str> = ["a.zip", "a (1).zip"].into_iter().collect();
    assert_eq!(unique_name("a.zip", |n| taken.contains(n)), "a (2).zip");
    assert_eq!(unique_name("free.zip", |n| taken.contains(n)), "free.zip");
    assert_eq!(unique_name("noext", |n| n == "noext"), "noext (1)");
}

#[test]
fn split_ext_splits_the_extension_with_its_dot() {
    assert_eq!(split_ext("a.b.zip"), ("a.b", ".zip"));
    assert_eq!(split_ext(".hidden"), (".hidden", ""));
}

/// Linux holds a name to 255 bytes, the temp files' endings included.
#[test]
fn sanitize_limits_the_bytes_of_a_name_not_its_characters() {
    let out = sanitize_filename(&format!("{}.mp4", "漢".repeat(150)));
    assert_eq!(out, format!("{}.mp4", "漢".repeat(65)));
    let longest = format!("{} (9999).mp4.turbodl-t0.turbodl", "漢".repeat(65));
    assert!(longest.len() <= 255, "{}", longest.len());
}
