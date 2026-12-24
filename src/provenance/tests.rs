use super::*;

#[test]
fn tag_values_are_escaped_and_empty_ones_left_out() {
    let tags = Tags {
        encoder: "avet dev, libopus".into(),
        settings: String::new(),
        quality: None,
        source: "E-AC-3 5.1 / <Film> & \"Co\"\u{1}.mkv".into(),
    };
    let xml = tags.xml();
    assert!(xml.contains("<Name>ENCODER</Name><String>avet dev, libopus</String>"));
    assert!(
        xml.contains("&lt;Film&gt; &amp; &quot;Co&quot;?.mkv"),
        "{xml}"
    );
    assert!(!xml.contains("ENCODER_SETTINGS") && !xml.contains("QUALITY"));
}

#[test]
fn the_video_source_reads_like_a_media_player_would_name_it() {
    let source = VideoSource {
        codec: "hevc",
        profile: Some("Main"),
        bit_depth: 8,
        width: 1920,
        height: 804,
        fps: (24000, 1001),
        hdr_type: "SDR",
        primaries: Some(1),
        bit_rate: Some(1_254_000),
        file_name: "Film.mkv",
    };
    assert_eq!(
        video_source(&source),
        "HEVC Main 8 bit, 1920x804, 23.976 fps, SDR BT.709, 1254 kb/s / Film.mkv"
    );
    let hdr = VideoSource {
        profile: Some("Main 10"),
        bit_depth: 10,
        fps: (25, 1),
        hdr_type: "HDR10",
        primaries: Some(9),
        bit_rate: None,
        ..source
    };
    assert_eq!(
        video_source(&hdr),
        "HEVC Main 10, 1920x804, 25 fps, HDR10 BT.2020 / Film.mkv"
    );
    let untagged = VideoSource {
        codec: "mpeg2video",
        profile: None,
        primaries: None,
        fps: (30000, 1001),
        ..source
    };
    assert_eq!(
        video_source(&untagged),
        "MPEG-2 8 bit, 1920x804, 29.97 fps, SDR, 1254 kb/s / Film.mkv"
    );
}

#[test]
fn the_settings_name_what_avet_decided_after_the_encoder_args() {
    let args: Vec<String> = [
        "--crf", "30", "--preset", "3", "--keyint", "120", "--tune", "0",
    ]
    .map(str::to_string)
    .to_vec();
    let crfs = [27.0, 31.0, 35.0];
    let settings = VideoSettings {
        args: &args,
        auto_keyint: true,
        input_depth: 10,
        crop: None,
        scale: None,
        film_grain: false,
        deinterlace: None,
        crfs: Some(&crfs),
    };
    assert_eq!(
        video_settings(&settings),
        "preset=3 / tune=0 / input-depth=10 / keyint=5s / crop=none / scale=none / crf=27-35"
    );
    let fixed = VideoSettings {
        auto_keyint: false,
        input_depth: 8,
        crop: Some((1920, 800, 0, 140)),
        scale: Some((1280, 534)),
        film_grain: true,
        deinterlace: Some("tff"),
        crfs: None,
        ..settings
    };
    assert_eq!(
        video_settings(&fixed),
        "crf=30 / preset=3 / keyint=120 / tune=0 / input-depth=8 / crop=1920x800+0+140 / scale=1280x534 / film-grain=measured / deinterlace=tff"
    );
}

#[test]
fn quality_gives_the_target_and_what_the_chunks_reached() {
    let tq = TargetQualityConfig {
        jod: 9.6,
        tolerance: 0.1,
        probe_preset: 8,
        ..Default::default()
    };
    let crfs: Vec<f64> = (27..=35).map(f64::from).collect();
    assert_eq!(
        quality(&tq, &crfs, &[9.71, 9.52, 9.6], 214),
        "target 9.6 JOD +0.1 (CVVDP, probe preset 8) / reached 9.52-9.71 JOD / 214 chunks / CRF median 31"
    );
    let cambi = TargetQualityConfig {
        max_cambi: Some(5.0),
        ..tq
    };
    assert_eq!(
        quality(&cambi, &[30.0], &[], 1),
        "target 9.6 JOD +0.1 (CVVDP, probe preset 8) / 1 chunk / CRF median 30 / max CAMBI 5"
    );
}

#[test]
fn an_audio_encoder_is_named_by_the_library_ffmpeg_loads() {
    let named = |codec: &str, prefix: &str| {
        let name = audio_encoder(codec);
        assert!(name.starts_with(prefix), "{codec}: {name}");
    };
    named("libopus", "libopus 1.");
    named("libmp3lame", "LAME ");
    named("libvorbis", "libVorbis 1.");
    named("flac", "FFmpeg ");
    assert!(audio_encoder("flac").ends_with(" flac"));
    assert_eq!(audio_encoder("libfdk_aac"), "libfdk_aac");
}

#[test]
fn rates_drop_trailing_zeros() {
    assert_eq!(kbps(448_000), "448 kb/s");
    assert_eq!(kbps(95_600), "96 kb/s");
    assert_eq!(khz(48_000), "48 kHz");
    assert_eq!(khz(44_100), "44.1 kHz");
    assert_eq!(khz(22_050), "22.05 kHz");
}
