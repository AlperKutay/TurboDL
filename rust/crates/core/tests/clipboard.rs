//! Port of `packages/shared/src/clipboard.test.ts`.

use turbodl_core::clipboard::clipboard_link;

fn exts() -> Vec<String> {
    ["zip", "mp4", "pdf"].map(String::from).to_vec()
}

#[test]
fn accepts_a_copied_link_to_a_file_type_on_the_capture_list() {
    assert_eq!(
        clipboard_link("https://files.example.com/a/setup.ZIP", &exts()).as_deref(),
        Some("https://files.example.com/a/setup.ZIP")
    );
    assert_eq!(
        clipboard_link("  http://x.example/film.mp4\n", &exts()).as_deref(),
        Some("http://x.example/film.mp4")
    );
}

#[test]
fn reads_the_extension_from_the_path_not_the_query_string_or_fragment() {
    assert_eq!(
        clipboard_link("https://x.example/get/report.pdf?token=a.b#page=2", &exts()).as_deref(),
        Some("https://x.example/get/report.pdf?token=a.b#page=2")
    );
    assert_eq!(
        clipboard_link("https://x.example/download?file=a.zip", &exts()),
        None
    );
}

#[test]
fn decodes_encoded_file_names() {
    assert_eq!(
        clipboard_link("https://x.example/T%C3%BCrk%C3%A7e%20dosya.zip", &exts()).as_deref(),
        Some("https://x.example/T%C3%BCrk%C3%A7e%20dosya.zip")
    );
}

#[test]
fn ignores_text_that_is_not_a_single_http_link_to_a_listed_file_type() {
    for text in [
        "https://x.example/page.html",
        "https://x.example/",
        "ftp://x.example/a.zip",
        "download: https://x.example/a.zip",
        "a.zip",
        "",
    ] {
        assert_eq!(clipboard_link(text, &exts()), None, "{text:?}");
    }
    let long = format!("https://x.example/{}.zip", "a".repeat(2000));
    assert_eq!(clipboard_link(&long, &exts()), None);
}
