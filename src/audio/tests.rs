use super::*;
use std::collections::HashSet;

#[test]
fn only_the_tracks_of_another_program_are_foreign() {
    let of = |programs: &[&[usize]], video| {
        let programs: Vec<Vec<usize>> = programs.iter().map(|p| p.to_vec()).collect();
        let mut s: Vec<usize> = streams_of_other_programs(&programs, video)
            .into_iter()
            .collect();
        s.sort();
        s
    };
    assert_eq!(of(&[&[0, 1], &[2, 3]], Some(0)), [2, 3]);
    assert_eq!(of(&[&[2, 3], &[0, 1]], Some(0)), [2, 3]);
    assert_eq!(of(&[&[0, 1, 4], &[2, 4]], Some(0)), [2]);
    assert!(of(&[&[0, 1, 2]], Some(0)).is_empty());
    assert!(of(&[], Some(0)).is_empty());
    assert!(of(&[&[1, 2], &[3]], Some(0)).is_empty());
    assert!(of(&[&[0, 1], &[2]], None).is_empty());
}

#[test]
fn an_early_cue_keeps_its_end_and_starts_at_the_first_picture() {
    let f = cut_early_cues(0.021333);
    assert!(
        f.starts_with("noise=drop=lt(pts*tb\\,0.021333)*lte((pts+duration)*tb\\,0.021333),setts="),
        "{f}"
    );
    assert!(
        f.contains(
            "duration=if(lt(PTS*TB\\,0.021333)*gt(DURATION\\,0)\\,PTS+DURATION-0.021333/TB\\,DURATION)"
        ),
        "{f}"
    );
}

#[test]
fn only_the_bitmap_cue_on_screen_at_the_picture_moves_to_it() {
    let f = cut_early_bitmaps(0.01, -1.49);
    assert!(
        f.starts_with("noise=drop=lt(pts*tb\\,-1.490500),setts="),
        "{f}"
    );
    assert!(f.ends_with(&start_at_picture("0.010000")), "{f}");
}

#[test]
fn a_bitmap_cue_counts_as_on_screen_until_a_later_one_or_its_end() {
    assert_eq!(cue_on_screen(5.0, [(3.0, 1, UNTIL_NEXT_CUE)]), Some(3.0));
    assert_eq!(
        cue_on_screen(5.0, [(1.0, 1, UNTIL_NEXT_CUE), (3.0, 1, UNTIL_NEXT_CUE)]),
        Some(3.0)
    );
    assert_eq!(
        cue_on_screen(5.0, [(3.0, 1, UNTIL_NEXT_CUE), (4.0, 0, UNTIL_NEXT_CUE)]),
        None
    );
    assert_eq!(cue_on_screen(5.0, [(3.0, 1, 30_000)]), Some(3.0));
    assert_eq!(cue_on_screen(5.0, [(3.0, 1, 2_000)]), None);
    assert_eq!(
        cue_on_screen(5.0, [(3.0, 1, UNTIL_NEXT_CUE), (6.0, 1, UNTIL_NEXT_CUE)]),
        Some(3.0)
    );
    assert_eq!(cue_on_screen(5.0, []), None);
}

#[test]
fn a_whitelist_that_matches_only_untagged_audio_tracks_matches_none() {
    assert!(whitelist_matched_none([None], 2));
    assert!(whitelist_matched_none([Some("und"), Some("")], 1));
    assert!(whitelist_matched_none([], 3));
    assert!(!whitelist_matched_none([Some("ger"), None], 1));
    assert!(!whitelist_matched_none([Some("und,ger")], 1));
    assert!(!whitelist_matched_none([None], 0));
}

#[test]
fn a_track_mkvmerge_takes_from_an_mpeg_ts_lands_where_it_starts_after_the_container_start() {
    assert_eq!(taken_time_shift_ms(31.878667 - 31.4, 0.0), 479);
    assert_eq!(taken_time_shift_ms(3.462 - 1.858333, 1.645332), -42);
    assert_eq!(taken_time_shift_ms(0.0, 95379.363018), -95379363);
    assert_eq!(taken_time_shift_ms(4.461667 - 1.483, 2.978664), 0);
    assert_eq!(taken_time_shift_ms(0.0, 0.0), 0);
}

#[test]
fn a_subtitle_past_the_end_of_the_file_is_moved_back_by_the_start() {
    assert_eq!(
        absolute_time_shift_ms(Some(95389.385), 95379.39, 70.0),
        -95379390
    );
    assert_eq!(absolute_time_shift_ms(Some(10.01), 95379.39, 70.0), 0);
    assert_eq!(absolute_time_shift_ms(None, 95379.39, 70.0), 0);
}

#[test]
fn an_opus_bitrate_libopus_would_refuse_is_lowered_to_its_limit() {
    assert_eq!(opus_bitrate("320k".into(), "mono", 0, "test"), "256k");
    assert_eq!(opus_bitrate("600k".into(), "stereo", 0, "test"), "512k");
    assert_eq!(opus_bitrate("320k".into(), "stereo", 0, "test"), "320k");
    assert_eq!(opus_bitrate("1M".into(), "5.1", 0, "test"), "1M");
}

#[test]
fn tracks_mkvmerge_takes_from_the_source_keep_their_place() {
    let sources = Sources {
        extracted_audio: vec![0, 2],
        source_audio: vec![(1, 5)],
        extracted_subtitles: vec![0, 2],
        source_subtitles: vec![(1, 7)],
        video_options: vec![],
        tracks_options: vec![],
        source_options: vec![],
        captions: None,
        probe: &[],
        stem: String::new(),
    };
    assert_eq!(
        track_order(&[0], &sources, 2),
        [(0, 0), (1, 0), (2, 5), (1, 1), (1, 2), (2, 7), (1, 3)]
    );

    let only_source = Sources {
        extracted_audio: vec![],
        source_audio: vec![(0, 1)],
        extracted_subtitles: vec![],
        source_subtitles: vec![],
        video_options: vec![],
        tracks_options: vec![],
        source_options: vec![],
        captions: None,
        probe: &[],
        stem: String::new(),
    };
    assert_eq!(
        track_order(&[3, 4], &only_source, 1),
        [(0, 3), (0, 4), (1, 1)]
    );
}

#[test]
fn a_bcp_47_tag_is_kept_only_where_both_tools_agree_on_the_track() {
    let twin = |number, legacy, ietf| Twin {
        number,
        legacy,
        ietf,
    };
    let by_place = |tracks: &[(Option<&'static str>, Option<&'static str>)]| -> Vec<Twin<'static>> {
        tracks
            .iter()
            .map(|(legacy, ietf)| twin(None, *legacy, *ietf))
            .collect()
    };
    let untagged =
        |langs: &[Option<&'static str>]| langs.iter().map(|l| (None, *l)).collect::<Vec<_>>();
    let tags = |t: &[&str]| {
        t.iter()
            .map(|t| (!t.is_empty()).then(|| t.to_string()))
            .collect::<Vec<_>>()
    };

    let theirs = by_place(&[
        (Some("por"), Some("pt-BR")),
        (Some("por"), Some("pt-PT")),
        (Some("eng"), Some("en")),
    ]);
    assert_eq!(
        matched_tags(&untagged(&[Some("por"), Some("por"), Some("eng")]), &theirs),
        tags(&["pt-BR", "pt-PT", "en"])
    );
    assert_eq!(
        matched_tags(&untagged(&[Some("ger"), Some("por"), Some("eng")]), &theirs),
        tags(&["", "pt-PT", "en"])
    );
    assert_eq!(
        matched_tags(&untagged(&[None, Some("por"), Some("eng")]), &theirs)[0],
        None
    );
    assert_eq!(
        matched_tags(&untagged(&[Some("por"), Some("por")]), &theirs),
        [None, None]
    );

    // Cantonese under the legacy code for all of Chinese, and MP4's `zho` for Matroska's `chi`.
    assert_eq!(
        matched_tags(
            &untagged(&[Some("chi")]),
            &by_place(&[(Some("chi"), Some("yue"))])
        ),
        tags(&["yue"])
    );
    assert_eq!(
        matched_tags(
            &untagged(&[Some("zho")]),
            &by_place(&[(Some("chi"), Some("zh-Hant"))])
        ),
        tags(&["zh-Hant"])
    );
}

#[test]
fn a_ts_language_list_becomes_what_mkvmerge_read_for_that_pid() {
    let twin = |number, legacy, ietf| Twin {
        number: Some(number),
        legacy,
        ietf,
    };
    let tags = |t: &[&str]| {
        t.iter()
            .map(|t| (!t.is_empty()).then(|| t.to_string()))
            .collect::<Vec<_>>()
    };

    let ts = [
        twin(0x101, Some("ger"), Some("de")),
        twin(0x102, Some("ger"), Some("de")),
        twin(0x103, Some("fre"), None),
    ];
    let ours = [
        (Some("0x101"), Some("ger,eng")),
        (Some("0x102"), Some("ger")),
        (Some("0x103"), Some("fre,eng")),
    ];
    assert_eq!(matched_tags(&ours, &ts), tags(&["de", "de", "fre"]));

    let ours = [
        (Some("0x100"), Some("eng")),
        (Some("0x101"), Some("ger,eng")),
        (Some("0x103"), Some("fre,eng")),
    ];
    assert_eq!(matched_tags(&ours, &ts), tags(&["", "de", "fre"]));

    let unknown_first = [twin(0x101, None, None), twin(0x102, Some("fre"), None)];
    let ours = [
        (Some("0x101"), Some("zzz,eng")),
        (Some("0x102"), Some("fre,eng")),
    ];
    assert_eq!(matched_tags(&ours, &unknown_first), tags(&["", "fre"]));
    let ours = [
        (Some("0x100"), Some("eng")),
        (Some("0x101"), Some("zzz,eng")),
        (Some("0x109"), Some("zzz,eng")),
    ];
    assert_eq!(matched_tags(&ours, &unknown_first), tags(&["", "", ""]));
}

#[test]
fn a_track_ffprobe_reads_as_en_is_selected_by_what_mkvmerge_read() {
    let eng = vec!["eng".to_string()];
    let read = |code: Option<&str>| {
        let code = code.map(str::to_owned);
        move || Ok(code)
    };
    assert!(language_selected(&eng, Some("en"), read(Some("eng"))).unwrap());
    assert!(!language_selected(&eng, Some("en"), read(None)).unwrap());
    assert!(!language_selected(&eng, Some("de"), read(Some("ger"))).unwrap());
    assert!(language_selected(&["deu".to_string()], Some("de"), read(Some("ger"))).unwrap());
    assert!(
        language_selected(&eng, Some("eng"), || -> Result<Option<String>> {
            panic!("mkvmerge run for a tag ffprobe matched")
        })
        .unwrap()
    );
    assert!(
        language_selected(&eng, None, || -> Result<Option<String>> {
            panic!("mkvmerge run for an untagged track")
        })
        .unwrap()
    );
}

#[test]
fn the_legacy_code_mkvmerge_read_belongs_to_the_same_track() {
    let twin = |number, legacy| Twin {
        number,
        legacy,
        ietf: None,
    };
    let codes = |t: &[&str]| {
        t.iter()
            .map(|t| (!t.is_empty()).then(|| t.to_string()))
            .collect::<Vec<_>>()
    };

    let mkv = [twin(None, Some("eng")), twin(None, Some("ger"))];
    assert_eq!(
        legacy_codes(&[(None, Some("en")), (None, Some("de"))], &mkv),
        codes(&["eng", "ger"])
    );
    assert_eq!(legacy_codes(&[(None, Some("en"))], &mkv), codes(&[""]));

    let ts = [twin(Some(0x101), Some("ger")), twin(Some(0x102), None)];
    assert_eq!(
        legacy_codes(
            &[
                (Some("0x102"), Some("en")),
                (Some("0x101"), Some("de")),
                (Some("0x103"), Some("fr"))
            ],
            &ts
        ),
        codes(&["", "ger", ""])
    );
}

#[test]
fn every_disposition_becomes_its_mkvmerge_flag() {
    let flags = |d: FfprobeDisposition| d.to_mkvmerge_flags(3);
    assert_eq!(
        flags(FfprobeDisposition::default()),
        ["--default-track-flag", "3:no"]
    );
    assert_eq!(
        flags(FfprobeDisposition {
            default: 1,
            forced: 1,
            hearing_impaired: 1,
            visual_impaired: 1,
            original: 1,
            comment: 1
        }),
        [
            "--default-track-flag",
            "3:yes",
            "--forced-display-flag",
            "3:yes",
            "--hearing-impaired-flag",
            "3:yes",
            "--visual-impaired-flag",
            "3:yes",
            "--original-flag",
            "3:yes",
            "--commentary-flag",
            "3:yes",
        ],
    );
    assert_eq!(
        flags(FfprobeDisposition {
            visual_impaired: 1,
            ..Default::default()
        }),
        [
            "--default-track-flag",
            "3:no",
            "--visual-impaired-flag",
            "3:yes"
        ]
    );
}

fn sample_set() -> HashSet<String> {
    ["truehd", "flac", "alac", "dts", "wavpack"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[test]
fn lossless_by_codec_name() {
    let set = sample_set();
    assert!(is_lossless("truehd", None, &set));
    assert!(is_lossless("flac", None, &set));
    assert!(is_lossless("pcm_s24le", None, &set));
    assert!(!is_lossless("eac3", None, &set));
    assert!(!is_lossless("aac", None, &set));
}

#[test]
fn dts_lossless_only_for_master_audio() {
    let set = sample_set();
    assert!(is_lossless("dts", Some("DTS-HD MA"), &set));
    assert!(!is_lossless("dts", Some("DTS-HD HRA"), &set));
    assert!(!is_lossless("dts", Some("DTS"), &set));
    assert!(!is_lossless("dts", None, &set));
}

#[test]
fn parse_codecs_picks_audio_lossless_and_decodable() {
    let sample = "\
 D..... = Decoding supported
 ..A... = Audio codec
 DEA..S flac    FLAC (Free Lossless Audio Codec)
 DEA.L. aac     AAC (Advanced Audio Coding)
 DEAI.S truehd  TrueHD
 DEV..S ffv1    FFV1 (video, lossless)
 D.A.LS dts     DCA (DTS Coherent Acoustics)
 ..A.L. ac4     AC-4
";
    let codecs = parse_audio_codecs(sample);
    let set = &codecs.lossless;
    assert!(set.contains("flac"));
    assert!(set.contains("truehd"));
    assert!(set.contains("dts"));
    assert!(!set.contains("aac"));
    assert!(!set.contains("ffv1"));

    let decodable = &codecs.decodable;
    assert!(decodable.contains("aac") && decodable.contains("dts"));
    assert!(!decodable.contains("ac4") && !decodable.contains("ffv1") && !decodable.contains("="));
}

#[test]
fn a_codec_rule_keyed_by_codec_or_format_is_known_and_a_typo_is_not() {
    let decodable: HashSet<String> = ["eac3", "dts", "pcm_s16le", "tta"]
        .into_iter()
        .map(String::from)
        .collect();
    let keys: Vec<String> = [
        "eac3",
        "Dolby Digital Plus Atmos",
        "DTS:X",
        "PCM",
        "TTA",
        "ac-3",
        "Dolby Digital Plus atmos",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(
        unknown_codec_rules(&keys, &decodable),
        ["ac-3", "Dolby Digital Plus atmos"]
    );
}

#[test]
fn the_encoder_list_holds_audio_encoders_and_no_legend_rows() {
    let stdout = concat!(
        "Encoders:\n",
        " V..... = Video\n",
        " A..... = Audio\n",
        " ------\n",
        " V....D libx264              libx264 H.264\n",
        " A....D libopus              libopus Opus (codec opus)\n",
        " A....D flac                 FLAC (Free Lossless Audio Codec)\n",
    );
    let set = parse_audio_encoders(stdout);
    assert!(set.contains("libopus") && set.contains("flac"));
    assert!(!set.contains("libx264"));
    assert!(!set.contains("=") && !set.contains("libopu"));
}

#[test]
fn every_source_channel_gets_a_place_in_the_opus_layout() {
    let target = |layout: &str, channels: u32| opus_layout(Some(layout), Some(channels));
    assert_eq!(
        target("stereo", 2),
        ("stereo", "aformat=channel_layouts=stereo".to_string())
    );
    assert_eq!(
        target("5.1(side)", 6).1,
        "channelmap=map=FL-FL|FR-FR|FC-FC|LFE-LFE|SL-BL|SR-BR,aformat=channel_layouts=5.1"
    );
    assert_eq!(target("5.0", 5).0, "5.0");
    assert_eq!(target("6.1", 7).0, "6.1");
    assert_eq!(target("7.1", 8).0, "7.1");
    assert_eq!(
        target("2.1", 3),
        ("5.1", "aformat=channel_layouts=5.1".to_string())
    );
    assert_eq!(target("4.0", 4).0, "6.1");
    assert_eq!(
        target("quad(side)", 4).1,
        "channelmap=map=FL-FL|FR-FR|SL-BL|SR-BR,aformat=channel_layouts=quad"
    );
    assert_eq!(
        target("hexagonal", 6).1,
        "channelmap=map=FL-FL|FR-FR|FC-FC|BL-SL|BR-SR|BC-BC,aformat=channel_layouts=6.1"
    );
    assert_eq!(target("6.1(back)", 7).0, "6.1");
    assert_eq!(
        target("4 channels (FL+FR+LFE+BC)", 4),
        ("6.1", "aformat=channel_layouts=6.1".to_string())
    );
    assert_eq!(target("2 channels (FC+LFE)", 2).0, "5.1");
    assert_eq!(
        target("5 channels (FL+FR+LFE+SL+SR)", 5).1,
        "channelmap=map=FL-FL|FR-FR|LFE-LFE|SL-BL|SR-BR,aformat=channel_layouts=5.1"
    );
    assert_eq!(
        target("downmix", 2).1,
        "channelmap=map=DL-FL|DR-FR,aformat=channel_layouts=stereo"
    );
    assert_eq!(
        target("binaural", 2).1,
        "channelmap=map=BIL-FL|BIR-FR,aformat=channel_layouts=stereo"
    );
}

#[test]
fn a_layout_without_a_place_for_every_channel_keeps_the_channel_count() {
    assert_eq!(
        opus_layout(Some("7.1(wide)"), Some(8)),
        ("7.1", "aformat=channel_layouts=7.1".to_string())
    );
    assert_eq!(opus_layout(Some("octagonal"), Some(8)).0, "7.1");
    assert_eq!(opus_layout(Some("6.0(front)"), Some(6)).0, "5.1");
    assert_eq!(opus_layout(Some("6 channels"), Some(6)).0, "5.1");
    assert_eq!(opus_layout(None, Some(1)).0, "mono");
}

#[test]
fn channels_swresample_would_drop_are_mixed_into_their_place_first() {
    assert_eq!(
        opus_layout(Some("8 channels (FL+FR+FC+LFE+SL+SR+WL+WR)"), Some(8)).1,
        "aformat=sample_fmts=fltp,pan=FL+FR+FC+LFE+SL+SR|FL=FL+0.7071*WL|FR=FR+0.7071*WR\
             |FC=FC|LFE=LFE|SL=SL|SR=SR,aformat=channel_layouts=7.1"
    );
    assert_eq!(
        opus_layout(Some("8 channels (FL+FR+FC+LFE+BL+BR+SDL+SDR)"), Some(8)).1,
        "aformat=sample_fmts=fltp,pan=FL+FR+FC+LFE+BL+BR|FL=FL|FR=FR|FC=FC|LFE=LFE\
             |BL=BL+0.7071*SDL|BR=BR+0.7071*SDR,aformat=channel_layouts=7.1"
    );
}

#[test]
fn channels_swresample_places_in_a_downmix_itself_are_left_to_it() {
    for (layout, channels) in [
        ("cube", 8),
        ("7.1(wide)", 8),
        ("8 channels (FL+FR+FC+LFE+BC+SL+SR+TBC)", 8),
        ("8 channels (FL+FR+FC+LFE+SL+SR+TSL+TSR)", 8),
        ("7 channels (FL+FR+FC+LFE+SL+SR+TC)", 7),
        ("7 channels (FL+FR+FC+LFE+SL+SR+TFC)", 7),
        ("8 channels (FL+FR+LFE+BL+BR+SL+SR+LFE2)", 8),
        ("7 channels (FL+FR+FC+LFE+SL+SR+BFC)", 7),
        ("8 channels (FL+FR+FC+LFE+SL+SR+BFL+BFR)", 8),
    ] {
        let (name, filter) = opus_layout(Some(layout), Some(channels));
        assert_eq!(
            filter,
            format!("aformat=channel_layouts={name}"),
            "{layout}"
        );
    }
}

#[test]
fn only_packets_mostly_inside_the_skipped_samples_are_dropped() {
    let aac = |n: usize| std::iter::repeat_n(Some(1024.0), n);
    assert_eq!(whole_packets_within(1024.0, aac(10)), 1);
    assert_eq!(whole_packets_within(19136.0, aac(40)), 19);
    assert_eq!(whole_packets_within(18900.0, aac(40)), 18);
    assert_eq!(whole_packets_within(300.0, aac(40)), 0);
    assert_eq!(
        whole_packets_within(5000.0, [Some(1024.0), None, Some(1024.0)].into_iter()),
        1
    );
}

#[test]
fn samples_without_a_matroska_codec_id_keep_their_depth() {
    let track = |fmt: &str, bits: u32| AudioTrack {
        audio_index: 0,
        stream_index: 0,
        codec_name: "pcm_bluray".into(),
        profile: None,
        channels: Some(2),
        channel_layout: None,
        sample_rate: 48000,
        bits_per_raw_sample: bits,
        sample_fmt: fmt.into(),
        initial_padding: 0,
        stream_id: None,
        language: None,
        title: None,
        bit_rate: None,
        disposition: crate::title::Disposition::default(),
    };
    assert_eq!(pcm_codec(&track("s16", 16)), "pcm_s16le");
    assert_eq!(pcm_codec(&track("s16", 0)), "pcm_s16le");
    assert_eq!(pcm_codec(&track("s32", 20)), "pcm_s24le");
    assert_eq!(pcm_codec(&track("s32", 24)), "pcm_s24le");
    assert_eq!(pcm_codec(&track("s32", 0)), "pcm_s32le");
    assert_eq!(pcm_codec(&track("fltp", 0)), "pcm_f32le");
}

#[test]
fn the_plan_names_each_track_by_its_source_index_its_layout_and_a_differing_layout_written() {
    let track = |audio_index, layout: Option<&str>, channels, action| PlannedTrack {
        audio_index,
        codec_name: "flac".into(),
        profile: None,
        channels: Some(channels),
        channel_layout: layout.map(str::to_owned),
        sample_rate: 48000,
        bits_per_raw_sample: 16,
        bit_rate: None,
        language: Some("eng".into()),
        title: None,
        named: None,
        lossless: true,
        action,
    };
    let encode = |codec: &str, bitrate: Option<&str>, name| Action::Encode {
        codec: codec.into(),
        bitrate: bitrate.map(str::to_owned),
        options: vec![],
        layout: Some((name, String::new())),
        written: written(name),
    };
    let plan = AudioPlan {
        tracks: vec![
            track(3, Some("2.1"), 3, encode("libopus", Some("320k"), "5.1")),
            track(
                4,
                Some("7.1(wide)"),
                8,
                encode("libopus", Some("512k"), "7.1"),
            ),
            track(
                5,
                Some("stereo"),
                2,
                encode("libopus", Some("192k"), "stereo"),
            ),
            track(6, Some("5.1(side)"), 6, encode("flac", None, "5.1")),
            track(7, None, 6, Action::Copy { preroll: 0 }),
            track(8, Some("7.1"), 8, eac3_to("5.1(side)", 6)),
            track(9, Some("5.1(side)"), 6, eac3_to("5.1(side)", 6)),
            track(
                10,
                None,
                6,
                Action::Encode {
                    codec: "flac".into(),
                    bitrate: None,
                    options: vec![],
                    layout: None,
                    written: Written {
                        layout: Some("5.1".into()),
                        channels: Some(6),
                    },
                },
            ),
        ],
        probe: &[],
        stem: "test".into(),
    };
    assert_eq!(
        plan.summary_lines(),
        [
            "track 3: eng flac 2.1 (lossless) -> Opus 320k as 5.1",
            "track 4: eng flac 7.1(wide) (lossless) -> Opus 512k as 7.1",
            "track 5: eng flac stereo (lossless) -> Opus 192k",
            "track 6: eng flac 5.1(side) (lossless) -> FLAC",
            "track 7: eng flac 5.1 (lossless) -> copy",
            "track 8: eng flac 7.1 (lossless) -> E-AC-3 640k as 5.1",
            "track 9: eng flac 5.1(side) (lossless) -> E-AC-3 640k",
            "track 10: eng flac 5.1 (lossless) -> FLAC",
        ]
    );
}

#[test]
fn only_a_probe_that_would_clear_on_its_own_stops_the_job() {
    let transient =
        || Err::<(), _>(anyhow::anyhow!("ffprobe was killed").context(crate::job::Transient));
    assert!(lenient(transient(), "test", "keeping mkvmerge's track flags").is_err());
    assert!(
        lenient(
            Err::<(), _>(anyhow::anyhow!("ffprobe exited with 1")),
            "test",
            "keeping mkvmerge's track flags"
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(lenient(Ok(3), "test", "unused").unwrap(), Some(3));
}

#[test]
fn codec_marker_is_not_stacked_on_reencode() {
    assert_eq!(
        strip_codec_marker("Deutsch DD 5.1 (Opus)", "Opus"),
        "Deutsch DD 5.1"
    );
    assert_eq!(
        strip_codec_marker("Deutsch DD 5.1", "Opus"),
        "Deutsch DD 5.1"
    );
    assert_eq!(
        strip_codec_marker("Kommentar (Regie)", "Opus"),
        "Kommentar (Regie)"
    );
    assert_eq!(strip_codec_marker("(Opus)", "Opus"), "");
}

#[test]
fn a_codec_marker_among_other_words_in_parentheses_is_taken_out_alone() {
    assert_eq!(
        strip_codec_marker("Deutsch DD 5.1 (Opus, Commentary)", "Opus"),
        "Deutsch DD 5.1 (Commentary)"
    );
    assert_eq!(
        strip_codec_marker("Deutsch DD 5.1 (Commentary, Opus)", "Opus"),
        "Deutsch DD 5.1 (Commentary)"
    );
    assert_eq!(
        strip_codec_marker("(Opus, Commentary)", "Opus"),
        "(Commentary)"
    );
    assert_eq!(
        strip_codec_marker("Deutsch (Opus Mix, Commentary)", "Opus"),
        "Deutsch (Opus Mix, Commentary)"
    );
    assert_eq!(
        strip_codec_marker("Dolby TrueHD 7.1 (E-AC-3 5.1, Commentary)", "E-AC-3"),
        "Dolby TrueHD 7.1 (Commentary)"
    );
    assert_eq!(
        strip_codec_marker("PCM 7.1.4 (Vorbis 12 channels)", "Vorbis"),
        "PCM 7.1.4"
    );
    assert_eq!(
        strip_codec_marker("Dolby Digital (AC3 5.1)", "AC3"),
        "Dolby Digital (AC3 5.1)",
        "a release title names the layout it has"
    );
    assert_eq!(
        strip_codec_marker("Dolby Digital 5.1 (AC3 5.1)", "AC3"),
        "Dolby Digital 5.1 (AC3 5.1)"
    );
    assert_eq!(
        strip_codec_marker("Deutsch (Opus 5.1 Mix)", "Opus"),
        "Deutsch (Opus 5.1 Mix)"
    );
    assert_eq!(
        encoded_title(Some("Deutsch (Opus, Commentary)"), "Opus"),
        "Deutsch (Commentary) (Opus)"
    );
}

#[test]
fn a_title_that_is_only_the_codec_name_is_not_doubled() {
    assert_eq!(encoded_title(Some("AAC"), "AAC"), "AAC");
    assert_eq!(encoded_title(Some("aac"), "AAC"), "AAC");
    assert_eq!(encoded_title(Some("English"), "AAC"), "English (AAC)");
    assert_eq!(encoded_title(Some("AC3"), "Opus"), "AC3 (Opus)");
    assert_eq!(encoded_title(None, "Opus"), "Opus");
}

fn source_track(codec: &str, layout: &str, title: Option<&str>) -> AudioTrack {
    AudioTrack {
        audio_index: 0,
        stream_index: 1,
        codec_name: codec.into(),
        profile: None,
        channels: Some(6),
        channel_layout: Some(layout.into()),
        sample_rate: 48000,
        bits_per_raw_sample: 0,
        sample_fmt: "fltp".into(),
        initial_padding: 0,
        stream_id: None,
        language: Some("eng".into()),
        title: title.map(str::to_owned),
        bit_rate: Some(448_000),
        disposition: crate::title::Disposition::default(),
    }
}

fn written(layout: &str) -> Written {
    Written {
        layout: Some(layout.into()),
        channels: OPUS_LAYOUTS
            .iter()
            .find(|(n, _)| *n == layout)
            .map(|(_, c)| c.len() as u32),
    }
}

fn opus_to(layout: &'static str) -> Action {
    Action::Encode {
        codec: "libopus".into(),
        bitrate: Some("320k".into()),
        options: vec![("compression_level".into(), "10".into())],
        layout: Some((layout, String::new())),
        written: written(layout),
    }
}

fn eac3_to(layout: &str, channels: u32) -> Action {
    Action::Encode {
        codec: "eac3".into(),
        bitrate: Some("640k".into()),
        options: vec![],
        layout: None,
        written: Written {
            layout: Some(layout.into()),
            channels: Some(channels),
        },
    }
}

#[test]
fn a_title_template_names_copied_and_encoded_tracks_alike() {
    let template = crate::title::DEFAULT_AUDIO;
    let eac3 = source_track("eac3", "5.1(side)", Some("English"));
    let copy = Action::Copy { preroll: 0 };
    assert_eq!(
        track_title(template, &eac3, &copy),
        "Dolby Digital Plus 5.1"
    );
    assert_eq!(
        track_title(template, &eac3, &opus_to("5.1")),
        "Dolby Digital Plus 5.1 (Opus)"
    );
    let narrow = source_track("truehd", "2.1", None);
    assert_eq!(
        track_title(template, &narrow, &opus_to("5.1")),
        "Dolby TrueHD 2.1 (Opus 5.1)",
        "the source layout, and the one written where it differs"
    );
    let mut unlaid = source_track("pcm_s16le", "", None);
    unlaid.channel_layout = None;
    assert_eq!(
        track_title(template, &unlaid, &opus_to("5.1")),
        "PCM 5.1 (Opus)",
        "Matroska PCM has no layout, and the encoder takes 5.1 for its 6 channels"
    );
    assert_eq!(
        track_title(template, &unlaid, &eac3_to("5.1(side)", 6)),
        "PCM 5.1 (E-AC-3)"
    );
    let wide = source_track("truehd", "7.1", None);
    assert_eq!(
        track_title(template, &wide, &eac3_to("5.1(side)", 6)),
        "Dolby TrueHD 7.1 (E-AC-3 5.1)"
    );
    assert_eq!(
        track_title(template, &eac3, &eac3_to("5.1(side)", 6)),
        "Dolby Digital Plus 5.1 (E-AC-3)"
    );
    let marked = source_track("eac3", "5.1", Some(" English (Opus) "));
    assert_eq!(
        track_title("{title} ({codec})", &marked, &opus_to("5.1")),
        "English (Opus)"
    );
    assert_eq!(
        track_title("{title} ({codec})", &marked, &copy),
        "English (Opus)"
    );
    assert_eq!(track_title("{codec}", &eac3, &copy), "");
}

#[test]
fn only_the_tracks_avet_encodes_get_provenance_tags() {
    let planned = |audio_index, action| PlannedTrack {
        audio_index,
        codec_name: "eac3".into(),
        profile: None,
        channels: Some(6),
        channel_layout: Some("5.1(side)".into()),
        sample_rate: 48000,
        bits_per_raw_sample: 0,
        bit_rate: Some(448_000),
        language: None,
        title: None,
        named: None,
        lossless: false,
        action,
    };
    let plan = AudioPlan {
        tracks: vec![
            planned(0, Action::Copy { preroll: 0 }),
            planned(1, Action::FromSource { id: 4 }),
            planned(2, Action::Pcm { codec: "pcm_s16le" }),
            planned(3, opus_to("5.1")),
        ],
        probe: &[],
        stem: "test".into(),
    };
    let tags = plan.provenance("Film & Co.mkv");
    assert_eq!(tags.len(), 1);
    let (tid, tags) = &tags[0];
    assert_eq!(*tid, 2, "the third track ffmpeg extracts");
    assert_eq!(
        tags.encoder,
        format!(
            "avet {}, {}",
            crate::VERSION,
            crate::provenance::audio_encoder("libopus")
        )
    );
    assert!(tags.encoder.contains(", libopus 1."), "{}", tags.encoder);
    assert_eq!(tags.settings, "320 kb/s / compression_level=10 / 5.1");
    assert_eq!(tags.source, "E-AC-3 5.1, 448 kb/s, 48 kHz / Film & Co.mkv");
    assert!(tags.quality.is_none());
}

#[test]
fn the_settings_tag_names_the_layout_written_and_the_source_tag_the_source_one() {
    let plan = AudioPlan {
        tracks: vec![PlannedTrack {
            audio_index: 0,
            codec_name: "truehd".into(),
            profile: None,
            channels: Some(8),
            channel_layout: Some("7.1".into()),
            sample_rate: 48000,
            bits_per_raw_sample: 24,
            bit_rate: None,
            language: None,
            title: None,
            named: None,
            lossless: true,
            action: eac3_to("5.1(side)", 6),
        }],
        probe: &[],
        stem: "test".into(),
    };
    let tags = plan.provenance("film.mkv");
    assert_eq!(tags[0].1.settings, "640 kb/s / 5.1");
    assert_eq!(tags[0].1.source, "TrueHD 7.1, 48 kHz / film.mkv");
}

#[test]
fn template_titles_reach_the_track_ids_mkvmerge_reads() {
    let planned = |audio_index, action, named: &str| PlannedTrack {
        audio_index,
        codec_name: "eac3".into(),
        profile: None,
        channels: Some(6),
        channel_layout: None,
        sample_rate: 48000,
        bits_per_raw_sample: 0,
        bit_rate: None,
        language: None,
        title: None,
        named: Some(named.into()),
        lossless: false,
        action,
    };
    let plan = AudioPlan {
        tracks: vec![
            planned(0, opus_to("5.1"), "Dolby Digital Plus 5.1 (Opus)"),
            planned(1, Action::FromSource { id: 4 }, "AAC 2.0"),
            planned(2, Action::Copy { preroll: 0 }, ""),
        ],
        probe: &[],
        stem: "test".into(),
    };
    let subtitles = crate::subtitle::SubtitlePlan {
        extract: vec![(0, None), (2, Some("srt"))],
        from_source: vec![(1, 9)],
        titles: HashMap::from([
            (0, "PGS".to_string()),
            (1, "SRT (Forced)".to_string()),
            (2, "SRT".to_string()),
        ]),
        keeps_ass: false,
    };
    let sources = Sources::new(&plan, &subtitles);
    let text = |options: &[OsString]| {
        options
            .iter()
            .map(|o| o.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        text(&sources.tracks_options),
        [
            "--track-name",
            "0:Dolby Digital Plus 5.1 (Opus)",
            "--track-name",
            "1:",
            "--track-name",
            "2:PGS",
            "--track-name",
            "3:SRT",
        ]
    );
    assert_eq!(
        text(&sources.source_options),
        [
            "--track-name",
            "4:AAC 2.0",
            "--track-name",
            "9:SRT (Forced)"
        ]
    );
    assert!(sources.video_options.is_empty());
}

#[test]
fn strip_leaves_out_the_title_the_global_tags_and_every_attachment_but_the_fonts() {
    let args = |strip: &[Strip], fonts: &[u64]| -> Vec<String> {
        strip_args(strip, fonts)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };
    assert!(args(&[], &[1]).is_empty());
    assert_eq!(args(&[Strip::Title], &[]), ["--title", ""]);
    assert_eq!(args(&[Strip::Tags], &[]), ["--no-global-tags"]);
    assert_eq!(args(&[Strip::Attachments], &[]), ["--no-attachments"]);
    assert_eq!(
        args(&[Strip::Attachments], &[1, 3]),
        ["--attachments", "1,3"]
    );
    assert_eq!(
        args(&[Strip::Tags, Strip::Title], &[]),
        ["--title", "", "--no-global-tags"]
    );
}

#[test]
fn fonts_are_the_attachments_mpv_loads_as_fonts() {
    assert!(is_font("font/ttf", "a.bin"));
    assert!(is_font("application/x-truetype-font", "a"));
    assert!(is_font("application/vnd.ms-opentype", "a"));
    assert!(is_font("application/octet-stream", "Arial.TTF"));
    assert!(is_font("application/octet-stream", "fonts.otc"));
    assert!(!is_font("image/jpeg", "cover.jpg"));
    assert!(!is_font("text/plain", "release.nfo"));
    assert!(!is_font("application/octet-stream", ".ttf"));
}
