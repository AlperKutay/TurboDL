use turbodl_core::categories::*;
use turbodl_core::model::Category;

#[test]
fn get_extension_returns_the_lower_case_extension_of_the_last_path_part() {
    assert_eq!(get_extension("a/b/Setup.EXE"), "exe");
    assert_eq!(get_extension("C:\\x\\archive.tar.gz"), "gz");
}

#[test]
fn get_extension_returns_empty_when_there_is_no_extension() {
    assert_eq!(get_extension("README"), "");
    assert_eq!(get_extension(".hidden"), "");
    assert_eq!(get_extension("file."), "");
}

#[test]
fn categorize_maps_extensions_to_categories() {
    assert_eq!(categorize("film.MKV", None), Category::Video);
    assert_eq!(categorize("song.mp3", None), Category::Music);
    assert_eq!(categorize("app.dmg", None), Category::Programs);
    assert_eq!(categorize("a.7z", None), Category::Archives);
    assert_eq!(categorize("cv.pdf", None), Category::Documents);
    assert_eq!(categorize("p.png", None), Category::Images);
    assert_eq!(categorize("data.xyz", None), Category::Other);
}

#[test]
fn categorize_falls_back_to_the_mime_type_when_the_name_has_no_extension() {
    assert_eq!(
        categorize("download", Some("application/zip")),
        Category::Archives
    );
    assert_eq!(
        categorize("download", Some("application/octet-stream")),
        Category::Other
    );
}

#[test]
fn extension_from_mime_ignores_parameters_and_case() {
    assert_eq!(extension_from_mime(Some("Video/MP4; codecs=avc1")), "mp4");
    assert_eq!(extension_from_mime(None), "");
}

#[test]
fn defaults_capture_common_download_types_but_not_page_assets() {
    for ext in ["zip", "exe", "dmg", "mp4", "mp3", "pdf", "iso"] {
        assert!(DEFAULT_CAPTURE_EXTENSIONS.contains(&ext), "{ext}");
    }
    for ext in ["ts", "png", "txt", "html"] {
        assert!(!DEFAULT_CAPTURE_EXTENSIONS.contains(&ext), "{ext}");
    }
}

#[test]
fn labels_are_english() {
    assert_eq!(Category::Music.label(), "Music");
    assert_eq!(Category::Archives.label(), "Archives");
}
