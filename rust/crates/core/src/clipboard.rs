//! Port of `packages/shared/src/clipboard.ts`: which copied text is a download link.

use crate::categories::get_extension;
use crate::filename::filename_from_url;

/// Longest text taken for a link, in UTF-16 units (JS `String.length`).
const MAX_LENGTH: usize = 2000;

/// The URL in copied text when it is a single http(s) link to a file type on the capture list.
pub fn clipboard_link(text: &str, extensions: &[String]) -> Option<String> {
    let value = text.trim();
    if value.is_empty()
        || value.encode_utf16().count() > MAX_LENGTH
        || value.chars().any(char::is_whitespace)
    {
        return None;
    }
    let url = url::Url::parse(value).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let ext = get_extension(&filename_from_url(value)?);
    (!ext.is_empty() && extensions.contains(&ext)).then(|| value.to_string())
}
