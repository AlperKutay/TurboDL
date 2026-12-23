//! DASH manifest parsing (TS `test/media/dash.test.ts`).

use turbodl_core::engine::fragments::ByteRange;
use turbodl_core::media::dash::{
    DashSource, RepKind, TemplateVars, best_audio, dash_options, expand_template,
    parse_iso_duration, parse_mpd,
};
use turbodl_core::model::MediaFormatOption;

const AKAMAI: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD mediaPresentationDuration="PT634.566S" type="static" xmlns="urn:mpeg:dash:schema:mpd:2011">
 <BaseURL>./</BaseURL>
 <Period>
  <AdaptationSet mimeType="video/mp4" contentType="video">
   <SegmentTemplate duration="120" timescale="30" media="$RepresentationID$/$RepresentationID$_$Number$.m4v" startNumber="1" initialization="$RepresentationID$/$RepresentationID$_0.m4v"/>
   <Representation id="bbb_30fps_1280x720_4000k" codecs="avc1.64001f" bandwidth="4952892" width="1280" height="720" frameRate="30"/>
   <Representation id="bbb_30fps_1920x1080_8000k" codecs="avc1.640028" bandwidth="9914554" width="1920" height="1080" frameRate="30"/>
   <Representation id="bbb_30fps_320x180_200k" codecs="avc1.64000d" bandwidth="254320" width="320" height="180" frameRate="30"/>
   <Representation id="bbb_30fps_320x180_400k" codecs="avc1.64000d" bandwidth="507246" width="320" height="180" frameRate="30"/>
  </AdaptationSet>
  <AdaptationSet mimeType="audio/mp4" contentType="audio">
   <SegmentTemplate duration="192512" timescale="48000" media="$RepresentationID$/$RepresentationID$_$Number$.m4a" startNumber="1" initialization="$RepresentationID$/$RepresentationID$_0.m4a"/>
   <Representation id="bbb_a64k" codecs="mp4a.40.5" bandwidth="67071" audioSamplingRate="48000"/>
  </AdaptationSet>
 </Period>
</MPD>"#;
const URL_AKAMAI: &str = "https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps.mpd";

fn fragments_of(source: &Option<DashSource>) -> &turbodl_core::engine::fragments::FragmentPlan {
    match source {
        Some(DashSource::Fragments(plan)) => plan,
        other => panic!("expected fragments, got {other:?}"),
    }
}

#[test]
fn reads_iso_durations() {
    assert!((parse_iso_duration(Some("PT634.566S")).unwrap() - 634.566).abs() < 1e-9);
    assert_eq!(parse_iso_duration(Some("PT1H2M3S")), Some(3723.0));
    assert_eq!(parse_iso_duration(Some("P1DT1S")), Some(86401.0));
    assert_eq!(parse_iso_duration(Some("bad")), None);
    assert_eq!(parse_iso_duration(Some("P")), None);
    assert_eq!(parse_iso_duration(Some("PT")), None);
    assert_eq!(parse_iso_duration(None), None);
}

#[test]
fn expands_template_identifiers_widths_and_dollar_dollar() {
    let vars = TemplateVars {
        representation_id: "v1",
        bandwidth: 800.0,
        number: Some(7.0),
        time: Some(9000.0),
    };
    assert_eq!(
        expand_template(
            "$RepresentationID$/s_$Number%05d$_$Time$_$Bandwidth$$$.m4s",
            &vars
        ),
        "v1/s_00007_9000_800$.m4s"
    );
    let no_number = TemplateVars {
        number: None,
        ..vars
    };
    assert_eq!(expand_template("$Number$/x", &no_number), "$Number$/x");
}

#[test]
fn builds_numbered_fragments_from_a_segment_template_with_duration() {
    let m = parse_mpd(AKAMAI, URL_AKAMAI).unwrap();
    assert!(!m.live);
    assert!(!m.multi_period);
    let hd = m
        .representations
        .iter()
        .find(|r| r.id == "bbb_30fps_1920x1080_8000k")
        .unwrap();
    assert_eq!(hd.kind, RepKind::Video);
    assert_eq!(hd.height, Some(1080));
    assert_eq!(hd.width, Some(1920));
    assert_eq!(hd.frame_rate, Some(30.0));
    assert_eq!(hd.mime_type, "video/mp4");
    assert!(!hd.protected);
    let plan = fragments_of(&hd.source);
    assert_eq!(plan.fragments.len(), 159);
    assert_eq!(
        plan.init.as_ref().unwrap().url,
        "https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps_1920x1080_8000k/bbb_30fps_1920x1080_8000k_0.m4v"
    );
    assert_eq!(
        plan.fragments[0].url,
        "https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps_1920x1080_8000k/bbb_30fps_1920x1080_8000k_1.m4v"
    );
    assert!(plan.fragments[158].url.ends_with("_159.m4v"));
    let audio = best_audio(&m).unwrap();
    assert_eq!(audio.id, "bbb_a64k");
    assert_eq!(fragments_of(&audio.source).fragments.len(), 159);
}

#[test]
fn offers_one_quality_per_height_plus_audio_only() {
    let opt = |id: &str, label: &str, height: u32| MediaFormatOption {
        id: id.into(),
        label: label.into(),
        format_selector: id.into(),
        audio_only: false,
        height: Some(height),
    };
    assert_eq!(
        dash_options(&parse_mpd(AKAMAI, URL_AKAMAI).unwrap()),
        [
            opt("bbb_30fps_1920x1080_8000k", "1080p · 9.9 Mbps", 1080),
            opt("bbb_30fps_1280x720_4000k", "720p · 5.0 Mbps", 720),
            opt("bbb_30fps_320x180_400k", "180p · 0.5 Mbps", 180),
            MediaFormatOption {
                id: "audio".into(),
                label: "Audio only (MP3)".into(),
                format_selector: "audio".into(),
                audio_only: true,
                height: None
            },
        ]
    );
}

#[test]
fn follows_a_segment_timeline_with_time_and_a_repeat_to_the_end_of_the_period() {
    let xml = r#"<MPD type="static" mediaPresentationDuration="PT10S"><Period><AdaptationSet contentType="video" mimeType="video/mp4">
      <SegmentTemplate timescale="1000" media="v/$Time$.m4s" initialization="v/init.mp4">
        <SegmentTimeline><S t="0" d="4000"/><S d="3000" r="-1"/></SegmentTimeline>
      </SegmentTemplate>
      <Representation id="v" bandwidth="1000" height="360"/></AdaptationSet></Period></MPD>"#;
    let m = parse_mpd(xml, "https://cdn.example/a/manifest.mpd").unwrap();
    let names: Vec<&str> = fragments_of(&m.representations[0].source)
        .fragments
        .iter()
        .map(|f| f.url.rsplit('/').next().unwrap())
        .collect();
    assert_eq!(names, ["0.m4s", "4000.m4s", "7000.m4s"]);
}

#[test]
fn reads_a_segment_list_with_media_ranges() {
    let xml = r#"<MPD type="static" mediaPresentationDuration="PT8S"><Period><AdaptationSet mimeType="audio/mp4">
      <Representation id="a" bandwidth="128000" codecs="mp4a.40.2"><BaseURL>audio.mp4</BaseURL>
        <SegmentList><Initialization range="0-799"/><SegmentURL mediaRange="800-1999"/><SegmentURL mediaRange="2000-2999"/></SegmentList>
      </Representation></AdaptationSet></Period></MPD>"#;
    let m = parse_mpd(xml, "https://cdn.example/m/x.mpd").unwrap();
    let rep = &m.representations[0];
    assert_eq!(rep.kind, RepKind::Audio);
    let plan = fragments_of(&rep.source);
    let init = plan.init.as_ref().unwrap();
    assert_eq!(init.url, "https://cdn.example/m/audio.mp4");
    assert_eq!(init.range, Some(ByteRange { start: 0, end: 799 }));
    assert_eq!(init.sequence, 0);
    let ranges: Vec<_> = plan.fragments.iter().map(|f| f.range).collect();
    assert_eq!(
        ranges,
        [
            Some(ByteRange {
                start: 800,
                end: 1999
            }),
            Some(ByteRange {
                start: 2000,
                end: 2999
            })
        ]
    );
}

#[test]
fn treats_segment_base_or_a_bare_base_url_as_one_file_through_the_base_url_chain() {
    let xml = r#"<MPD type="static" mediaPresentationDuration="PT8S"><BaseURL>https://media.example/root/</BaseURL><Period><BaseURL>p1/</BaseURL>
      <AdaptationSet mimeType="video/webm"><BaseURL>set/</BaseURL>
        <Representation id="w" bandwidth="500000" height="480" codecs="vp9"><BaseURL>video.webm</BaseURL><SegmentBase indexRange="0-100"/></Representation>
      </AdaptationSet></Period></MPD>"#;
    let m = parse_mpd(xml, "https://cdn.example/x.mpd").unwrap();
    assert_eq!(
        m.representations[0].source,
        Some(DashSource::File {
            url: "https://media.example/root/p1/set/video.webm".into()
        })
    );
}

#[test]
fn flags_drm_live_and_multi_period_manifests() {
    let drm = r#"<MPD type="static" mediaPresentationDuration="PT8S"><Period><AdaptationSet mimeType="video/mp4"><ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011"/><Representation id="v" bandwidth="1"/></AdaptationSet></Period></MPD>"#;
    assert!(
        parse_mpd(drm, "https://x.example/a.mpd")
            .unwrap()
            .representations[0]
            .protected
    );
    assert!(
        parse_mpd(
            r#"<MPD type="dynamic"><Period/></MPD>"#,
            "https://x.example/a.mpd"
        )
        .unwrap()
        .live
    );
    assert!(
        parse_mpd(
            r#"<MPD type="static"><Period duration="PT1S"/><Period duration="PT1S"/></MPD>"#,
            "https://x.example/a.mpd"
        )
        .unwrap()
        .multi_period
    );
}

#[test]
fn gives_no_source_when_the_length_of_a_numbered_template_is_unknown() {
    let xml = r#"<MPD type="static"><Period><AdaptationSet mimeType="video/mp4"><SegmentTemplate duration="4" media="$Number$.m4s"/><Representation id="v" bandwidth="1"/></AdaptationSet></Period></MPD>"#;
    assert_eq!(
        parse_mpd(xml, "https://x.example/a.mpd")
            .unwrap()
            .representations[0]
            .source,
        None
    );
}

#[test]
fn text_that_is_not_xml_gives_an_empty_manifest() {
    let m = parse_mpd("not xml at all", "https://x.example/a.mpd").unwrap();
    assert!(m.representations.is_empty());
    assert!(!m.live);
}

#[test]
fn a_leading_newline_or_bom_before_the_declaration_is_tolerated() {
    for prefix in ["\n\n  ", "\u{feff}", "\u{feff}\r\n"] {
        let xml = format!("{prefix}{AKAMAI}");
        let m = parse_mpd(&xml, URL_AKAMAI).unwrap();
        assert_eq!(m.representations.len(), 5, "{prefix:?}");
    }
}

#[test]
fn a_dtd_with_an_external_entity_is_refused() {
    let xml = r#"<?xml version="1.0"?><!DOCTYPE MPD [<!ENTITY x SYSTEM "file:///etc/passwd">]><MPD type="static"><Period><AdaptationSet mimeType="video/mp4"><Representation id="&x;" bandwidth="1"/></AdaptationSet></Period></MPD>"#;
    let m = parse_mpd(xml, "https://x.example/a.mpd").unwrap();
    assert!(m.representations.is_empty());
}

fn names_of(source: &Option<DashSource>) -> Vec<&str> {
    fragments_of(source)
        .fragments
        .iter()
        .map(|f| f.url.rsplit('/').next().unwrap())
        .collect()
}

#[test]
fn inherits_a_segment_template_from_the_period() {
    let xml = r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
      <SegmentTemplate duration="2" media="$RepresentationID$_$Number$.m4s" initialization="$RepresentationID$.mp4"/>
      <AdaptationSet mimeType="video/mp4"><SegmentTemplate startNumber="5"/><Representation id="v" bandwidth="1"/></AdaptationSet></Period></MPD>"#;
    let m = parse_mpd(xml, "https://cdn.example/a/x.mpd").unwrap();
    let source = &m.representations[0].source;
    assert_eq!(names_of(source), ["v_5.m4s", "v_6.m4s"]);
    assert_eq!(
        fragments_of(source).init.as_ref().unwrap().url,
        "https://cdn.example/a/v.mp4"
    );
}

#[test]
fn inherits_a_segment_list_from_the_period() {
    let xml = r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
      <SegmentList><Initialization sourceURL="i.mp4"/><SegmentURL media="1.m4s"/><SegmentURL media="2.m4s"/></SegmentList>
      <AdaptationSet mimeType="video/mp4"><Representation id="v" bandwidth="1"/></AdaptationSet></Period></MPD>"#;
    let m = parse_mpd(xml, "https://cdn.example/a/x.mpd").unwrap();
    assert_eq!(names_of(&m.representations[0].source), ["1.m4s", "2.m4s"]);
}

#[test]
fn a_representations_own_segment_base_wins_over_the_periods_template() {
    let xml = r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
      <SegmentTemplate duration="2" media="$Number$.m4s"/>
      <AdaptationSet mimeType="video/mp4"><Representation id="v" bandwidth="1"><BaseURL>v.mp4</BaseURL><SegmentBase indexRange="0-9"/></Representation></AdaptationSet></Period></MPD>"#;
    let m = parse_mpd(xml, "https://cdn.example/a/x.mpd").unwrap();
    assert_eq!(
        m.representations[0].source,
        Some(DashSource::File {
            url: "https://cdn.example/a/v.mp4".into()
        })
    );
}

/// Neither segments nor a file's address: the manifest itself (or its folder) is no media.
#[test]
fn gives_no_source_when_nothing_describes_the_media() {
    for base in ["", "<BaseURL>./</BaseURL>"] {
        let xml = format!(
            r#"<MPD type="static" mediaPresentationDuration="PT4S">{base}<Period><AdaptationSet mimeType="video/mp4"><Representation id="v" bandwidth="1"/></AdaptationSet></Period></MPD>"#
        );
        let m = parse_mpd(&xml, "https://cdn.example/a/x.mpd").unwrap();
        assert_eq!(m.representations[0].source, None, "{base}");
    }
}

fn timeline(duration: &str, attributes: &str, steps: &str) -> usize {
    let xml = format!(
        r#"<MPD type="static" mediaPresentationDuration="{duration}"><Period><AdaptationSet mimeType="video/mp4">
      <SegmentTemplate timescale="1" media="$Time$.m4s" {attributes}><SegmentTimeline>{steps}</SegmentTimeline></SegmentTemplate>
      <Representation id="v" bandwidth="1"/></AdaptationSet></Period></MPD>"#
    );
    let m = parse_mpd(&xml, "https://cdn.example/a/x.mpd").unwrap();
    fragments_of(&m.representations[0].source).fragments.len()
}

#[test]
fn an_open_repeat_ends_where_the_next_step_starts() {
    // 0-100 by 2 (50), then 100-200 by 4 (25)
    let steps = r#"<S t="0" d="2" r="-1"/><S t="100" d="4" r="-1"/>"#;
    assert_eq!(timeline("PT200S", "", steps), 75);
}

#[test]
fn an_open_repeat_ends_with_the_period_in_the_medias_own_time() {
    // the period starts at 100 in the media: 100-200 by 2
    let steps = r#"<S t="100" d="2" r="-1"/>"#;
    assert_eq!(
        timeline("PT100S", r#"presentationTimeOffset="100""#, steps),
        50
    );
}
