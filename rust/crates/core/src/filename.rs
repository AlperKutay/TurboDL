//! File-name handling: Content-Disposition parsing, sanitizing and de-duplication.
//! Port of `packages/shared/src/filename.ts`.
//!
//! A name's length is counted in UTF-8 bytes, as Linux does; the TS source counts UTF-16 units.

use std::sync::LazyLock;

use percent_encoding::percent_decode_str;
use regex::Regex;

/// Bytes: Linux takes 255, and a number for a repeated name (` (12)`) and the temp files' endings
/// (`.turbodl-t0.turbodl`) come after it.
const MAX_NAME_BYTES: usize = 200;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

static RESERVED: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(con|prn|aux|nul|com[1-9]|lpt[1-9])$"));
static STAR: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)filename\*\s*=\s*([^']*)'[^']*'([^;]+)"));
static QUOTED: LazyLock<Regex> = LazyLock::new(|| re(r#"(?i)filename\s*=\s*"((?:[^"\\]|\\.)*)""#));
static BARE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)filename\s*=\s*([^;]+)"));
static PCT_BYTE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)%([0-9a-f]{2})"));
static BACKSLASH_ESCAPE: LazyLock<Regex> = LazyLock::new(|| re(r"\\(.)"));

/// JS `String.prototype.trim` also strips U+FEFF.
fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

pub fn sanitize_filename(input: &str) -> String {
    let replaced: String = input
        .chars()
        .filter(|c| !matches!(*c, '\u{0}'..='\u{1f}' | '\u{7f}'))
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = replaced
        .trim_matches(is_js_space)
        .trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return "download".to_string();
    }
    let (base, ext) = split_ext(name);
    let mut base = base.to_string();
    let mut ext = ext;
    if RESERVED.is_match(&base) {
        base = format!("_{base}");
    }
    if ext.chars().count() > 20 {
        base.push_str(ext);
        ext = "";
    }
    // the extension is at most 20 characters, 80 bytes
    base.truncate(base.floor_char_boundary(MAX_NAME_BYTES - ext.len()));
    format!("{base}{ext}")
}

/// Servers often send raw UTF-8 bytes in `filename=`; HTTP stacks decode them as latin1.
fn repair_mojibake(value: &str) -> String {
    let all_latin1 = value.chars().all(|c| (c as u32) <= 0xff);
    let any_high = value.chars().any(|c| (0x80..=0xff).contains(&(c as u32)));
    if !any_high || !all_latin1 {
        return value.to_string();
    }
    let bytes: Vec<u8> = value.chars().map(|c| c as u32 as u8).collect();
    String::from_utf8(bytes).unwrap_or_else(|_| value.to_string())
}

/// Equivalent of JS `decodeURIComponent`: `None` on a malformed escape or invalid UTF-8.
pub(crate) fn decode_uri_component(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'%' {
            let ok = bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
            if !ok {
                return None;
            }
        }
    }
    percent_decode_str(raw)
        .decode_utf8()
        .ok()
        .map(|s| s.into_owned())
}

pub fn parse_content_disposition(header: Option<&str>) -> Option<String> {
    let header = header.filter(|h| !h.is_empty())?;
    if let Some(star) = STAR.captures(header) {
        let charset = star[1].trim().to_lowercase();
        let mut raw = star[2].trim();
        if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
            raw = &raw[1..raw.len() - 1];
        }
        if charset == "utf-8" || charset.is_empty() {
            if let Some(decoded) = decode_uri_component(raw) {
                return Some(decoded);
            }
            // fall back to filename=
        } else {
            let decoded = PCT_BYTE.replace_all(raw, |caps: &regex::Captures| {
                let byte = u8::from_str_radix(&caps[1], 16).unwrap_or(0);
                char::from(byte).to_string()
            });
            return Some(decoded.into_owned());
        }
    }
    if let Some(quoted) = QUOTED.captures(header) {
        let unescaped = BACKSLASH_ESCAPE.replace_all(&quoted[1], "$1");
        return Some(repair_mojibake(&unescaped));
    }
    if let Some(bare) = BARE.captures(header) {
        return Some(repair_mojibake(bare[1].trim()));
    }
    None
}

pub fn filename_from_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let last = parsed.path().split('/').rfind(|s| !s.is_empty())?;
    Some(decode_uri_component(last).unwrap_or_else(|| last.to_string()))
}

pub fn unique_name(name: &str, exists: impl Fn(&str) -> bool) -> String {
    if !exists(name) {
        return name.to_string();
    }
    let (base, ext) = split_ext(name);
    for i in 1..10000 {
        let candidate = format!("{base} ({i}){ext}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{base} ({millis}){ext}")
}
