//! DASH manifests: representations and their fragment plans (TS `media/dash.ts`).
//!
//! The XML is read with `roxmltree`: read-only, DTDs are refused and nothing external is ever
//! loaded.

use std::sync::LazyLock;

use regex::Regex;
use roxmltree::{Document, Node};

use super::js::{finite_number, js_num_string, js_number, resolve_url};
use super::quality::{audio_only, quality_label};
use crate::engine::fragments::{ByteRange, Fragment, FragmentPlan};
use crate::model::MediaFormatOption;

/// A hostile or broken manifest could ask for billions of fragments.
const MAX_FRAGMENTS: f64 = 1_000_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepKind {
    Video,
    Audio,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DashSource {
    File { url: String },
    Fragments(FragmentPlan),
}

#[derive(Debug, Clone, PartialEq)]
pub struct DashRepresentation {
    pub id: String,
    pub kind: RepKind,
    pub bandwidth: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub codecs: String,
    pub mime_type: String,
    pub protected: bool,
    /// `None`: addressing TurboDL does not handle.
    pub source: Option<DashSource>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DashManifest {
    pub live: bool,
    pub multi_period: bool,
    pub duration: Option<f64>,
    pub representations: Vec<DashRepresentation>,
}

static ISO_DURATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^P(?:([0-9]+(?:\.[0-9]+)?)D)?(?:T(?:([0-9]+(?:\.[0-9]+)?)H)?(?:([0-9]+(?:\.[0-9]+)?)M)?(?:([0-9]+(?:\.[0-9]+)?)S)?)?$",
    )
    .unwrap()
});
static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$(RepresentationID|Number|Time|Bandwidth|)(?:%0([0-9]+)d)?\$").unwrap()
});
static VIDEO_CODECS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(avc|hev|hvc|vp0?9|av01|vp8)").unwrap());
static AUDIO_CODECS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(mp4a|opus|vorbis|ac-3|ec-3|flac)").unwrap());
static MP4A: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)mp4a").unwrap());

/// An ISO 8601 duration in seconds (`PT1H2M3S`, `P1DT1S`); `None` when it does not parse.
pub fn parse_iso_duration(text: Option<&str>) -> Option<f64> {
    let text = text?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let m = ISO_DURATION.captures(trimmed)?;
    if trimmed == "P" || trimmed == "PT" {
        return None;
    }
    let part = |i: usize| m.get(i).map_or(0.0, |g| js_number(g.as_str()));
    Some(part(1) * 86400.0 + part(2) * 3600.0 + part(3) * 60.0 + part(4))
}

/// The values a `$...$` identifier of a segment template can take; `None` leaves the identifier
/// as written.
#[derive(Debug, Clone, Copy)]
pub struct TemplateVars<'a> {
    pub representation_id: &'a str,
    pub bandwidth: f64,
    pub number: Option<f64>,
    pub time: Option<f64>,
}

/// Expands `$RepresentationID$`, `$Number%05d$`, `$Time$`, `$Bandwidth$` and `$$`.
pub fn expand_template(template: &str, vars: &TemplateVars) -> String {
    TEMPLATE
        .replace_all(template, |c: &regex::Captures| {
            let name = &c[1];
            let number = match name {
                "" => return "$".to_string(),
                "RepresentationID" => return vars.representation_id.to_string(),
                "Number" => vars.number,
                "Time" => vars.time,
                _ => Some(vars.bandwidth),
            };
            let Some(value) = number else {
                return c[0].to_string();
            };
            let text = js_num_string(value);
            match c.get(2).and_then(|w| w.as_str().parse::<usize>().ok()) {
                Some(width) => format!("{text:0>width$}"),
                None => text,
            }
        })
        .into_owned()
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn children<'a, 'i>(node: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

fn text_of(node: Node) -> String {
    node.children()
        .filter(|c| c.is_text())
        .filter_map(|c| c.text())
        .collect::<String>()
}

/// An attribute of the representation, else of its adaptation set.
fn attr_of<'a>(rep: Node<'a, '_>, set: Node<'a, '_>, name: &str) -> Option<&'a str> {
    rep.attribute(name).or_else(|| set.attribute(name))
}

fn finite_attr(value: Option<&str>) -> Option<f64> {
    value.filter(|v| !v.is_empty()).and_then(finite_number)
}

fn dimension(value: Option<&str>) -> Option<u32> {
    finite_attr(value)
        .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= f64::from(u32::MAX))
        .map(|n| n as u32)
}

fn parse_frame_rate(value: Option<&str>) -> Option<f64> {
    let value = value.filter(|v| !v.is_empty())?;
    let mut parts = value.split('/').map(js_number);
    let a = parts.next()?;
    let b = parts.next();
    let rate = match b {
        Some(b) if b != 0.0 && !b.is_nan() => a / b,
        _ => a,
    };
    Some(rate).filter(|r| r.is_finite())
}

fn base_url_of(node: Node) -> Option<String> {
    let text = text_of(child(node, "BaseURL")?).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn with_base(base: &str, node: Node) -> Result<String, String> {
    match base_url_of(node) {
        Some(reference) => resolve_url(&reference, base),
        None => Ok(base.to_string()),
    }
}

fn kind_of(content_type: &str, mime_type: &str, codecs: &str) -> RepKind {
    if content_type == "video" || mime_type.starts_with("video/") {
        RepKind::Video
    } else if content_type == "audio" || mime_type.starts_with("audio/") {
        RepKind::Audio
    } else if VIDEO_CODECS.is_match(codecs) {
        RepKind::Video
    } else if AUDIO_CODECS.is_match(codecs) {
        RepKind::Audio
    } else {
        RepKind::Other
    }
}

fn byte_range(text: &str) -> Option<ByteRange> {
    let mut parts = text.split('-');
    let start = js_number(parts.next()?);
    let end = js_number(parts.next()?);
    if start.is_nan() || end.is_nan() || start < 0.0 || end < 0.0 {
        return None;
    }
    Some(ByteRange {
        start: start as u64,
        end: end as u64,
    })
}

/// A `Number(x)` of the manifest as the TS reads it; an absent value is `default`.
fn number_attr(value: Option<&str>, default: f64) -> f64 {
    value.map_or(default, js_number)
}

/// Where a representation's media is; `levels`: itself, its adaptation set and its period, which hand down what they
/// say about segments. None when nothing says it, or TurboDL can't tell how many segments there are.
fn source_of(
    levels: [Node; 3],
    manifest_url: &str,
    base: &str,
    id: &str,
    bandwidth: f64,
    duration: Option<f64>,
) -> Result<Option<DashSource>, String> {
    // the nearest level that describes the segments says how
    let kind = levels.iter().find_map(|level| {
        ["SegmentTemplate", "SegmentList", "SegmentBase"]
            .into_iter()
            .find(|kind| child(*level, kind).is_some())
    });
    let described: Vec<Node> = kind
        .map(|kind| levels.iter().filter_map(|l| child(*l, kind)).collect())
        .unwrap_or_default();
    if kind == Some("SegmentTemplate") {
        // The representation's template overrides the set's, and that the period's, attribute by attribute.
        let tpl = |name: &str| described.iter().find_map(|t| t.attribute(name));
        let timeline = described.iter().find_map(|t| child(*t, "SegmentTimeline"));
        let Some(media) = tpl("media") else {
            return Ok(None);
        };
        let timescale = number_attr(tpl("timescale"), 1.0);
        let start_number = number_attr(tpl("startNumber"), 1.0);
        let mut fragments: Vec<Fragment> = Vec::new();
        let add = |fragments: &mut Vec<Fragment>, n: f64, t: f64| -> Result<(), String> {
            let url = resolve_url(
                &expand_template(
                    media,
                    &TemplateVars {
                        representation_id: id,
                        bandwidth,
                        number: Some(n),
                        time: Some(t),
                    },
                ),
                base,
            )?;
            fragments.push(Fragment::new(url, if n > 0.0 { n as u64 } else { 0 }));
            Ok(())
        };
        let steps: Vec<Node> = timeline
            .map(|t| children(t, "S").collect())
            .unwrap_or_default();
        if !steps.is_empty() {
            let mut t = 0.0;
            let mut n = start_number;
            for (i, s) in steps.iter().enumerate() {
                if let Some(start) = s.attribute("t") {
                    t = js_number(start);
                }
                let d = js_number(s.attribute("d").unwrap_or("NaN"));
                let mut r = number_attr(s.attribute("r"), 0.0);
                if d.is_nan() || d <= 0.0 {
                    return Ok(None);
                }
                if r < 0.0 {
                    // to the next step's start, or the end of the period, in the media's own time
                    let next = steps.get(i + 1).and_then(|s| s.attribute("t"));
                    let end = match (next, duration) {
                        (Some(next), _) => js_number(next),
                        (None, Some(duration)) => {
                            duration * timescale + number_attr(tpl("presentationTimeOffset"), 0.0)
                        }
                        (None, None) => return Ok(None),
                    };
                    r = ((end - t) / d).ceil() - 1.0;
                }
                if fragments.len() as f64 + r > MAX_FRAGMENTS {
                    return Ok(None);
                }
                let mut k = 0.0;
                while k <= r {
                    add(&mut fragments, n, t)?;
                    n += 1.0;
                    t += d;
                    k += 1.0;
                }
            }
        } else {
            let d = js_number(tpl("duration").unwrap_or("NaN"));
            let Some(duration) = duration.filter(|_| d > 0.0) else {
                return Ok(None);
            };
            let count = (duration * timescale / d).ceil();
            if count > MAX_FRAGMENTS {
                return Ok(None);
            }
            let mut i = 0.0;
            while i < count {
                add(&mut fragments, start_number + i, i * d)?;
                i += 1.0;
            }
        }
        let init = tpl("initialization")
            .map(|template| {
                let vars = TemplateVars {
                    representation_id: id,
                    bandwidth,
                    number: None,
                    time: None,
                };
                resolve_url(&expand_template(template, &vars), base)
                    .map(|url| Fragment::new(url, 0))
            })
            .transpose()?;
        return Ok(Some(DashSource::Fragments(FragmentPlan {
            init,
            fragments,
        })));
    }

    if kind == Some("SegmentList")
        && let Some(list) = described.first().copied()
    {
        let mut fragments = Vec::new();
        for (i, s) in children(list, "SegmentURL").enumerate() {
            let url = match s.attribute("media").filter(|m| !m.is_empty()) {
                Some(media) => resolve_url(media, base)?,
                None => base.to_string(),
            };
            let mut fragment = Fragment::new(url, i as u64);
            fragment.range = s
                .attribute("mediaRange")
                .filter(|r| !r.is_empty())
                .and_then(byte_range);
            fragments.push(fragment);
        }
        let mut init = None;
        if let Some(node) = child(list, "Initialization") {
            let source_url = node.attribute("sourceURL").filter(|v| !v.is_empty());
            let range = node.attribute("range").filter(|v| !v.is_empty());
            if source_url.is_some() || range.is_some() {
                let url = match source_url {
                    Some(u) => resolve_url(u, base)?,
                    None => base.to_string(),
                };
                let mut fragment = Fragment::new(url, 0);
                fragment.range = range.and_then(byte_range);
                init = Some(fragment);
            }
        }
        return Ok(Some(DashSource::Fragments(FragmentPlan {
            init,
            fragments,
        })));
    }
    // no address of its own: the manifest, or the folder it is in, is no media
    if base == manifest_url || base.ends_with('/') {
        return Ok(None);
    }
    Ok(Some(DashSource::File {
        url: base.to_string(),
    }))
}

/// Parses an MPD. Text that is not XML gives an empty manifest; the error is an unusable address.
pub fn parse_mpd(xml: &str, url: &str) -> Result<DashManifest, String> {
    // fast-xml-parser tolerates a BOM and whitespace before the declaration; roxmltree does not.
    let xml = xml.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
    let Ok(doc) = Document::parse(xml) else {
        return Ok(DashManifest::default());
    };
    let mpd = doc.root_element();
    if mpd.tag_name().name() != "MPD" {
        return Ok(DashManifest::default());
    }
    let periods: Vec<Node> = children(mpd, "Period").collect();
    let period = periods.first().copied();
    let duration = period
        .and_then(|p| parse_iso_duration(p.attribute("duration")))
        .or_else(|| parse_iso_duration(mpd.attribute("mediaPresentationDuration")));
    let mut period_base = with_base(url, mpd)?;
    if let Some(p) = period {
        period_base = with_base(&period_base, p)?;
    }
    let mut representations = Vec::new();
    let sets = period
        .into_iter()
        .flat_map(|p| children(p, "AdaptationSet").map(move |set| (p, set)));
    for (period, set) in sets {
        let set_base = with_base(&period_base, set)?;
        for rep in children(set, "Representation") {
            let id = rep.attribute("id").unwrap_or("").to_string();
            let bandwidth = number_attr(rep.attribute("bandwidth"), 0.0);
            let mime_type = attr_of(rep, set, "mimeType").unwrap_or("").to_string();
            let codecs = attr_of(rep, set, "codecs").unwrap_or("").to_string();
            let content_type = set
                .attribute("contentType")
                .or_else(|| rep.attribute("contentType"))
                .unwrap_or("");
            let source = source_of(
                [rep, set, period],
                url,
                &with_base(&set_base, rep)?,
                &id,
                bandwidth,
                duration,
            )?;
            representations.push(DashRepresentation {
                kind: kind_of(content_type, &mime_type, &codecs),
                bandwidth,
                width: dimension(attr_of(rep, set, "width")),
                height: dimension(attr_of(rep, set, "height")),
                frame_rate: parse_frame_rate(attr_of(rep, set, "frameRate")),
                protected: child(set, "ContentProtection").is_some()
                    || child(rep, "ContentProtection").is_some(),
                id,
                codecs,
                mime_type,
                source,
            });
        }
    }
    Ok(DashManifest {
        live: mpd.attribute("type") == Some("dynamic"),
        multi_period: periods.len() > 1,
        duration,
        representations,
    })
}

fn is_mp4(r: &DashRepresentation) -> bool {
    r.mime_type.ends_with("/mp4")
}

/// One quality per height (mp4 first, then the highest bandwidth), tallest first, plus audio only
/// when the manifest has audio.
pub fn dash_options(m: &DashManifest) -> Vec<MediaFormatOption> {
    let mut best: Vec<(String, &DashRepresentation)> = Vec::new();
    for r in m
        .representations
        .iter()
        .filter(|r| r.kind == RepKind::Video)
    {
        let group = r
            .height
            .map_or_else(|| format!("id:{}", r.id), |h| format!("h{h}"));
        match best.iter_mut().find(|(g, _)| *g == group) {
            Some((_, current)) => {
                if (is_mp4(r) && !is_mp4(current))
                    || (is_mp4(r) == is_mp4(current) && r.bandwidth > current.bandwidth)
                {
                    *current = r;
                }
            }
            None => best.push((group, r)),
        }
    }
    let mut chosen: Vec<&DashRepresentation> = best.into_iter().map(|(_, r)| r).collect();
    chosen.sort_by(|a, b| {
        b.height.unwrap_or(0).cmp(&a.height.unwrap_or(0)).then(
            b.bandwidth
                .partial_cmp(&a.bandwidth)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    let mut options: Vec<MediaFormatOption> = chosen
        .into_iter()
        .map(|r| MediaFormatOption {
            id: r.id.clone(),
            label: quality_label(r.height, r.frame_rate, r.bandwidth),
            format_selector: r.id.clone(),
            audio_only: false,
            height: r.height,
        })
        .collect();
    if m.representations.iter().any(|r| r.kind == RepKind::Audio) {
        options.push(audio_only());
    }
    options
}

/// The audio to take: AAC first, then mp4, then the highest bandwidth.
pub fn best_audio(m: &DashManifest) -> Option<&DashRepresentation> {
    let rank = |r: &DashRepresentation| (MP4A.is_match(&r.codecs), is_mp4(r));
    let mut audio: Vec<&DashRepresentation> = m
        .representations
        .iter()
        .filter(|r| r.kind == RepKind::Audio)
        .collect();
    audio.sort_by(|a, b| {
        rank(b).cmp(&rank(a)).then(
            b.bandwidth
                .partial_cmp(&a.bandwidth)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    audio.first().copied()
}
