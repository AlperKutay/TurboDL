//! HLS playlist parsing (TS `test/media/hls.test.ts`).

use turbodl_core::engine::fragments::{ByteRange, Fragment, FragmentKey};
use turbodl_core::media::hls::{
    HlsMaster, HlsPlaylist, audio_for, best_variant, hls_options, lowest_variant, parse_attributes,
    parse_hls, pick_variant, variant_key,
};
use turbodl_core::media::quality::quality_label;

const MASTER: &str = r#"#EXTM3U
#EXT-X-VERSION:6
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud1",NAME="English",DEFAULT=YES,URI="a1/prog_index.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud2",NAME="English",DEFAULT=YES,URI="a2/prog_index.m3u8"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="sub1",NAME="English",URI="s1/index.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=2177116,CODECS="avc1.640020,mp4a.40.2",RESOLUTION=960x540,FRAME-RATE=60.000,AUDIO="aud1"
v5/prog_index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=8001098,CODECS="avc1.64002a,mp4a.40.2",RESOLUTION=1920x1080,FRAME-RATE=60.000,AUDIO="aud1"
v9/prog_index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=6312875,CODECS="avc1.64002a,mp4a.40.2",RESOLUTION=1920x1080,FRAME-RATE=60.000,AUDIO="aud1"
v8/prog_index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=8223601,CODECS="avc1.64002a,ac-3",RESOLUTION=1920x1080,FRAME-RATE=60.000,AUDIO="aud2"
v9/prog_index.m3u8
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=100000,URI="iframe.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=541052,CODECS="avc1.640015,mp4a.40.2",RESOLUTION=480x270,FRAME-RATE=30.000,AUDIO="aud1"
v2/prog_index.m3u8
"#;
const BASE: &str = "https://cdn.example/hls/master.m3u8?token=1";

fn master() -> HlsMaster {
    match parse_hls(MASTER, BASE).unwrap() {
        HlsPlaylist::Master(m) => m,
        HlsPlaylist::Media(_) => panic!("expected master"),
    }
}

fn media(text: &str, url: &str) -> turbodl_core::media::hls::HlsMedia {
    match parse_hls(text, url).unwrap() {
        HlsPlaylist::Media(m) => m,
        HlsPlaylist::Master(_) => panic!("expected media"),
    }
}

#[test]
fn parse_attributes_keeps_commas_inside_quotes() {
    let a = parse_attributes(r#"BANDWIDTH=1,CODECS="avc1.6,mp4a.40.2",RESOLUTION=1x2"#);
    assert_eq!(a.len(), 3);
    assert_eq!(a["BANDWIDTH"], "1");
    assert_eq!(a["CODECS"], "avc1.6,mp4a.40.2");
    assert_eq!(a["RESOLUTION"], "1x2");
}

#[test]
fn master_reads_variants_and_audio_renditions_with_absolute_urls() {
    let m = master();
    assert_eq!(m.variants.len(), 5);
    let v = &m.variants[1];
    assert_eq!(v.url, "https://cdn.example/hls/v9/prog_index.m3u8");
    assert_eq!(v.bandwidth, 8001098.0);
    assert_eq!(v.width, Some(1920));
    assert_eq!(v.height, Some(1080));
    assert_eq!(v.frame_rate, Some(60.0));
    assert_eq!(v.codecs, "avc1.64002a,mp4a.40.2");
    assert_eq!(v.audio_group.as_deref(), Some("aud1"));
    assert_eq!(m.audio.len(), 2);
    assert_eq!(m.audio[0].group_id, "aud1");
    assert_eq!(m.audio[0].name, "English");
    assert_eq!(
        m.audio[0].url.as_deref(),
        Some("https://cdn.example/hls/a1/prog_index.m3u8")
    );
    assert!(m.audio[0].is_default);
    assert_eq!(m.audio[1].group_id, "aud2");
    assert_eq!(
        m.audio[1].url.as_deref(),
        Some("https://cdn.example/hls/a2/prog_index.m3u8")
    );
}

#[test]
fn options_prefer_aac_and_keep_one_entry_per_height() {
    let options = hls_options(&master());
    let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "1080p60 · 8.0 Mbps",
            "540p60 · 2.2 Mbps",
            "270p · 0.5 Mbps",
            "Audio only (MP3)"
        ]
    );
    let first = &options[0];
    assert_eq!(first.id, "1920x1080@8001098");
    assert_eq!(first.format_selector, "1920x1080@8001098");
    assert!(!first.audio_only);
    assert_eq!(first.height, Some(1080));
    assert_eq!(options[3].id, "audio");
    assert!(options[3].audio_only);
}

#[test]
fn finds_a_variant_by_key_or_the_closest_one_of_the_same_height() {
    let m = master();
    assert!(
        pick_variant(&m, "1920x1080@6312875")
            .unwrap()
            .url
            .contains("v8/")
    );
    assert!(
        pick_variant(&m, "1920x1080@6400000")
            .unwrap()
            .url
            .contains("v8/")
    );
    assert!(pick_variant(&m, "1280x720@3000000").is_none());
    assert_eq!(variant_key(&m.variants[0]), "960x540@2177116");
    assert!(best_variant(&m).unwrap().url.contains("v9/"));
    assert!(best_variant(&m).unwrap().codecs.contains("mp4a"));
    assert!(lowest_variant(&m).unwrap().url.contains("v2/"));
}

#[test]
fn finds_the_separate_audio_of_a_variant() {
    let m = master();
    assert_eq!(
        audio_for(&m, &m.variants[1]).unwrap().url.as_deref(),
        Some("https://cdn.example/hls/a1/prog_index.m3u8")
    );
    let mut no_group = m.variants[1].clone();
    no_group.audio_group = None;
    assert!(audio_for(&m, &no_group).is_none());
}

#[test]
fn labels_variants_without_a_resolution_by_bandwidth() {
    let pl = parse_hls(
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2100000\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=900000\nlower.m3u8\n",
        BASE,
    )
    .unwrap();
    let HlsPlaylist::Master(m) = pl else {
        panic!("expected master")
    };
    let labels: Vec<String> = hls_options(&m).into_iter().map(|o| o.label).collect();
    assert_eq!(labels, ["2.1 Mbps", "0.9 Mbps", "Audio only (MP3)"]);
    assert_eq!(
        quality_label(Some(720), Some(25.0), 3_000_000.0),
        "720p · 3.0 Mbps"
    );
}

#[test]
fn media_reads_fragments_byte_ranges_the_init_map_and_the_end_tag() {
    let m = media(
        "#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:1
#EXT-X-MAP:URI=\"main.mp4\",BYTERANGE=\"719@0\"
#EXTINF:6.0,
#EXT-X-BYTERANGE:1508000@719
main.mp4
#EXTINF:6.0,
#EXT-X-BYTERANGE:1510244
main.mp4
#EXTINF:3.5,
other.mp4
#EXT-X-ENDLIST
",
        "https://cdn.example/v5/prog_index.m3u8",
    );
    assert!(!m.live);
    assert!(!m.drm);
    assert!(m.fmp4);
    assert_eq!(m.duration, 15.5);
    assert_eq!(
        m.plan.init,
        Some(Fragment {
            url: "https://cdn.example/v5/main.mp4".into(),
            range: Some(ByteRange { start: 0, end: 718 }),
            key: None,
            sequence: 0
        })
    );
    let frag = |url: &str, range: Option<(u64, u64)>, sequence| Fragment {
        url: url.into(),
        range: range.map(|(start, end)| ByteRange { start, end }),
        key: None,
        sequence,
    };
    assert_eq!(
        m.plan.fragments,
        [
            frag("https://cdn.example/v5/main.mp4", Some((719, 1508718)), 1),
            frag(
                "https://cdn.example/v5/main.mp4",
                Some((1508719, 3018962)),
                2
            ),
            frag("https://cdn.example/v5/other.mp4", None, 3),
        ]
    );
}

#[test]
fn reads_aes_128_keys_with_and_without_an_iv_and_clear_segments_after_none() {
    let m = media(
        "#EXTM3U
#EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example/k1\",IV=0x000102030405060708090a0b0c0d0e0f
#EXTINF:4,
s0.ts
#EXT-X-KEY:METHOD=AES-128,URI=\"k2\"
#EXTINF:4,
s1.ts
#EXT-X-KEY:METHOD=NONE
#EXTINF:4,
s2.ts
",
        "https://cdn.example/x/index.m3u8",
    );
    let [a, b, c] = &m.plan.fragments[..] else {
        panic!("three fragments")
    };
    let iv: [u8; 16] = std::array::from_fn(|i| i as u8);
    assert_eq!(
        a.key,
        Some(FragmentKey {
            url: "https://keys.example/k1".into(),
            iv: Some(iv)
        })
    );
    assert_eq!(
        b.key,
        Some(FragmentKey {
            url: "https://cdn.example/x/k2".into(),
            iv: None
        })
    );
    assert_eq!(b.sequence, 1);
    assert_eq!(c.key, None);
    assert!(m.live);
    assert!(!m.fmp4);
}

#[test]
fn short_ivs_are_zero_padded_and_bad_ones_ignored() {
    let m = media(
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x1f\n#EXTINF:4,\na.ts\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0xzz\n#EXTINF:4,\nb.ts\n",
        "https://cdn.example/x/index.m3u8",
    );
    let mut padded = [0u8; 16];
    padded[15] = 0x1f;
    assert_eq!(m.plan.fragments[0].key.as_ref().unwrap().iv, Some(padded));
    assert_eq!(m.plan.fragments[1].key.as_ref().unwrap().iv, None);
}

#[test]
fn flags_sample_aes_and_vendor_key_formats_as_drm() {
    for key in [
        r#"METHOD=SAMPLE-AES,URI="skd://x""#,
        r#"METHOD=AES-128,URI="k",KEYFORMAT="com.apple.streamingkeydelivery""#,
    ] {
        let m = media(
            &format!("#EXTM3U\n#EXT-X-KEY:{key}\n#EXTINF:4,\ns.ts\n#EXT-X-ENDLIST\n"),
            BASE,
        );
        assert!(m.drm, "{key}");
    }
}

#[test]
fn a_changed_init_map_goes_in_front_of_the_next_segment() {
    let m = media(
        "#EXTM3U\n#EXT-X-MAP:URI=\"i1.mp4\"\n#EXTINF:4,\na.m4s\n#EXT-X-MAP:URI=\"i2.mp4\"\n#EXTINF:4,\nb.m4s\n#EXT-X-ENDLIST\n",
        BASE,
    );
    assert_eq!(
        m.plan.init.as_ref().unwrap().url,
        "https://cdn.example/hls/i1.mp4"
    );
    let names: Vec<&str> = m
        .plan
        .fragments
        .iter()
        .map(|f| f.url.rsplit('/').next().unwrap())
        .collect();
    assert_eq!(names, ["a.m4s", "i2.mp4", "b.m4s"]);
}

#[test]
fn an_invalid_base_url_is_an_error() {
    assert!(parse_hls("#EXTM3U\n#EXTINF:4,\na.ts\n", "not a url").is_err());
}

#[test]
fn a_non_ascii_iv_is_ignored_instead_of_panicking() {
    let m = media(
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=a\u{e9}\n#EXTINF:4,\na.ts\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=\u{e9}\u{e9}\u{e9}\n#EXTINF:4,\nb.ts\n",
        "https://cdn.example/x/index.m3u8",
    );
    assert_eq!(m.plan.fragments[0].key.as_ref().unwrap().iv, None);
    assert_eq!(m.plan.fragments[1].key.as_ref().unwrap().iv, None);
}

#[test]
fn an_unparsable_or_empty_byte_range_gives_no_range() {
    let m = media(
        "#EXTM3U\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"abc@0\"\n#EXT-X-BYTERANGE:\n#EXTINF:4,\na.ts\n#EXT-X-BYTERANGE:x\n#EXTINF:4,\nb.ts\n",
        "https://cdn.example/x/index.m3u8",
    );
    assert_eq!(m.plan.init.as_ref().unwrap().range, None);
    assert!(m.plan.fragments.iter().all(|f| f.range.is_none()));
}

#[test]
fn huge_byte_ranges_do_not_overflow() {
    let m = media(
        "#EXTM3U\n#EXT-X-BYTERANGE:18446744073709551615@18446744073709551615\n#EXTINF:4,\na.ts\n",
        "https://cdn.example/x/index.m3u8",
    );
    assert!(m.plan.fragments[0].range.is_some());
}

#[test]
fn an_init_map_after_a_key_is_encrypted_with_it() {
    let m = media(
        "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-MAP:URI=\"clear.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x01\n#EXT-X-MAP:URI=\"i.mp4\"\n#EXTINF:4,\na.m4s\n#EXT-X-KEY:METHOD=AES-128,URI=\"k2\"\n#EXT-X-MAP:URI=\"i2.mp4\"\n#EXTINF:4,\nb.m4s\n#EXT-X-ENDLIST\n",
        BASE,
    );
    assert_eq!(m.plan.init.as_ref().unwrap().key, None);
    let [i, a, i2, b] = &m.plan.fragments[..] else {
        panic!("four fragments: {:?}", m.plan.fragments)
    };
    assert!(i.key.is_some());
    assert_eq!(i.key, a.key);
    // without an IV of its own the key's is the media sequence number
    assert!(i2.key.is_some());
    assert_eq!((&i2.key, i2.sequence), (&b.key, 8));
}
