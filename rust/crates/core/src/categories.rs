//! Extension and MIME based categories. Port of `packages/shared/src/categories.ts`.

use crate::model::Category;

const VIDEO: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "3gp", "ts", "m2ts",
];
const MUSIC: &[&str] = &[
    "mp3", "wav", "flac", "aac", "m4a", "ogg", "opus", "wma", "aiff",
];
const PROGRAMS: &[&str] = &[
    "exe", "msi", "msix", "dmg", "pkg", "apk", "deb", "rpm", "appimage",
];
const ARCHIVES: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "img", "cab",
];
const DOCUMENTS: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "csv",
    "epub",
];
const IMAGES: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "tif", "tiff", "heic", "psd", "ico",
];

const MIME_EXTENSIONS: &[(&str, &str)] = &[
    ("application/zip", "zip"),
    ("application/x-zip-compressed", "zip"),
    ("application/x-rar-compressed", "rar"),
    ("application/vnd.rar", "rar"),
    ("application/x-7z-compressed", "7z"),
    ("application/gzip", "gz"),
    ("application/x-gzip", "gz"),
    ("application/x-tar", "tar"),
    ("application/x-bzip2", "bz2"),
    ("application/x-xz", "xz"),
    ("application/x-iso9660-image", "iso"),
    ("application/x-msdownload", "exe"),
    ("application/x-msdos-program", "exe"),
    ("application/x-msi", "msi"),
    ("application/x-apple-diskimage", "dmg"),
    ("application/vnd.android.package-archive", "apk"),
    ("application/pdf", "pdf"),
    ("application/msword", "doc"),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "docx",
    ),
    ("application/vnd.ms-excel", "xls"),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsx",
    ),
    ("application/vnd.ms-powerpoint", "ppt"),
    (
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "pptx",
    ),
    ("application/epub+zip", "epub"),
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/x-matroska", "mkv"),
    ("video/quicktime", "mov"),
    ("video/x-msvideo", "avi"),
    ("video/x-flv", "flv"),
    ("audio/mpeg", "mp3"),
    ("audio/mp4", "m4a"),
    ("audio/aac", "aac"),
    ("audio/flac", "flac"),
    ("audio/ogg", "ogg"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
];

/// Extensions the browser extension captures by default (video minus `ts`/`m2ts`,
/// music, programs, archives, office documents, `bin`).
pub const DEFAULT_CAPTURE_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "3gp", "mp3", "wav",
    "flac", "aac", "m4a", "ogg", "opus", "wma", "aiff", "exe", "msi", "msix", "dmg", "pkg", "apk",
    "deb", "rpm", "appimage", "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso",
    "img", "cab", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "epub",
    "bin",
];

pub fn get_extension(name: &str) -> String {
    let base = name.rsplit(['\\', '/']).next().unwrap_or("");
    match base.rfind('.') {
        Some(dot) if dot > 0 && dot != base.len() - 1 => base[dot + 1..].to_lowercase(),
        _ => String::new(),
    }
}

pub fn extension_from_mime(mime: Option<&str>) -> &'static str {
    let Some(mime) = mime.filter(|m| !m.is_empty()) else {
        return "";
    };
    let key = mime.split(';').next().unwrap_or("").trim().to_lowercase();
    MIME_EXTENSIONS
        .iter()
        .find(|(m, _)| *m == key)
        .map_or("", |(_, ext)| ext)
}

pub fn categorize(filename: &str, mime: Option<&str>) -> Category {
    let mut ext = get_extension(filename);
    if ext.is_empty() {
        ext = extension_from_mime(mime).to_string();
    }
    if ext.is_empty() {
        return Category::Other;
    }
    let ext = ext.as_str();
    for (category, list) in [
        (Category::Video, VIDEO),
        (Category::Music, MUSIC),
        (Category::Programs, PROGRAMS),
        (Category::Archives, ARCHIVES),
        (Category::Documents, DOCUMENTS),
        (Category::Images, IMAGES),
    ] {
        if list.contains(&ext) {
            return category;
        }
    }
    Category::Other
}
