//! HLS playlists: master variants, audio renditions, media fragments (TS `media/hls.ts`).

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::js::{
    finite_number, js_num_string, js_number, js_parse_float, number_or_zero, resolve_url,
};
use super::quality::{audio_only, quality_label};
use crate::engine::fragments::{ByteRange, Fragment, FragmentKey, FragmentPlan};
use crate::model::MediaFormatOption;

#[derive(Debug, Clone, PartialEq)]
pub struct HlsVariant {
    pub url: String,
    pub bandwidth: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub codecs: String,
    pub audio_group: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsAudio {
    pub group_id: String,
    pub name: String,
    pub url: Option<String>,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HlsMaster {
    pub variants: Vec<HlsVariant>,
    pub audio: Vec<HlsAudio>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HlsMedia {
    pub plan: FragmentPlan,
    /// No `#EXT-X-ENDLIST`: a live stream.
    pub live: bool,
    /// SAMPLE-AES or a vendor key format.
    pub drm: bool,
    /// Has an init map (fragmented mp4).
    pub fmp4: bool,
    pub duration: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HlsPlaylist {
    Master(HlsMaster),
    Media(HlsMedia),
}

static ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([A-Z0-9-]+)=("[^"]*"|[^,]*)"#).unwrap());
static RESOLUTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]+)x([0-9]+)$").unwrap());
static VARIANT_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]+)x([0-9]+)@([0-9]+)$").unwrap());
static DOLBY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(ac-3|ec-3)").unwrap());

/// An attribute list (`KEY=value,KEY="quoted, value"`); quotes are removed, later keys win.
pub fn parse_attributes(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for m in ATTRIBUTE.captures_iter(text) {
        let value = &m[2];
        let value = if value.starts_with('"') {
            // JS `slice(1, -1)`: drops the first and last character.
            let mut chars = value.chars();
            chars.next();
            chars.next_back();
            chars.as_str()
        } else {
            value
        };
        out.insert(m[1].to_string(), value.to_string());
    }
    out
}

/// Everything after the first `:` (the whole line when there is none).
fn tag_value(line: &str) -> &str {
    line.find(':').map_or(line, |i| &line[i + 1..])
}

fn attr<'a>(a: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    a.get(key).map(String::as_str)
}

fn non_empty<'a>(a: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    attr(a, key).filter(|v| !v.is_empty())
}

/// `num(...)` of the TS: absent, empty or non-finite text is `None`.
fn num(value: Option<&str>) -> Option<f64> {
    value.filter(|v| !v.is_empty()).and_then(finite_number)
}

#[derive(Clone, Copy)]
struct PendingRange {
    length: u64,
    offset: Option<u64>,
}

fn to_u64(value: f64) -> u64 {
    if value.is_nan() || value < 0.0 {
        0
    } else {
        value as u64
    }
}

/// `None` when the length is empty or not a number.
fn parse_byte_range(text: &str) -> Option<PendingRange> {
    let mut parts = text.split('@');
    let length = parts.next().unwrap_or("");
    if length.trim().is_empty() || js_number(length).is_nan() {
        return None;
    }
    let offset = parts.next().map(|o| to_u64(js_number(o)));
    Some(PendingRange {
        length: to_u64(js_number(length)),
        offset,
    })
}

fn byte_range_of(start: u64, length: u64) -> ByteRange {
    ByteRange {
        start,
        end: start.saturating_add(length).saturating_sub(1),
    }
}

fn parse_iv(text: Option<&str>) -> Option<[u8; 16]> {
    let text = text.filter(|t| !t.is_empty())?;
    let digits = if text.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("0x")) {
        &text[2..]
    } else {
        text
    };
    let hex = format!("{digits:0>32}");
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut iv = [0u8; 16];
    for (i, byte) in iv.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(iv)
}

/// Parses a master or media playlist; `url` is the playlist's own address (relative references
/// resolve against it). The error is an unusable address.
pub fn parse_hls(text: &str, url: &str) -> Result<HlsPlaylist, String> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.iter().any(|l| l.starts_with("#EXT-X-STREAM-INF")) {
        parse_master(&lines, url).map(HlsPlaylist::Master)
    } else {
        parse_media(&lines, url).map(HlsPlaylist::Media)
    }
}

fn parse_master(lines: &[&str], url: &str) -> Result<HlsMaster, String> {
    let mut variants = Vec::new();
    let mut audio = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("#EXT-X-STREAM-INF:") {
            let a = parse_attributes(tag_value(line));
            let mut j = i + 1;
            while j < lines.len() && lines[j].starts_with('#') {
                j += 1;
            }
            if j >= lines.len() {
                break;
            }
            let res = RESOLUTION.captures(attr(&a, "RESOLUTION").unwrap_or(""));
            let dimension = |n: usize| res.as_ref().and_then(|r| r[n].parse::<u32>().ok());
            variants.push(HlsVariant {
                url: resolve_url(lines[j], url)?,
                bandwidth: num(attr(&a, "BANDWIDTH")).unwrap_or(0.0),
                width: dimension(1),
                height: dimension(2),
                frame_rate: num(attr(&a, "FRAME-RATE")),
                codecs: attr(&a, "CODECS").unwrap_or("").to_string(),
                audio_group: attr(&a, "AUDIO").map(str::to_string),
            });
            i = j;
        } else if line.starts_with("#EXT-X-MEDIA:") {
            let a = parse_attributes(tag_value(line));
            if attr(&a, "TYPE") == Some("AUDIO") {
                audio.push(HlsAudio {
                    group_id: attr(&a, "GROUP-ID").unwrap_or("").to_string(),
                    name: attr(&a, "NAME").unwrap_or("").to_string(),
                    url: non_empty(&a, "URI")
                        .map(|u| resolve_url(u, url))
                        .transpose()?,
                    is_default: attr(&a, "DEFAULT") == Some("YES"),
                });
            }
        }
        i += 1;
    }
    Ok(HlsMaster { variants, audio })
}

fn parse_media(lines: &[&str], url: &str) -> Result<HlsMedia, String> {
    let mut fragments: Vec<Fragment> = Vec::new();
    let mut init: Option<Fragment> = None;
    let mut current_map: Option<String> = None;
    let mut key: Option<FragmentKey> = None;
    let mut drm = false;
    let mut live = true;
    let mut sequence: u64 = 0;
    let mut duration = 0.0;
    let mut pending_range: Option<PendingRange> = None;
    let mut range_ends: HashMap<String, u64> = HashMap::new();

    for line in lines {
        if line.starts_with("#EXT-X-MEDIA-SEQUENCE:") {
            sequence = to_u64(number_or_zero(tag_value(line)));
        } else if line.starts_with("#EXTINF:") {
            let d = js_parse_float(tag_value(line));
            duration += if d.is_nan() { 0.0 } else { d };
        } else if line.starts_with("#EXT-X-BYTERANGE:") {
            pending_range = parse_byte_range(tag_value(line));
        } else if line.starts_with("#EXT-X-KEY:") {
            let a = parse_attributes(tag_value(line));
            let method = attr(&a, "METHOD").unwrap_or("NONE").to_uppercase();
            let key_format = non_empty(&a, "KEYFORMAT");
            if method == "NONE" {
                key = None;
            } else if method == "AES-128"
                && key_format.is_none_or(|f| f == "identity")
                && non_empty(&a, "URI").is_some()
            {
                key = Some(FragmentKey {
                    url: resolve_url(non_empty(&a, "URI").unwrap_or_default(), url)?,
                    iv: parse_iv(attr(&a, "IV")),
                });
            } else {
                drm = true;
            }
        } else if line.starts_with("#EXT-X-MAP:") {
            let a = parse_attributes(tag_value(line));
            let Some(uri) = non_empty(&a, "URI") else {
                continue;
            };
            let map_url = resolve_url(uri, url)?;
            let byte_range = non_empty(&a, "BYTERANGE");
            let mut fragment = Fragment::new(map_url.clone(), 0);
            if key.is_some() {
                // a key without an IV takes the sequence number of the segment that follows
                fragment.key = key.clone();
                fragment.sequence = sequence;
            }
            if let Some(range) = byte_range.and_then(parse_byte_range) {
                fragment.range = Some(byte_range_of(range.offset.unwrap_or(0), range.length));
            }
            let id = format!("{map_url}#{}", byte_range.unwrap_or(""));
            if init.is_none() {
                init = Some(fragment);
            } else if current_map.as_deref() != Some(id.as_str()) {
                fragments.push(fragment);
            }
            current_map = Some(id);
        } else if *line == "#EXT-X-ENDLIST" {
            live = false;
        } else if !line.starts_with('#') {
            let fragment_url = resolve_url(line, url)?;
            let mut fragment = Fragment::new(fragment_url.clone(), sequence);
            fragment.key = key.clone();
            if let Some(range) = pending_range.take() {
                let start = range
                    .offset
                    .or_else(|| range_ends.get(&fragment_url).copied())
                    .unwrap_or(0);
                fragment.range = Some(byte_range_of(start, range.length));
                range_ends.insert(fragment_url, start.saturating_add(range.length));
            }
            fragments.push(fragment);
            sequence += 1;
        }
    }
    let fmp4 = init.is_some();
    Ok(HlsMedia {
        plan: FragmentPlan { init, fragments },
        live,
        drm,
        fmp4,
        duration,
    })
}

/// True when `a` is the better download of the two (AAC/unspecified audio first, then bandwidth).
fn better(a: &HlsVariant, b: &HlsVariant) -> bool {
    let aac = i32::from(!DOLBY.is_match(&a.codecs)) - i32::from(!DOLBY.is_match(&b.codecs));
    if aac != 0 {
        aac > 0
    } else {
        a.bandwidth > b.bandwidth
    }
}

pub fn variant_key(v: &HlsVariant) -> String {
    match (v.width, v.height) {
        (width, Some(height)) => format!(
            "{}x{height}@{}",
            width.map_or_else(|| "null".to_string(), |w| w.to_string()),
            js_num_string(v.bandwidth)
        ),
        _ => format!("@{}", js_num_string(v.bandwidth)),
    }
}

/// One quality per height (the better variant of it), tallest first, then audio only.
pub fn hls_options(master: &HlsMaster) -> Vec<MediaFormatOption> {
    let mut best: Vec<(String, &HlsVariant)> = Vec::new();
    for v in &master.variants {
        let group = v.height.map_or_else(|| variant_key(v), |h| format!("h{h}"));
        match best.iter_mut().find(|(g, _)| *g == group) {
            Some((_, current)) => {
                if better(v, current) {
                    *current = v;
                }
            }
            None => best.push((group, v)),
        }
    }
    let mut chosen: Vec<&HlsVariant> = best.into_iter().map(|(_, v)| v).collect();
    chosen.sort_by(|a, b| {
        b.height.unwrap_or(0).cmp(&a.height.unwrap_or(0)).then(
            b.bandwidth
                .partial_cmp(&a.bandwidth)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    let mut options: Vec<MediaFormatOption> = chosen
        .into_iter()
        .map(|v| {
            let key = variant_key(v);
            MediaFormatOption {
                id: key.clone(),
                label: quality_label(v.height, v.frame_rate, v.bandwidth),
                format_selector: key,
                audio_only: false,
                height: v.height,
            }
        })
        .collect();
    options.push(audio_only());
    options
}

pub fn best_variant(master: &HlsMaster) -> Option<&HlsVariant> {
    let mut best: Option<&HlsVariant> = None;
    for v in &master.variants {
        let take = match best {
            None => true,
            Some(b) => {
                let (vh, bh) = (v.height.unwrap_or(0), b.height.unwrap_or(0));
                vh > bh || (vh == bh && better(v, b))
            }
        };
        if take {
            best = Some(v);
        }
    }
    best
}

pub fn lowest_variant(master: &HlsMaster) -> Option<&HlsVariant> {
    master.variants.iter().fold(None, |low, v| match low {
        Some(l) if v.bandwidth >= l.bandwidth || v.bandwidth.is_nan() => Some(l),
        _ => Some(v),
    })
}

/// The variant with this key; if the playlist changed, the closest bandwidth at the same height.
pub fn pick_variant<'a>(master: &'a HlsMaster, key: &str) -> Option<&'a HlsVariant> {
    if let Some(exact) = master.variants.iter().find(|v| variant_key(v) == key) {
        return Some(exact);
    }
    let m = VARIANT_KEY.captures(key)?;
    let height: u32 = m[2].parse().ok()?;
    let bandwidth: f64 = m[3].parse().ok()?;
    master
        .variants
        .iter()
        .filter(|v| v.height == Some(height))
        .fold(None, |a: Option<&HlsVariant>, b| match a {
            Some(a) if (b.bandwidth - bandwidth).abs() >= (a.bandwidth - bandwidth).abs() => {
                Some(a)
            }
            _ => Some(b),
        })
}

/// The variant's separate audio playlist (DEFAULT=YES first), or `None` when the audio is inside
/// the variant.
pub fn audio_for<'a>(master: &'a HlsMaster, v: &HlsVariant) -> Option<&'a HlsAudio> {
    let group_id = v.audio_group.as_deref().filter(|g| !g.is_empty())?;
    let group: Vec<&HlsAudio> = master
        .audio
        .iter()
        .filter(|a| a.group_id == group_id && a.url.is_some())
        .collect();
    group
        .iter()
        .find(|a| a.is_default)
        .or_else(|| group.first())
        .copied()
}
