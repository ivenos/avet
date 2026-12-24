use super::*;

fn audio(template: &str, format: &str, channels: &str, codec: &str) -> String {
    expand(
        template,
        &[
            ("format", format),
            ("channels", channels),
            ("codec", codec),
            ("codec_channels", ""),
            ("flags", ""),
            ("title", ""),
        ],
    )
}

#[test]
fn a_template_takes_only_its_own_placeholders_in_closed_braces() {
    for good in [
        DEFAULT_AUDIO,
        "{title} ({codec})",
        "",
        "Plain text, (with) parentheses",
        "{flags}{format}",
    ] {
        assert!(check(good, AUDIO_PLACEHOLDERS).is_ok(), "{good}");
    }
    assert!(check(DEFAULT_SUBTITLES, SUBTITLE_PLACEHOLDERS).is_ok());
    for bad in ["{form}", "{format", "format}", "{}", "{{format}}", "a } b"] {
        assert!(check(bad, AUDIO_PLACEHOLDERS).is_err(), "{bad}");
    }
    let err = check("{codec}", SUBTITLE_PLACEHOLDERS).unwrap_err();
    assert!(err.contains("{codec}") && err.contains("{flags}"), "{err}");
}

#[test]
fn an_empty_group_goes_with_the_space_before_it() {
    assert_eq!(
        audio(DEFAULT_AUDIO, "Dolby Digital Plus", "5.1", ""),
        "Dolby Digital Plus 5.1"
    );
    assert_eq!(
        audio(DEFAULT_AUDIO, "Dolby Digital Plus", "5.1", "Opus"),
        "Dolby Digital Plus 5.1 (Opus)"
    );
    assert_eq!(audio(DEFAULT_AUDIO, "AAC", "", "Opus"), "AAC (Opus)");
    assert_eq!(audio(DEFAULT_AUDIO, "", "", ""), "");
    assert_eq!(audio("({codec}) {format}", "FLAC", "", ""), "FLAC");
    assert_eq!(audio("{format} ( , )", "FLAC", "", ""), "FLAC");
    let mixed = |codec_channels, flags| {
        expand(
            DEFAULT_AUDIO,
            &[
                ("format", "Dolby TrueHD"),
                ("channels", "7.1"),
                ("codec", "E-AC-3"),
                ("codec_channels", codec_channels),
                ("flags", flags),
                ("title", ""),
            ],
        )
    };
    assert_eq!(mixed("5.1", ""), "Dolby TrueHD 7.1 (E-AC-3 5.1)");
    assert_eq!(
        mixed("5.1", "Commentary"),
        "Dolby TrueHD 7.1 (E-AC-3 5.1, Commentary)"
    );
    assert_eq!(
        mixed("", "Commentary"),
        "Dolby TrueHD 7.1 (E-AC-3, Commentary)"
    );
}

#[test]
fn a_group_left_on_its_own_loses_its_parentheses() {
    let title = |title: &str, codec: &str| {
        expand("{title} ({codec})", &[("title", title), ("codec", codec)])
    };
    assert_eq!(title("", "Opus"), "Opus");
    assert_eq!(title("English", "Opus"), "English (Opus)");
    assert_eq!(expand("({codec})", &[("codec", "Opus")]), "Opus");
    assert_eq!(
        expand("({a}) ({b})", &[("a", "x"), ("b", "y")]),
        "(x) (y)",
        "two groups keep theirs"
    );
}

#[test]
fn empty_items_of_a_comma_list_are_dropped() {
    let subtitle = |flags: &str| {
        expand(
            DEFAULT_SUBTITLES,
            &[("format", "SRT"), ("flags", flags), ("title", "")],
        )
    };
    assert_eq!(subtitle(""), "SRT");
    assert_eq!(subtitle("Forced"), "SRT (Forced)");
    assert_eq!(subtitle("Forced, SDH"), "SRT (Forced, SDH)");
    let list = |codec: &str, flags: &str| {
        expand(
            "{format} ({codec}, {flags})",
            &[("format", "AAC"), ("codec", codec), ("flags", flags)],
        )
    };
    assert_eq!(list("", "Commentary"), "AAC (Commentary)");
    assert_eq!(list("Opus", ""), "AAC (Opus)");
    assert_eq!(list("", ""), "AAC");
    assert_eq!(list("Opus", "Commentary"), "AAC (Opus, Commentary)");
}

#[test]
fn parentheses_and_commas_in_a_value_are_text() {
    let expanded = expand(
        "{title} ({codec})",
        &[("title", "Director (2001), cut"), ("codec", "")],
    );
    assert_eq!(expanded, "Director (2001), cut");
    let expanded = expand("{title}", &[("title", "()")]);
    assert_eq!(expanded, "()");
    assert_eq!(
        expand("a ((b) ({x}))", &[("x", "")]),
        "a ((b))",
        "an inner group is resolved first"
    );
    assert_eq!(expand("a (b", &[]), "a (b");
    assert_eq!(expand("a ) b", &[]), "a ) b");
    assert_eq!(expand("  a    b  ", &[]), "a b");
}

#[test]
fn the_audio_format_comes_from_codec_and_profile() {
    for (codec, profile, format) in [
        ("ac3", None, "Dolby Digital"),
        ("eac3", None, "Dolby Digital Plus"),
        (
            "eac3",
            Some("Dolby Digital Plus + Dolby Atmos"),
            "Dolby Digital Plus Atmos",
        ),
        ("truehd", None, "Dolby TrueHD"),
        (
            "truehd",
            Some("Dolby TrueHD + Dolby Atmos"),
            "Dolby TrueHD Atmos",
        ),
        ("dts", Some("DTS"), "DTS"),
        ("dts", None, "DTS"),
        ("dts", Some("DTS-ES"), "DTS-ES"),
        ("dts", Some("DTS 96/24"), "DTS 96/24"),
        ("dts", Some("DTS-HD HRA"), "DTS-HD High Resolution"),
        ("dts", Some("DTS-HD MA"), "DTS-HD Master Audio"),
        ("dts", Some("DTS-HD MA + DTS:X"), "DTS:X"),
        ("dts", Some("DTS-HD MA + DTS:X IMAX"), "DTS:X IMAX"),
        ("dts", Some("DTS Express"), "DTS Express"),
        ("aac", Some("LC"), "AAC"),
        ("aac", Some("HE-AAC"), "HE-AAC"),
        ("aac", Some("HE-AACv2"), "HE-AACv2"),
        ("flac", None, "FLAC"),
        ("opus", None, "Opus"),
        ("mp3", None, "MP3"),
        ("mp2", None, "MP2"),
        ("vorbis", None, "Vorbis"),
        ("alac", None, "ALAC"),
        ("wavpack", None, "WavPack"),
        ("pcm_s24le", None, "PCM"),
        ("pcm_bluray", None, "PCM"),
        ("ape", None, "APE"),
    ] {
        assert_eq!(audio_format(codec, profile), format, "{codec} {profile:?}");
        assert!(
            codec == "ape" || AUDIO_FORMATS.contains(&format),
            "{format} is missing from AUDIO_FORMATS"
        );
    }
}

#[test]
fn the_subtitle_format_is_the_one_written() {
    for (codec, format) in [
        ("subrip", "SRT"),
        ("mov_text", "SRT"),
        ("ass", "ASS"),
        ("ssa", "SSA"),
        ("hdmv_pgs_subtitle", "PGS"),
        ("dvd_subtitle", "VobSub"),
        ("dvb_subtitle", "DVB"),
        ("webvtt", "WebVTT"),
        ("eia_608", "EIA_608"),
    ] {
        assert_eq!(subtitle_format(codec), format, "{codec}");
    }
}

#[test]
fn channels_are_named_by_the_layout() {
    for (layout, count, name) in [
        (Some("mono"), Some(1), "1.0"),
        (Some("stereo"), Some(2), "2.0"),
        (Some("2.1"), Some(3), "2.1"),
        (Some("3.0"), Some(3), "3.0"),
        (Some("3.0(back)"), Some(3), "3.0"),
        (Some("4.0"), Some(4), "4.0"),
        (Some("quad"), Some(4), "4.0"),
        (Some("quad(side)"), Some(4), "4.0"),
        (Some("4.1"), Some(5), "4.1"),
        (Some("5.0"), Some(5), "5.0"),
        (Some("5.0(side)"), Some(5), "5.0"),
        (Some("5.1"), Some(6), "5.1"),
        (Some("5.1(side)"), Some(6), "5.1"),
        (Some("6.1"), Some(7), "6.1"),
        (Some("7.1"), Some(8), "7.1"),
        (Some("7.1(wide)"), Some(8), "7.1"),
        (Some("7.1(wide-side)"), Some(8), "7.1"),
        (Some("7.1.4"), Some(12), "7.1.4"),
        (Some("5.1.6"), Some(12), "5.1.6"),
        (Some("22.2"), Some(24), "22.2"),
        (Some("hexagonal"), Some(6), "6.0"),
        (Some("octagonal"), Some(8), "8.0"),
        (Some("cube"), Some(8), "4.0.4"),
        (Some("downmix"), Some(2), "2.0"),
        (Some("6 channels (FL+FR+FC+LFE+SL+SR)"), Some(6), "5.1"),
        (Some("6 channels"), Some(6), "6 channels"),
        (None, Some(1), "1.0"),
        (None, Some(2), "2.0"),
        (None, Some(6), "6 channels"),
        (Some(""), None, ""),
        (None, None, ""),
    ] {
        assert_eq!(channels(layout, count), name, "{layout:?} {count:?}");
    }
}

#[test]
fn flags_come_in_a_fixed_order_from_dispositions_and_title_words() {
    let all = Disposition {
        forced: true,
        hearing_impaired: true,
        comment: true,
        visual_impaired: true,
    };
    assert_eq!(flags(Kind::Subtitles, all, None), "Forced, SDH, Commentary");
    assert_eq!(
        flags(Kind::Audio, all, None),
        "Commentary, Audio Description"
    );
    let none = Disposition::default();
    assert_eq!(flags(Kind::Subtitles, none, Some("English")), "");
    assert_eq!(
        flags(Kind::Subtitles, none, Some("English (SDH) forced")),
        "Forced, SDH"
    );
    assert_eq!(flags(Kind::Subtitles, none, Some("English [CC]")), "SDH");
    assert_eq!(
        flags(Kind::Audio, none, Some("Director's Commentary")),
        "Commentary"
    );
    assert_eq!(
        flags(Kind::Audio, none, Some("Descriptive Audio")),
        "Audio Description"
    );
    assert_eq!(flags(Kind::Audio, none, Some("Forced")), "");
    assert_eq!(flags(Kind::Subtitles, none, Some("Unforced")), "");
}

#[test]
fn a_flag_word_after_non_no_or_not_is_no_flag() {
    let none = Disposition::default();
    assert_eq!(
        flags(Kind::Subtitles, none, Some("English (Non-Forced)")),
        ""
    );
    assert_eq!(flags(Kind::Subtitles, none, Some("English (no SDH)")), "");
    assert_eq!(flags(Kind::Subtitles, none, Some("Not forced")), "");
    assert_eq!(
        flags(Kind::Subtitles, none, Some("Forced, not SDH")),
        "Forced"
    );
}

fn opus(title: &str) -> String {
    retitle(
        DEFAULT_AUDIO,
        &Track {
            kind: Kind::Audio,
            codec: "opus",
            profile: None,
            layout: Some("5.1"),
            channels: Some(6),
            title: Some(title),
            disposition: Disposition::default(),
        },
    )
}

#[test]
fn retitle_reads_an_earlier_encode_from_the_codec_at_the_end_of_the_title() {
    assert_eq!(opus("Opus"), "Opus 5.1");
    assert_eq!(opus("English"), "Opus 5.1");
    assert_eq!(opus("English (Opus)"), "Opus 5.1");
    assert_eq!(opus("(Opus)"), "Opus 5.1");
    assert_eq!(
        opus("Dolby Digital Plus 5.1 (Opus)"),
        "Dolby Digital Plus 5.1 (Opus)"
    );
    assert_eq!(
        opus("Deutsch Dolby Digital 5.1 (Opus)"),
        "Dolby Digital 5.1 (Opus)"
    );
    assert_eq!(
        opus("DTS-HD Master Audio 7.1 (Opus)"),
        "DTS-HD Master Audio 7.1 (Opus 5.1)",
        "the source layout from the title, the one written from the track"
    );
    assert_eq!(
        opus("DTS-HD Master Audio 7.1 (Opus 5.1)"),
        "DTS-HD Master Audio 7.1 (Opus 5.1)"
    );
    assert_eq!(
        opus("PCM 12 channels (Opus 5.1)"),
        "PCM 12 channels (Opus 5.1)"
    );
    assert_eq!(opus("DTS:X IMAX (Opus)"), "DTS:X IMAX 5.1 (Opus)");
    for (title, retitled) in [
        ("GER - AC3 (Opus)", "Dolby Digital 5.1 (Opus)"),
        ("Deutsch DD 5.1 (Opus)", "Dolby Digital 5.1 (Opus)"),
        ("E-AC-3 5.1 (Opus)", "Dolby Digital Plus 5.1 (Opus)"),
        ("EAC3 (Opus)", "Dolby Digital Plus 5.1 (Opus)"),
        ("German DD+ 5.1 (Opus)", "Dolby Digital Plus 5.1 (Opus)"),
        (
            "DDP Atmos 5.1 (Opus)",
            "Dolby Digital Plus Atmos 5.1 (Opus)",
        ),
        ("TrueHD 7.1 (Opus)", "Dolby TrueHD 7.1 (Opus 5.1)"),
        (
            "TrueHD Atmos 7.1 (Opus)",
            "Dolby TrueHD Atmos 7.1 (Opus 5.1)",
        ),
        (
            "DTS-HD HRA 7.1 (Opus)",
            "DTS-HD High Resolution 7.1 (Opus 5.1)",
        ),
        (
            "DTS-HD High Resolution Audio 7.1 (Opus)",
            "DTS-HD High Resolution 7.1 (Opus 5.1)",
        ),
        ("DTS-HD MA 7.1 (Opus)", "DTS-HD Master Audio 7.1 (Opus 5.1)"),
        ("DTS-HD MA + DTS:X 7.1 (Opus)", "DTS:X 7.1 (Opus 5.1)"),
        ("Dolby Digital EX 5.1 (Opus)", "Dolby Digital 5.1 (Opus)"),
        ("LPCM 2.0 (Opus)", "PCM 2.0 (Opus 5.1)"),
    ] {
        assert_eq!(opus(title), retitled, "{title}");
    }
    assert_eq!(opus("DTS-HD 5.1 (Opus)"), "Opus 5.1");
    assert_eq!(opus("ADD (Opus)"), "Opus 5.1");
    assert_eq!(opus("Dolby Digital Plus 5.1 (AAC)"), "Opus 5.1");
    assert_eq!(opus("Dolby Digital Plus 5.1 (opus)"), "Opus 5.1");
    assert_eq!(
        retitle(
            "{title} ({codec})",
            &Track {
                kind: Kind::Audio,
                codec: "opus",
                profile: None,
                layout: Some("5.1"),
                channels: Some(6),
                title: Some("English (Opus)"),
                disposition: Disposition::default(),
            },
        ),
        "English (Opus)"
    );
}

#[test]
fn a_flagged_track_keeps_its_source_format_when_retitled_again() {
    let commentary = |title| {
        retitle(
            DEFAULT_AUDIO,
            &Track {
                kind: Kind::Audio,
                codec: "opus",
                profile: None,
                layout: Some("5.1"),
                channels: Some(6),
                title: Some(title),
                disposition: Disposition {
                    comment: true,
                    ..Default::default()
                },
            },
        )
    };
    let first = commentary("Deutsch DD 5.1 (Opus)");
    assert_eq!(first, "Dolby Digital 5.1 (Opus, Commentary)");
    assert_eq!(commentary(&first), first);
    let mixed = commentary("Deutsch TrueHD 7.1 (Opus)");
    assert_eq!(mixed, "Dolby TrueHD 7.1 (Opus 5.1, Commentary)");
    assert_eq!(commentary(&mixed), mixed);
    assert_eq!(
        opus("Dolby Digital 5.1 (Commentary, Opus)"),
        "Dolby Digital 5.1 (Opus, Commentary)"
    );
    assert_eq!(opus("English Commentary (Opus)"), "Opus 5.1 (Commentary)");
}

#[test]
fn a_codec_in_the_title_that_gives_the_track_s_own_format_and_layout_is_a_release_name() {
    let track = |codec, title| Track {
        kind: Kind::Audio,
        codec,
        profile: None,
        layout: Some("5.1(side)"),
        channels: Some(6),
        title: Some(title),
        disposition: Disposition::default(),
    };
    for (codec, title, retitled) in [
        (
            "ac3",
            "English Dolby Digital 5.1 (AC3)",
            "Dolby Digital 5.1",
        ),
        ("eac3", "Deutsch DD+ 5.1 (E-AC-3)", "Dolby Digital Plus 5.1"),
        ("eac3", "DD+ (E-AC-3)", "Dolby Digital Plus 5.1"),
        (
            "eac3",
            "Dolby Digital Plus 7.1 (E-AC-3 5.1)",
            "Dolby Digital Plus 7.1 (E-AC-3 5.1)",
        ),
        (
            "eac3",
            "Dolby TrueHD Atmos 7.1 (E-AC-3 5.1)",
            "Dolby TrueHD Atmos 7.1 (E-AC-3 5.1)",
        ),
        (
            "ac3",
            "Dolby Digital Plus 5.1 (AC3)",
            "Dolby Digital Plus 5.1 (AC3)",
        ),
    ] {
        assert_eq!(
            retitle(DEFAULT_AUDIO, &track(codec, title)),
            retitled,
            "{title}"
        );
    }
}

#[test]
fn a_codec_in_the_title_of_an_atmos_track_that_names_its_format_without_atmos_is_a_release_name() {
    let track = Track {
        kind: Kind::Audio,
        codec: "eac3",
        profile: Some("Dolby Digital Plus + Dolby Atmos"),
        layout: Some("5.1(side)"),
        channels: Some(6),
        title: Some("English DD+ 5.1 (E-AC-3)"),
        disposition: Disposition::default(),
    };
    assert_eq!(
        retitle(DEFAULT_AUDIO, &track),
        "Dolby Digital Plus Atmos 5.1"
    );
}

#[test]
fn a_track_avet_encoded_to_its_own_format_keeps_its_title_when_retitled() {
    let track = |codec, layout, channels, title, comment| Track {
        kind: Kind::Audio,
        codec,
        profile: None,
        layout: Some(layout),
        channels: Some(channels),
        title: Some(title),
        disposition: Disposition {
            comment,
            ..Default::default()
        },
    };
    for (codec, layout, channels, title, comment) in [
        ("flac", "stereo", 2, "FLAC 2.0 (FLAC)", false),
        ("opus", "stereo", 2, "Opus 2.0 (Opus)", false),
        (
            "eac3",
            "5.1(side)",
            6,
            "Dolby Digital Plus 5.1 (E-AC-3)",
            false,
        ),
        ("ac3", "5.1(side)", 6, "Dolby Digital 5.1 (AC3)", false),
        ("opus", "5.1", 6, "Opus 5.1 (Opus, Commentary)", true),
    ] {
        assert_eq!(
            retitle(
                DEFAULT_AUDIO,
                &track(codec, layout, channels, title, comment)
            ),
            title
        );
    }
}

#[test]
fn retitle_names_a_copied_track_by_its_own_codec() {
    let track = |codec, profile, title| Track {
        kind: Kind::Audio,
        codec,
        profile,
        layout: Some("5.1(side)"),
        channels: Some(6),
        title,
        disposition: Disposition {
            comment: true,
            ..Default::default()
        },
    };
    assert_eq!(
        retitle(
            DEFAULT_AUDIO,
            &track("eac3", None, Some("Dolby Digital Plus 5.1"))
        ),
        "Dolby Digital Plus 5.1 (Commentary)"
    );
    assert_eq!(
        retitle(
            "{format} {channels} ({flags})",
            &track("dts", Some("DTS-HD MA"), None)
        ),
        "DTS-HD Master Audio 5.1 (Commentary)"
    );
    assert_eq!(
        retitle(
            "{format} {channels} ({codec} {codec_channels})",
            &track("ac3", None, Some("Dolby Digital (AC3 5.1)"))
        ),
        "Dolby Digital 5.1",
        "a release title names the layout it has, not an earlier encode"
    );
    let subtitle = Track {
        kind: Kind::Subtitles,
        codec: "subrip",
        profile: None,
        layout: None,
        channels: None,
        title: Some("English Forced"),
        disposition: Disposition {
            hearing_impaired: true,
            ..Default::default()
        },
    };
    assert_eq!(retitle(DEFAULT_SUBTITLES, &subtitle), "SRT (Forced, SDH)");
    assert_eq!(
        retitle("{title}", &subtitle),
        "English Forced",
        "{{title}} is the current title"
    );
}

#[test]
fn a_track_avet_encoded_to_its_own_format_keeps_the_title_of_another_template_when_retitled() {
    for (template, title) in [
        ("{format} ({codec})", "Opus (Opus)"),
        ("{channels} {format} ({codec})", "2.0 Opus (Opus)"),
        (
            "{format} {channels} {flags} ({codec})",
            "Opus 2.0 Commentary (Opus)",
        ),
    ] {
        let track = Track {
            kind: Kind::Audio,
            codec: "opus",
            profile: None,
            layout: Some("stereo"),
            channels: Some(2),
            title: Some(title),
            disposition: Disposition {
                comment: title.contains("Commentary"),
                ..Default::default()
            },
        };
        assert_eq!(retitle(template, &track), title);
    }
}
