use super::*;

fn cfg_with_bit_depth(d: Option<u8>) -> Config {
    Config {
        encoder: Some(Encoder::SvtAv1),
        avet: AvetConfig {
            bit_depth: d,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn bit_depth_8_and_10_are_valid() {
    cfg_with_bit_depth(Some(8)).validate().unwrap();
    cfg_with_bit_depth(Some(10)).validate().unwrap();
    cfg_with_bit_depth(None).validate().unwrap();
}

#[test]
fn svt_av1_essential_gets_10_bit_and_refuses_8() {
    let essential = |d| Config {
        encoder: Some(Encoder::SvtAv1Essential),
        ..cfg_with_bit_depth(d)
    };
    assert_eq!(essential(None).target_bit_depth(), Some(10));
    assert_eq!(essential(Some(10)).target_bit_depth(), Some(10));
    let err = essential(Some(8)).validate().unwrap_err().to_string();
    assert!(err.contains("svt-av1-essential"), "{err}");
    assert_eq!(cfg_with_bit_depth(None).target_bit_depth(), None);
    assert_eq!(cfg_with_bit_depth(Some(8)).target_bit_depth(), Some(8));
}

#[test]
fn bit_depth_other_values_rejected() {
    for d in [0u8, 9, 12, 16] {
        let err = cfg_with_bit_depth(Some(d)).validate().unwrap_err();
        assert!(
            err.to_string().contains("bit_depth"),
            "expected bit_depth error for {d}, got: {err}"
        );
    }
}

fn audio(toml_str: &str) -> AudioConfig {
    toml::from_str(toml_str).expect("parse audio config")
}

#[test]
fn video_mode_defaults_to_encode() {
    let c: Config = toml::from_str(r#"encoder = "svt-av1""#).unwrap();
    assert_eq!(c.avet.video, VideoMode::Encode);
    let c: Config = toml::from_str("encoder = \"svt-av1\"\n[avet]\nvideo = \"copy\"").unwrap();
    assert_eq!(c.avet.video, VideoMode::Copy);
}

#[test]
fn bitrate_parses_single_and_per_layout() {
    let a = audio(r#"bitrate = "192k""#);
    assert!(matches!(a.bitrate, Some(Bitrate::Single(ref s)) if s == "192k"));

    let a = audio(r#"bitrate = { stereo = "192k", "5.1" = "320k" }"#);
    assert!(matches!(a.bitrate, Some(Bitrate::PerLayout(_))));
}

#[test]
fn layout_name_maps_channel_counts() {
    assert_eq!(layout_name(1), "mono");
    assert_eq!(layout_name(2), "stereo");
    assert_eq!(layout_name(6), "5.1");
    assert_eq!(layout_name(8), "7.1");
    assert_eq!(layout_name(16), "7.1");
}

#[test]
fn bitrate_follows_the_layout_that_is_written_not_the_source() {
    let b = Bitrate::PerLayout(HashMap::from([
        ("3.0".into(), "128k".into()),
        ("5.1".into(), "320k".into()),
    ]));
    assert_eq!(b.resolve(Some(3)), Some("128k"));
    assert_eq!(b.resolve_layout("5.1"), Some("320k"));
    assert_eq!(b.resolve_layout("6.1"), None);
}

#[test]
fn bitrate_resolve_by_channels_with_default() {
    let b = Bitrate::PerLayout(HashMap::from([
        ("stereo".into(), "192k".into()),
        ("5.1".into(), "320k".into()),
        ("default".into(), "256k".into()),
    ]));
    assert_eq!(b.resolve(Some(2)), Some("192k"));
    assert_eq!(b.resolve(Some(6)), Some("320k"));
    assert_eq!(b.resolve(Some(8)), Some("256k")); // falls back to default
    assert_eq!(b.resolve(None), Some("256k"));

    let single = Bitrate::Single("128k".into());
    assert_eq!(single.resolve(Some(6)), Some("128k"));
}

#[test]
fn output_lossless_classification() {
    assert!(output_is_lossless("truehd"));
    assert!(output_is_lossless("flac"));
    assert!(output_is_lossless("pcm_s24le"));
    assert!(!output_is_lossless("libopus"));
    assert!(!output_is_lossless("aac"));
}

#[test]
fn flac_encode_needs_no_bitrate_but_opus_does() {
    validate_audio("audio", AudioMode::Encode, Some("flac"), None).unwrap();
    assert!(validate_audio("audio", AudioMode::Encode, Some("libopus"), None).is_err());
    assert!(validate_audio("audio", AudioMode::Encode, None, None).is_err());
}

#[test]
fn resolve_precedence_and_inheritance() {
    let cfg = audio(
        r#"
            mode    = "encode"
            codec   = "libopus"
            bitrate = "192k"
            [lossless]
            codec   = "flac"
            [codec_rules]
            opus = { mode = "copy" }
            "#,
    );
    assert_eq!(cfg.resolve("opus", "Opus", false).mode, AudioMode::Copy);
    // lossless override keeps inherited mode + bitrate
    let r = cfg.resolve("truehd", "Dolby TrueHD", true);
    assert_eq!(r.mode, AudioMode::Encode);
    assert_eq!(r.codec, Some("flac"));
    let r = cfg.resolve("eac3", "Dolby Digital Plus", false);
    assert_eq!(r.codec, Some("libopus"));
    assert!(matches!(r.bitrate, Some(Bitrate::Single(s)) if s == "192k"));
}

#[test]
fn a_format_rule_wins_over_its_codec_rule_and_leaves_other_formats_to_it() {
    let cfg = audio(
        r#"
            mode    = "encode"
            codec   = "libopus"
            bitrate = "192k"
            [lossless]
            codec   = "flac"
            [codec_rules]
            eac3                       = { codec = "aac" }
            "Dolby Digital Plus Atmos" = { mode = "copy" }
            "Dolby TrueHD Atmos"       = { mode = "copy" }
            "DTS:X"                    = { mode = "copy" }
            "#,
    );
    assert_eq!(
        cfg.resolve("eac3", "Dolby Digital Plus Atmos", false).mode,
        AudioMode::Copy
    );
    let plain = cfg.resolve("eac3", "Dolby Digital Plus", false);
    assert_eq!((plain.mode, plain.codec), (AudioMode::Encode, Some("aac")));
    assert_eq!(
        cfg.resolve("truehd", "Dolby TrueHD Atmos", true).mode,
        AudioMode::Copy
    );
    assert_eq!(cfg.resolve("dts", "DTS:X", true).mode, AudioMode::Copy);
    let master = cfg.resolve("dts", "DTS-HD Master Audio", true);
    assert_eq!(
        (master.mode, master.codec),
        (AudioMode::Encode, Some("flac"))
    );
}

#[test]
fn override_options_replace_those_of_audio_and_empty_ones_inherit_them() {
    let level = |r: ResolvedAudio<'_>| {
        r.options
            .get("compression_level")
            .and_then(toml::Value::as_integer)
    };
    let cfg = audio(
        r#"
            mode    = "encode"
            codec   = "libopus"
            bitrate = "192k"
            options = { compression_level = 5 }
            [lossless]
            codec   = "flac"
            options = { compression_level = 12 }
            [codec_rules]
            ac3  = { codec = "aac", options = { cutoff = 18000 } }
            eac3 = { codec = "aac" }
            "#,
    );
    assert_eq!(level(cfg.resolve("truehd", "Dolby TrueHD", true)), Some(12));
    let rule = cfg.resolve("ac3", "Dolby Digital", false);
    assert_eq!(
        rule.options.get("cutoff").and_then(toml::Value::as_integer),
        Some(18000)
    );
    assert_eq!(level(rule), None);
    assert_eq!(
        level(cfg.resolve("eac3", "Dolby Digital Plus", false)),
        Some(5)
    );
    assert_eq!(level(cfg.resolve("aac", "AAC", false)), Some(5));

    let cfg = audio(
        r#"
            options = { compression_level = 5 }
            [lossless]
            codec   = "flac"
            "#,
    );
    assert_eq!(level(cfg.resolve("truehd", "Dolby TrueHD", true)), Some(5));
}

#[test]
fn target_quality_defaults_and_valid() {
    let c: Config = toml::from_str("encoder = \"svt-av1\"\n[target_quality]\njod = 9.5").unwrap();
    c.validate().unwrap();
    let tq = c.target_quality.unwrap();
    assert_eq!(
        (
            tq.min_crf,
            tq.max_crf,
            tq.min_probes,
            tq.max_probes,
            tq.probe_preset
        ),
        (1, 70, 2, 7, 13)
    );
    assert_eq!((tq.tolerance, tq.max_encoded_percent), (0.05, 90.0));
    assert_eq!((tq.max_cambi, tq.max_cambi_diff), (None, None));

    let c = Config::from_str_for_test(
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_cambi = 5\nmax_cambi_diff = 1.5",
    )
    .unwrap();
    let tq = c.target_quality.unwrap();
    assert_eq!((tq.max_cambi, tq.max_cambi_diff), (Some(5.0), Some(1.5)));
}

#[test]
fn target_quality_rejects_bad_values() {
    let bad = [
        "encoder = \"svt-av1\"\n[target_quality]\njod = 0",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 11",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_crf = 40\nmax_crf = 30",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_crf = 0",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_crf = 71",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_probes = 1",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_probes = 5\nmax_probes = 3",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nprobe_preset = 14",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_encoded_percent = 0",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_cambi = -1",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_cambi_diff = -0.5",
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\ntolerance = -0.1",
    ];
    for t in bad {
        let c: Config = toml::from_str(t).unwrap();
        assert!(c.validate().is_err(), "should reject:\n{t}");
    }
}

#[test]
fn a_misspelled_enum_value_is_refused_instead_of_falling_back_to_the_default() {
    for t in [
        "encoder = \"x264\"",
        "encoder = \"svt-av1\"\n[avet]\nvideo = \"kopie\"",
        "encoder = \"svt-av1\"\n[subtitles]\nmode = \"remove\"",
        "encoder = \"svt-av1\"\n[audio]\nmode = \"transcode\"",
        "encoder = \"svt-av1\"\n[scene_detection]\nspeed = \"slow\"",
    ] {
        assert!(Config::from_str_for_test(t).is_err(), "should reject:\n{t}");
    }
}

#[test]
fn a_lossless_override_onto_a_lossy_codec_still_needs_its_bitrate() {
    let profile = |body: &str| format!("encoder = \"svt-av1\"\n[audio.lossless]\n{body}");
    let err =
        Config::from_str_for_test(&profile("mode = \"encode\"\ncodec = \"libopus\"")).unwrap_err();
    assert!(
        format!("{err:#}").contains("audio.lossless"),
        "got: {err:#}"
    );

    Config::from_str_for_test(&profile("mode = \"encode\"\ncodec = \"flac\"")).unwrap();
    Config::from_str_for_test(&profile(
        "mode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"256k\"",
    ))
    .unwrap();
}

#[test]
fn target_quality_requires_encode_video() {
    let c: Config = toml::from_str(
        "encoder = \"svt-av1\"\n[avet]\nvideo = \"copy\"\n[target_quality]\njod = 9.5",
    )
    .unwrap();
    assert!(c.validate().is_err());
}

#[test]
fn a_scaled_encode_takes_a_quality_target() {
    Config::from_str_for_test(
        "encoder = \"svt-av1\"\n[avet]\nscale = 1080\n[target_quality]\njod = 9.5",
    )
    .unwrap();
}

#[test]
fn language_whitelist_matches_both_iso_639_2_spellings() {
    // Matroska tends to carry the bibliographic code, configs the terminological one.
    assert!(language_matches("deu", "ger"));
    assert!(language_matches("ger", "deu"));
    assert!(language_matches("fra", "fre"));
    assert!(language_matches("zho", "chi"));
    assert!(language_matches("deu", "deu"));
    assert!(!language_matches("deu", "eng"));
    // Arabic and Armenian share a two-letter prefix; a prefix match would confuse them.
    assert!(!language_matches("ara", "arm"));
}

#[test]
fn language_whitelist_ignores_case_and_region_suffix() {
    assert!(language_matches("POR", "por-BR"));
    assert!(language_matches("pt", "pt-BR"));
    assert!(language_matches("por", "por"));
    assert!(language_matches(" eng ", "eng"));
    assert!(!language_matches("por", "spa"));
    assert!(language_matches("por-BR", "por"));
    assert!(language_matches("por_BR", "por-PT"));
    assert!(language_matches("deu-DE", "ger"));
    // Same code set on both sides, subtag or not.
    assert!(!language_matches("por", "pt-BR"));
    assert!(!language_matches("de-DE", "ger"));
    assert!(!language_matches("", "eng"));
}

#[test]
fn scene_detection_values_are_checked_before_the_encode_starts() {
    let bad = |toml: &str| Config::from_str_for_test(toml).unwrap_err().to_string();
    let sd = |body: &str| format!("encoder = \"svt-av1\"\n[scene_detection]\n{body}");
    assert!(bad(&sd("min_scene_len = 0")).contains("min_scene_len"));
    assert!(bad(&sd("extra_split = 1")).contains("extra_split"));
    assert!(bad(&sd("downscale_height = 0")).contains("downscale_height"));

    Config::from_str_for_test(&sd("extra_split = 240\ndownscale_height = 720")).unwrap();
}

#[test]
fn a_low_frame_rate_does_not_turn_extra_split_sec_into_single_frame_chunks() {
    let cfg = SceneDetectionConfig {
        extra_split_sec: 1,
        ..Default::default()
    };
    assert_eq!(cfg.effective_extra_split_frames(1.0), Some(24));
    assert_eq!(cfg.effective_extra_split_frames(24.0), Some(24));
    assert_eq!(cfg.effective_extra_split_frames(60.0), Some(60));

    let off = SceneDetectionConfig {
        extra_split_sec: 0,
        ..Default::default()
    };
    assert_eq!(off.effective_extra_split_frames(24.0), None);
}

#[test]
fn extra_split_sec_is_off_below_half_a_frame_and_on_from_half_a_frame() {
    let cfg = SceneDetectionConfig {
        extra_split_sec: 1,
        ..Default::default()
    };
    assert_eq!(cfg.effective_extra_split_frames(0.49), None);
    assert_eq!(cfg.effective_extra_split_frames(0.5), Some(24));
}

#[test]
fn non_finite_target_quality_values_are_rejected() {
    let bad = |toml: &str| Config::from_str_for_test(toml).unwrap_err().to_string();
    let base = "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\n";
    assert!(bad(&format!("{base}max_encoded_percent = nan")).contains("max_encoded_percent"));
    assert!(bad(&format!("{base}max_encoded_percent = inf")).contains("max_encoded_percent"));
    assert!(bad(&format!("{base}tolerance = nan")).contains("tolerance"));
    assert!(bad(&format!("{base}max_cambi = nan")).contains("max_cambi"));
    assert!(bad(&format!("{base}max_cambi_diff = inf")).contains("max_cambi_diff"));
}

#[test]
fn unknown_bitrate_layout_keys_are_rejected() {
    let toml = "encoder = \"svt-av1\"\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\n\
                    bitrate = { stereo = \"192k\", \"5,1\" = \"320k\" }";
    let err = Config::from_str_for_test(toml).unwrap_err().to_string();
    assert!(err.contains("5,1"), "got: {err}");

    Config::from_str_for_test(
        "encoder = \"svt-av1\"\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\n\
             bitrate = { stereo = \"192k\", \"5.1\" = \"320k\", default = \"128k\" }",
    )
    .unwrap();
}

#[test]
fn a_layout_missing_from_the_bitrate_table_takes_its_default() {
    let table = Bitrate::PerLayout(HashMap::from([
        ("stereo".to_string(), "192k".to_string()),
        ("default".to_string(), "128k".to_string()),
    ]));
    assert_eq!(table.resolve_layout("stereo"), Some("192k"));
    assert_eq!(table.resolve_layout("mono"), Some("128k"));
    assert_eq!(table.resolve(Some(2)), Some("192k"));
    assert_eq!(table.resolve(Some(1)), Some("128k"));
    assert_eq!(table.resolve(None), Some("128k"));

    let without_default =
        Bitrate::PerLayout(HashMap::from([("stereo".to_string(), "192k".to_string())]));
    assert_eq!(without_default.resolve_layout("5.1"), None);
}

#[test]
fn a_bitrate_missing_its_k_is_rejected_before_anything_is_encoded() {
    let profile = |bitrate: &str| {
        format!(
            "encoder = \"svt-av1\"\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = {bitrate}"
        )
    };

    for good in [
        "\"192k\"",
        "\"192000\"",
        "\"1M\"",
        "{ stereo = \"192k\", default = \"320k\" }",
    ] {
        Config::from_str_for_test(&profile(good)).unwrap_or_else(|e| panic!("{good}: {e:#}"));
    }

    // ffmpeg encodes this at 192 bit/s and reports success.
    let err = Config::from_str_for_test(&profile("\"192\""))
        .unwrap_err()
        .to_string();
    assert!(err.contains("192 bit/s"), "got: {err}");

    let err = Config::from_str_for_test(&profile("\"loud\""))
        .unwrap_err()
        .to_string();
    assert!(err.contains("loud"), "got: {err}");

    let err = Config::from_str_for_test(&profile("{ stereo = \"128\" }"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("128 bit/s"), "got: {err}");

    let err = format!(
        "{:#}",
        Config::from_str_for_test(&profile("\"1m\"")).unwrap_err()
    );
    assert!(err.contains("write M"), "got: {err}");
}

#[test]
fn a_language_whitelist_takes_iso_639_2_codes_only() {
    let profile = |section: &str, list: &str| {
        format!("encoder = \"svt-av1\"\n[{section}]\nlanguage_whitelist = {list}\n")
    };
    for good in ["[\"eng\", \"ger\"]", "[\" deu \", \"por-BR\"]", "[]"] {
        Config::from_str_for_test(&profile("audio", good))
            .unwrap_or_else(|e| panic!("{good}: {e:#}"));
    }
    for (section, bad) in [
        ("audio", "[\"en\"]"),
        ("subtitles", "[\"eng\", \"de-DE\"]"),
        ("audio", "[\"\"]"),
        ("subtitles", "[\"english\"]"),
    ] {
        let err = Config::from_str_for_test(&profile(section, bad))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!("{section}.language_whitelist")),
            "{bad}: {err}"
        );
    }
}

#[test]
fn a_title_template_takes_only_the_placeholders_of_its_table() {
    let profile = |section: &str, template: &str| {
        format!("encoder = \"svt-av1\"\n[{section}]\ntitle = {template:?}\n")
    };
    for (section, good) in [
        ("audio", "{format} {channels} ({codec})"),
        ("audio", "{title} ({codec}, {flags})"),
        ("subtitles", "{format} ({flags})"),
        ("subtitles", ""),
    ] {
        Config::from_str_for_test(&profile(section, good))
            .unwrap_or_else(|e| panic!("{good}: {e:#}"));
    }
    for (section, bad) in [
        ("audio", "{format} {language}"),
        ("audio", "{format"),
        ("subtitles", "{codec}"),
        ("subtitles", "{format}}"),
    ] {
        let err = Config::from_str_for_test(&profile(section, bad))
            .unwrap_err()
            .to_string();
        assert!(err.contains(&format!("{section}.title")), "{bad}: {err}");
    }
}

#[test]
fn und_counts_as_untagged_not_as_a_language() {
    let wl = vec!["eng".to_string()];
    assert!(language_selected(&wl, None));
    assert!(language_selected(&wl, Some("und")));
    assert!(language_selected(&wl, Some("UND")));
    assert!(language_selected(&wl, Some("")));
    assert!(language_selected(&wl, Some("eng")));
    assert!(!language_selected(&wl, Some("ger")));
    assert!(language_selected(&[], Some("ger")));
}

#[test]
fn scale_below_the_minimum_is_rejected() {
    for bad in [0u32, 1, 63] {
        let c: Config =
            toml::from_str(&format!("encoder = \"svt-av1\"\n[avet]\nscale = {bad}\n")).unwrap();
        assert!(c.validate().is_err(), "scale = {bad} should be rejected");
    }
    let c: Config = toml::from_str("encoder = \"svt-av1\"\n[avet]\nscale = 720\n").unwrap();
    assert!(c.validate().is_ok());
}

#[test]
fn an_integer_key_takes_a_float_without_a_fraction() {
    let c = Config::from_str_for_test(
        "encoder = \"svt-av1\"\n[avet]\nscale = 1080.0\nbit_depth = 10.0\n\
         [scene_detection]\nextra_split_sec = 5.0\n[encoder_params]\ncolor-primaries = 9.0\n",
    )
    .unwrap();
    assert_eq!(c.avet.scale, Some(1080));
    assert_eq!(c.avet.bit_depth, Some(10));
    assert_eq!(c.scene_detection.extra_split_sec, 5);
    let c = Config::from_str_for_test(
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_crf = 10.0\nprobe_preset = 4.0\n",
    )
    .unwrap();
    let tq = c.target_quality.unwrap();
    assert_eq!((tq.min_crf, tq.probe_preset), (10, 4));
}

#[test]
fn an_integer_key_refuses_a_fraction_and_a_value_past_its_type() {
    for bad in [
        "[avet]\nscale = 1080.5",
        "[avet]\nscale = 4294967296",
        "[avet]\nscale = 4294967296.0",
        "[avet]\nscale = \"1080\"",
        "[avet]\nbit_depth = 266.0",
        "[scene_detection]\nextra_split_sec = -1.0",
        "[scene_detection]\nextra_split_sec = inf",
        "[encoder_params]\ncolor-primaries = 9.5",
    ] {
        assert!(
            Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n{bad}\n")).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn unknown_keys_are_rejected_rather_than_ignored() {
    assert!(
        toml::from_str::<Config>("encoder = \"svt-av1\"\n[target_qualtiy]\njod = 9.5\n").is_err()
    );
}

#[test]
fn every_table_refuses_a_key_it_does_not_have() {
    for table in [
        "avet",
        "audio",
        "audio.lossless",
        "audio.codec_rules.opus",
        "subtitles",
        "scene_detection",
        "target_quality",
    ] {
        let err = toml::from_str::<Config>(&format!(
            "encoder = \"svt-av1\"\n[{table}]\nmisspelled = 1\n"
        ))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
        assert!(
            err.contains("unknown field `misspelled`"),
            "[{table}] took an unknown key: {err}"
        );
    }
}

#[test]
fn target_quality_refuses_a_bitrate_target() {
    let tq = |params: &str| {
        format!("encoder = \"svt-av1\"\n[encoder_params]\n{params}\n[target_quality]\njod = 9.5\n")
    };
    Config::from_str_for_test(&tq("rc = 0\npreset = 6")).unwrap();
    for bad in [
        "rc = 1",
        "tbr = 3000",
        "rc = \"2\"",
        "cqp = 50",
        "quality = \"high\"",
        "zones = \"0,100,20\"",
    ] {
        let err = Config::from_str_for_test(&tq(bad)).unwrap_err().to_string();
        assert!(
            err.contains("rc, tbr, cqp, quality or zones"),
            "{bad}: {err}"
        );
    }
    Config::from_str_for_test("encoder = \"svt-av1\"\n[encoder_params]\ncqp = 50\n").unwrap();
}

#[test]
fn restored_film_grain_refuses_the_encoders_own() {
    let restored = |params: &str| {
        format!("encoder = \"svt-av1\"\n[encoder_params]\n{params}\n[avet]\nfilm_grain = true\n")
    };
    assert!(
        Config::from_str_for_test(&restored("film-grain = 0\nnoise = 0"))
            .unwrap()
            .avet
            .film_grain
    );
    for (key, value) in [
        ("film-grain", "8"),
        ("film-grain", "-1"),
        ("fgs-table", "\"grain.tbl\""),
        ("noise", "20"),
        ("photon-noise", "400"),
    ] {
        let err = Config::from_str_for_test(&restored(&format!("{key} = {value}")))
            .unwrap_err()
            .to_string();
        assert!(err.contains(&format!("encoder_params.{key}")), "{err}");
    }
    Config::from_str_for_test("encoder = \"svt-av1\"\n[encoder_params]\nfilm-grain = 8\n").unwrap();
}

#[test]
fn quantizer_offsets_only_svt_av1_hdr_can_write_are_refused_for_the_others() {
    let check = |encoder: &str, params: &str| {
        Config::from_str_for_test(&format!(
            "encoder = \"{encoder}\"\n[encoder_params]\n{params}\n"
        ))
        .map_err(|e| e.to_string())
    };
    let equal = "chroma-u-ac-qindex-offset = -5\nchroma-v-ac-qindex-offset = -5";
    let different = [
        "chroma-u-ac-qindex-offset = -5\nchroma-v-ac-qindex-offset = 7",
        "chroma-u-ac-qindex-offset = -5",
        "chroma-v-ac-qindex-offset = 7",
        "chroma-u-dc-qindex-offset = -5",
        "chroma-v-dc-qindex-offset = 7",
        "luma-y-dc-qindex-offset = -1",
    ];
    for encoder in ["svt-av1", "svt-av1-essential"] {
        check(encoder, equal).unwrap();
        check(encoder, "luma-y-dc-qindex-offset = 0").unwrap();
        check(encoder, "chroma-u-dc-qindex-offset = 0").unwrap();
        for params in different {
            let err = check(encoder, params).unwrap_err();
            assert!(err.contains("qindex-offset"), "{encoder}, {params}: {err}");
        }
    }
    for params in different {
        check("svt-av1-hdr", params).unwrap();
    }
}

#[test]
fn target_quality_refuses_film_grain_denoising() {
    let tq = |params: &str| {
        format!("encoder = \"svt-av1\"\n[encoder_params]\n{params}\n[target_quality]\njod = 9.5\n")
    };
    Config::from_str_for_test(&tq("film-grain = 10\nfilm-grain-denoise = 0")).unwrap();
    for bad in [
        "film-grain-denoise = 1",
        "film-grain-denoise = true",
        "film-grain-denoise = \"1\"",
    ] {
        let err = Config::from_str_for_test(&tq(bad)).unwrap_err().to_string();
        assert!(err.contains("film-grain-denoise"), "{bad}: {err}");
    }
    Config::from_str_for_test("encoder = \"svt-av1\"\n[encoder_params]\nfilm-grain-denoise = 1\n")
        .unwrap();
}

#[test]
fn target_quality_refuses_a_color_description_the_source_does_not_have() {
    let tq = |params: &str| {
        format!("encoder = \"svt-av1\"\n[encoder_params]\n{params}\n[target_quality]\njod = 9.5\n")
    };
    Config::from_str_for_test(&tq("chroma-sample-position = 1")).unwrap();
    for key in [
        "color-primaries",
        "transfer-characteristics",
        "matrix-coefficients",
        "color-range",
    ] {
        let err = Config::from_str_for_test(&tq(&format!("{key} = 1")))
            .unwrap_err()
            .to_string();
        assert!(err.contains(key), "{key}: {err}");
        Config::from_str_for_test(&format!(
            "encoder = \"svt-av1\"\n[encoder_params]\n{key} = 1\n"
        ))
        .unwrap();
    }
}

#[test]
fn a_color_key_has_to_be_its_numeric_code() {
    let param = |kv: &str| {
        Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[encoder_params]\n{kv}\n"))
    };
    for good in [
        "color-primaries = 9",
        "transfer-characteristics = \"16\"",
        "matrix-coefficients = 9",
        "color-range = 1",
        "chroma-sample-position = 2",
    ] {
        param(good).unwrap_or_else(|e| panic!("{good}: {e:#}"));
    }
    for (key, bad) in [
        ("color-primaries", "\"bt2020\""),
        ("transfer-characteristics", "\"smpte2084\""),
        ("matrix-coefficients", "\"bt2020-ncl\""),
        ("color-range", "\"full\""),
        ("chroma-sample-position", "\"left\""),
    ] {
        let err = param(&format!("{key} = {bad}")).unwrap_err().to_string();
        assert!(
            err.contains(&format!("encoder_params.{key}")),
            "{key}: {err}"
        );
    }
}

#[test]
fn a_refused_color_key_names_codes_that_key_takes() {
    for (key, codes) in [
        ("color-primaries", &[9][..]),
        ("transfer-characteristics", &[16]),
        ("matrix-coefficients", &[9]),
        ("color-range", &[0, 1]),
        ("chroma-sample-position", &[1, 2]),
    ] {
        let err = Config::from_str_for_test(&format!(
            "encoder = \"svt-av1\"\n[encoder_params]\n{key} = -1\n"
        ))
        .unwrap_err()
        .to_string();
        let example = err
            .split_once("such as ")
            .and_then(|(_, rest)| rest.split_once(" (got"))
            .unwrap()
            .0;
        let named: Vec<u32> = example
            .split_whitespace()
            .filter(|word| word.chars().all(|c| c.is_ascii_digit()))
            .map(|word| word.parse().unwrap())
            .collect();
        assert_eq!(named, codes, "{key}: {err}");
    }
}

#[test]
fn a_crf_has_to_be_a_number() {
    let crf = |value: &str| {
        Config::from_str_for_test(&format!(
            "encoder = \"svt-av1\"\n[encoder_params]\ncrf = {value}\n"
        ))
    };
    for good in ["30", "27.5", "\"30\""] {
        crf(good).unwrap();
    }
    for bad in ["nan", "inf", "\"thirty\"", "true"] {
        let err = crf(bad).unwrap_err().to_string();
        assert!(err.contains("encoder_params.crf"), "{bad}: {err}");
    }
}

#[test]
fn every_documented_value_of_an_enum_key_is_accepted() {
    for t in [
        "encoder = \"svt-av1-hdr\"",
        "encoder = \"svt-av1-essential\"",
        "[avet]\nvideo = \"copy\"",
        "encoder = \"svt-av1\"\n[subtitles]\nmode = \"strip\"",
        "encoder = \"svt-av1\"\n[scene_detection]\nspeed = \"fast\"",
        "encoder = \"svt-av1\"\n[audio]\nmode = \"encode\"\ncodec = \"flac\"",
    ] {
        Config::from_str_for_test(t).unwrap_or_else(|e| panic!("should accept:\n{t}\n{e:#}"));
    }
}

#[test]
fn strip_takes_title_tags_and_attachments_as_a_list() {
    let avet =
        |body: &str| Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[avet]\n{body}\n"));
    let config = avet("strip = [\"title\", \"tags\", \"attachments\"]").unwrap();
    assert_eq!(
        config.avet.strip,
        [Strip::Title, Strip::Tags, Strip::Attachments]
    );
    assert!(avet("strip = []").unwrap().avet.strip.is_empty());
    assert!(avet("strip = [\"chapters\"]").is_err());
    assert!(avet("strip = \"title\"").is_err());
}

#[test]
fn switches_and_tables_take_only_their_own_type() {
    let avet =
        |body: &str| Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[avet]\n{body}\n"));
    for key in ["crop", "keyint", "keep_temp"] {
        avet(&format!("{key} = true")).unwrap();
        assert!(avet(&format!("{key} = \"yes\"")).is_err(), "{key}");
    }

    let audio = |body: &str| {
        Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[audio]\n{body}\n"))
    };
    audio("options = { compression_level = 12 }").unwrap();
    assert!(audio("options = \"compression_level=12\"").is_err());

    let subtitles = |body: &str| {
        Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[subtitles]\n{body}\n"))
    };
    subtitles("language_whitelist = [\"eng\", \"ger\"]").unwrap();
    assert!(subtitles("language_whitelist = [\"en\"]").is_err());

    let sd = |body: &str| {
        Config::from_str_for_test(&format!(
            "encoder = \"svt-av1\"\n[scene_detection]\n{body}\n"
        ))
    };
    sd("extra_split_sec = 0").unwrap();
    assert!(sd("extra_split_sec = -1").is_err());
}

#[test]
fn dv_is_on_unless_turned_off() {
    let dv = |profile: &str| Config::from_str_for_test(profile).unwrap().avet.dv;
    assert!(dv("encoder = \"svt-av1\"\n"));
    assert!(dv("encoder = \"svt-av1\"\n[avet]\ncrop = true\n"));
    assert!(!dv("encoder = \"svt-av1\"\n[avet]\ndv = false\n"));
    assert!(Config::from_str_for_test("encoder = \"svt-av1\"\n[avet]\nhdr = true\n").is_err());
}

#[test]
fn missing_jod_is_named_as_missing() {
    let c: Config =
        toml::from_str("encoder = \"svt-av1\"\n[target_quality]\nmin_crf = 10\n").unwrap();
    let err = c.validate().unwrap_err().to_string();
    assert!(err.contains("jod is required"), "got: {err}");

    let err = Config::from_str_for_test("encoder = \"svt-av1\"\n[target_quality]\njod = 0\n")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("must be above 0 and below 10 (got 0)"),
        "got: {err}"
    );
}

#[test]
fn a_jod_set_to_nan_is_reported_as_out_of_range_not_as_missing() {
    let profile = |value: &str| format!("encoder = \"svt-av1\"\n[target_quality]\njod = {value}\n");
    for value in ["nan", "+nan", "-nan"] {
        let err = format!(
            "{:#}",
            Config::from_str_for_test(&profile(value)).unwrap_err()
        );
        assert!(
            err.contains("target_quality.jod must be above 0 and below 10 (got nan)"),
            "{value}: {err}"
        );
        assert!(!err.contains("is required"), "{value}: {err}");
    }
    for value in ["inf", "-inf", "0", "10"] {
        assert!(
            Config::from_str_for_test(&profile(value)).is_err(),
            "{value}"
        );
    }
    for value in ["9", "9.5", "0.01", "9.99"] {
        Config::from_str_for_test(&profile(value)).unwrap_or_else(|e| panic!("{value}: {e:#}"));
    }
}

#[test]
fn target_quality_accepts_its_boundary_values() {
    let tq = |body: &str| format!("encoder = \"svt-av1\"\n[target_quality]\njod = 9.99\n{body}");
    for body in [
        "min_crf = 69\nmax_crf = 70",
        "min_probes = 2\nmax_probes = 2",
        "tolerance = 0",
        "probe_preset = 0",
        "max_encoded_percent = 250",
        "max_cambi = 0\nmax_cambi_diff = 0",
    ] {
        Config::from_str_for_test(&tq(body)).unwrap_or_else(|e| panic!("{body}: {e:#}"));
    }
    Config::from_str_for_test(
        "encoder = \"svt-av1\"\n[scene_detection]\nmin_scene_len = 1\nextra_split = 24\n",
    )
    .unwrap();
}

#[test]
fn a_bitrate_of_the_wrong_type_says_what_is_expected() {
    let err = format!(
        "{:#}",
        Config::from_str_for_test("encoder = \"svt-av1\"\n[audio]\nbitrate = 192\n").unwrap_err()
    );
    assert!(err.contains("a bitrate such as"), "got: {err}");

    // Only a bare number is missing its k.
    let err = Config::from_str_for_test("encoder = \"svt-av1\"\n[audio]\nbitrate = \"0.5k\"\n")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("500 bit/s") && !err.contains("0.5kk"),
        "got: {err}"
    );
}

#[test]
fn target_quality_keeps_one_superblock_size() {
    let bounds = |encoder: &str, params: &str, bounds: &str| {
        let tq = Config::from_str_for_test(&format!(
            "encoder = \"{encoder}\"\n[encoder_params]\n{params}\n[target_quality]\njod = 9.5\n{bounds}\n"
        ))
        .unwrap()
        .target_quality
        .unwrap();
        (tq.min_crf, tq.max_crf)
    };
    let max_crf = |encoder: &str, params: &str, set: &str| bounds(encoder, params, set).1;
    assert_eq!(bounds("svt-av1", "preset = 4", "min_crf = 57"), (58, 70));
    assert_eq!(max_crf("svt-av1", "preset = 5", ""), 57);
    assert_eq!(max_crf("svt-av1", "preset = 4", "max_crf = 50"), 50);
    assert_eq!(max_crf("svt-av1", "preset = 4", "min_crf = 60"), 70);
    assert_eq!(max_crf("svt-av1", "preset = 6", ""), 70);
    assert_eq!(max_crf("svt-av1", "", ""), 70);
    let boost = "preset = 4\nenable-variance-boost = ";
    assert_eq!(max_crf("svt-av1", &format!("{boost}1"), ""), 70);
    assert_eq!(max_crf("svt-av1-hdr", "preset = 4", ""), 70);
    assert_eq!(max_crf("svt-av1-hdr", &format!("{boost}0"), ""), 57);
    assert_eq!(max_crf("svt-av1-essential", "preset = 4", ""), 70);
}
