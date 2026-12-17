use super::*;

fn packets(json: &str) -> Vec<Pkt> {
    serde_json::from_str::<Packets>(json).unwrap().packets
}

#[test]
fn the_size_cap_gives_up_on_a_partly_timestamped_source() {
    let ordered = packets(
        r#"{"packets": [{"size": "100", "pts": 3}, {"size": "10", "pts": 1}, {"size": "1", "pts": 2}]}"#,
    );
    assert_eq!(cumulative_packet_bytes(&ordered).unwrap(), [0, 10, 11, 111]);

    // No timestamps anywhere: decode order is all there is, and it is kept.
    let none = packets(r#"{"packets": [{"size": "100"}, {"size": "10"}]}"#);
    assert_eq!(cumulative_packet_bytes(&none).unwrap(), [0, 100, 110]);

    let mixed = packets(r#"{"packets": [{"size": "100"}, {"size": "10", "pts": 90000}]}"#);
    assert_eq!(cumulative_packet_bytes(&mixed), None);
}

#[test]
fn a_few_packets_without_a_time_keep_their_decode_position_and_the_size_cap() {
    let few = packets(
        r#"{"packets": [{"size": "1", "pts": 0}, {"size": "2"}, {"size": "4", "pts": 30},
                            {"size": "8", "pts": 10}, {"size": "16", "pts": 20}]}"#,
    );
    assert_eq!(
        cumulative_packet_bytes(&few).unwrap(),
        [0, 1, 3, 11, 27, 31]
    );

    let most_missing =
        packets(r#"{"packets": [{"size": "1", "pts": 0}, {"size": "2"}, {"size": "4"}]}"#);
    assert_eq!(cumulative_packet_bytes(&most_missing), None);
}

#[test]
fn the_done_line_gives_both_sizes_the_share_and_the_time() {
    let details = ["encoded at 14.3 fps".to_string()];
    assert_eq!(
        done_summary(4_521_000_000, 1_210_000_000, 11_532, &details),
        "4.21 GB to 1.13 GB (27% of the source) in 3h12m, encoded at 14.3 fps"
    );
    assert_eq!(
        done_summary(150_000, 420_000, 7, &[]),
        "0.1 MB to 0.4 MB (280% of the source) in 7s"
    );
    assert_eq!(
        done_summary(0, 420_000, 725, &[]),
        "0.0 MB to 0.4 MB in 12m05s"
    );
    assert_eq!(
        [
            format_duration(0),
            format_duration(3600),
            format_duration(86_399)
        ],
        ["0s", "1h00m", "23h59m"]
    );
}

#[test]
fn the_tq_summary_spans_every_chunk_and_names_the_lowest_score() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("tq.json");
    // Chunk 2 was solved before tq.json kept the score.
    std::fs::write(&path, r#"{"00002": 38.0}"#).unwrap();
    let cache = CrfCache::load_or_create(&path).unwrap();
    cache.insert("00001", 24.25, 9.61).unwrap();
    cache.insert("00003", 31.0, 9.512).unwrap();
    cache.insert("00009", 70.0, 9.9).unwrap();

    let scenes = [scene(0, 0, 23), scene(1, 24, 47), scene(2, 48, 71)];
    assert_eq!(
        tq_summary(&cache, &scenes).as_deref(),
        Some("crf 24.25-38 (median 31), lowest JOD 9.512")
    );
    assert_eq!(
        tq_summary(&cache, &scenes[..1]).as_deref(),
        Some("crf 24.25, lowest JOD 9.610")
    );
    assert_eq!(tq_summary(&cache, &[scene(3, 72, 95)]), None);
}

#[test]
fn crop_is_normalized_before_anything_downstream_sees_it() {
    // Unrounded, the metric tool and the encoder compared frames a line apart.
    let (scale, crop, vf) = compute_output_params(
        1920,
        1080,
        None,
        Some("crop=1920:801:0:141"),
        None,
        None,
        PixelSubsampling::Yuv420,
        "t",
    );
    let crop = crop.expect("crop should survive normalization");
    assert_eq!((crop.w, crop.h, crop.x, crop.y), (1920, 800, 0, 140));
    assert_eq!(vf.as_deref(), Some("scale=1920:1080,crop=1920:800:0:140"));
    assert_eq!(scale, None);
}

fn source_video(json: &str) -> SourceVideo {
    SourceVideo::from_probe(serde_json::from_str(json).unwrap()).unwrap()
}

#[test]
fn b_frame_reordering_is_no_restart_and_a_join_back_in_time_is() {
    let frame_ms = 1000.0 / 24.0;
    let f = frame_ms / 1000.0;
    assert!(!times_restart(
        &[0.0, 3.0 * f, f, 2.0 * f, 6.0 * f, 4.0 * f, 5.0 * f],
        frame_ms
    ));
    assert!(!times_restart(
        &[0.0, 16.0 * f, f, 2.0 * f, 3.0 * f],
        frame_ms
    ));
    assert!(!times_restart(&[], frame_ms));
    assert!(times_restart(&[8.0, 8.04, 8.08, 1.4, 1.44], frame_ms));
}

#[test]
fn only_mpeg4_with_b_frames_and_transport_streams_with_repeated_times_decode_linearly() {
    let source = |container: &str, codec: &str, b_frames: u32| {
        source_video(&format!(
            r#"{{"streams": [{{"avg_frame_rate": "24/1", "codec_name": "{codec}", "has_b_frames": {b_frames}}}],
            "format": {{"format_name": "{container}"}}}}"#
        ))
    };
    let distinct = [0.0, 41.7, 83.3, 125.0];
    let repeated = [0.0, 41.7, 8333.3, 8333.33, 8375.0];
    let clean = ts_packets(&[("0.0", "K__"), ("0.125", "___"), ("0.042", "___")]);

    assert!(reads_linearly(&source("avi", "mpeg4", 1), &distinct, &[]));
    assert!(reads_linearly(
        &source("matroska,webm", "mpeg4", 1),
        &distinct,
        &[]
    ));
    assert!(reads_linearly(
        &source("mov,mp4,m4a,3gp,3g2,mj2", "mpeg4", 1),
        &distinct,
        &[]
    ));
    assert!(!reads_linearly(&source("avi", "mpeg4", 0), &distinct, &[]));
    assert!(!reads_linearly(
        &source("matroska,webm", "mpeg4", 0),
        &distinct,
        &[]
    ));
    assert!(!reads_linearly(&source("avi", "h264", 2), &distinct, &[]));
    assert!(reads_linearly(
        &source("mpegts", "h264", 2),
        &repeated,
        &clean
    ));
    assert!(!reads_linearly(
        &source("mpegts", "h264", 2),
        &distinct,
        &clean
    ));
    assert!(!reads_linearly(
        &source("matroska,webm", "h264", 2),
        &repeated,
        &[]
    ));
}

fn ts_packets(packets: &[(&str, &str)]) -> Vec<TsPacket> {
    packets
        .iter()
        .map(|(pts, flags)| TsPacket {
            pts_time: Some(pts.to_string()),
            flags: flags.to_string(),
        })
        .collect()
}

#[test]
fn a_transport_stream_opening_on_frames_the_decoder_drops_is_not_read_linearly() {
    let source = source_video(
        r#"{"streams": [{"avg_frame_rate": "24/1", "codec_name": "h264", "has_b_frames": 2}],
            "format": {"format_name": "mpegts"}}"#,
    );
    let repeated = [0.0, 41.7, 8333.3, 8333.33, 8375.0];

    let leading = ts_packets(&[("2.0", "K__"), ("1.958", "___"), ("2.125", "___")]);
    assert!(!reads_linearly(&source, &repeated, &leading));
    let mid_gop = ts_packets(&[("2.0", "___"), ("2.042", "K__"), ("2.083", "___")]);
    assert!(!reads_linearly(&source, &repeated, &mid_gop));
    let no_time = vec![TsPacket {
        pts_time: None,
        flags: "K__".to_string(),
    }];
    assert!(!reads_linearly(&source, &repeated, &no_time));
}

#[test]
fn stream_offsets_are_measured_from_the_container_start() {
    let ts = source_video(
        r#"{"streams": [{"avg_frame_rate": "25/1", "start_time": "1.721000"}],
            "format": {"format_name": "mpegts", "start_time": "1.400000"}}"#,
    );
    assert_eq!((ts.offset_ms, ts.matroska_start_ms), (321, 0));

    // mkvmerge keeps a Matroska source's own timeline, so its start has to be undone.
    let mkv = source_video(
        r#"{"streams": [{"avg_frame_rate": "24/1", "start_time": "5.300000"}],
            "format": {"format_name": "matroska,webm", "start_time": "5.000000"}}"#,
    );
    assert_eq!((mkv.offset_ms, mkv.matroska_start_ms), (300, 5000));

    let bare = source_video(r#"{"streams": [{"avg_frame_rate": "24000/1001"}]}"#);
    assert_eq!(
        (
            bare.fps_num,
            bare.fps_den,
            bare.offset_ms,
            bare.matroska_start_ms
        ),
        (24000, 1001, 0, 0)
    );
}

#[test]
fn a_source_without_an_average_frame_rate_takes_r_frame_rate() {
    let one_picture =
        source_video(r#"{"streams": [{"avg_frame_rate": "0/0", "r_frame_rate": "25/1"}]}"#);
    assert_eq!((one_picture.fps_num, one_picture.fps_den), (25, 1));
}

#[test]
fn aspect_and_rotation_become_mkvmerge_options() {
    let anamorphic = source_video(
        r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "64:45"}]}"#,
    );
    assert_eq!(
        anamorphic.display_args(720, 576, 0),
        ["--display-dimensions", "0:1024x576"]
    );
    assert_eq!(
        anamorphic.display_args(360, 288, 0),
        ["--display-dimensions", "0:512x288"]
    );

    let square =
        source_video(r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "1:1"}]}"#);
    assert!(square.display_args(1920, 1080, 0).is_empty());
    let unknown =
        source_video(r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "0:1"}]}"#);
    assert!(unknown.display_args(1920, 1080, 0).is_empty());

    assert_eq!(
        square.display_args(640, 360, -90),
        ["--projection-pose-roll", "0:-90"]
    );
}

#[test]
fn a_container_crop_is_the_picture_in_ffms2s_frame() {
    let cropped = source_video(
        r#"{"streams": [{"avg_frame_rate": "24/1", "side_data_list": [
            {"side_data_type": "Frame Cropping", "crop_top": 8, "crop_bottom": 12, "crop_left": 0, "crop_right": 2}]}]}"#,
    );
    assert_eq!(
        cropped.visible(640, 296),
        Crop {
            w: 638,
            h: 276,
            x: 0,
            y: 8
        }
    );
    assert_eq!(
        cropped.visible(10, 10),
        Crop {
            w: 10,
            h: 10,
            x: 0,
            y: 0
        }
    );

    let odd = source_video(
        r#"{"streams": [{"avg_frame_rate": "24/1", "side_data_list": [
            {"side_data_type": "Frame Cropping", "crop_top": 7, "crop_bottom": 76, "crop_left": 3, "crop_right": 0}]}]}"#,
    );
    assert_eq!(
        odd.visible(640, 360),
        Crop {
            w: 636,
            h: 276,
            x: 4,
            y: 8
        }
    );

    let plain = source_video(
        r#"{"streams": [{"avg_frame_rate": "24/1", "side_data_list": [{"rotation": 90}]}]}"#,
    );
    assert_eq!(
        plain.visible(640, 360),
        Crop {
            w: 640,
            h: 360,
            x: 0,
            y: 0
        }
    );
    assert_eq!(
        plain.visible(321, 181),
        Crop {
            w: 321,
            h: 181,
            x: 0,
            y: 0
        }
    );

    let sliver = source_video(
        r#"{"streams": [{"avg_frame_rate": "24/1", "side_data_list": [
            {"side_data_type": "Frame Cropping", "crop_top": 0, "crop_bottom": 0, "crop_left": 3, "crop_right": 6}]}]}"#,
    );
    assert_eq!(
        sliver.visible(10, 10),
        Crop {
            w: 10,
            h: 10,
            x: 0,
            y: 0
        }
    );
}

#[test]
fn an_untagged_hd_source_brought_below_651_lines_is_tagged_as_bt709() {
    let all = [
        "--color-primaries",
        "1",
        "--transfer-characteristics",
        "1",
        "--matrix-coefficients",
        "1",
    ];
    assert_eq!(untagged_hd_colors(&[], false, 720, 536), all);
    assert_eq!(untagged_hd_colors(&[], false, 1080, 480), all);
    assert!(untagged_hd_colors(&[], false, 1080, 800).is_empty());
    assert!(untagged_hd_colors(&[], false, 576, 432).is_empty());
    assert_eq!(untagged_hd_colors(&[], false, 651, 650), all);
    assert!(untagged_hd_colors(&[], false, 650, 480).is_empty());
    assert!(untagged_hd_colors(&[], false, 1080, 651).is_empty());
    assert!(untagged_hd_colors(&[], true, 1080, 480).is_empty());
    let matrix = ["--matrix-coefficients".to_string(), "5".to_string()];
    assert!(untagged_hd_colors(&matrix, false, 1080, 480).is_empty());
    let primaries = ["--color-primaries".to_string(), "9".to_string()];
    assert_eq!(untagged_hd_colors(&primaries, false, 1080, 480), all[2..]);
}

#[test]
fn an_odd_frame_size_loses_its_last_column_and_row_up_front() {
    let (scale, crop, vf) = compute_output_params(
        321,
        181,
        None,
        None,
        None,
        None,
        PixelSubsampling::Yuv420,
        "t",
    );
    assert_eq!(
        crop,
        Some(Crop {
            w: 320,
            h: 180,
            x: 0,
            y: 0
        })
    );
    assert_eq!(vf.as_deref(), Some("scale=321:181,crop=320:180:0:0"));
    assert_eq!(scale, None);

    assert_eq!(
        compute_output_params(
            320,
            180,
            None,
            None,
            None,
            None,
            PixelSubsampling::Yuv420,
            "t"
        )
        .1,
        None
    );
}

#[test]
fn crop_larger_than_the_source_is_dropped() {
    let (_, crop, vf) = compute_output_params(
        1280,
        720,
        None,
        Some("crop=1920:800:0:140"),
        None,
        None,
        PixelSubsampling::Yuv420,
        "t",
    );
    assert_eq!(crop, None);
    assert_eq!(vf, None);
}

#[test]
fn scale_applies_to_the_cropped_size_and_keeps_even_edges() {
    let (scale, crop, vf) = compute_output_params(
        1920,
        1080,
        None,
        Some("crop=1920:800:0:140"),
        Some(540),
        None,
        PixelSubsampling::Yuv420,
        "t",
    );
    assert_eq!(crop.map(|c| (c.w, c.h)), Some((1920, 800)));
    assert_eq!(scale, Some((960, 400)));
    assert_eq!(
        vf.as_deref(),
        Some("scale=1920:1080,crop=1920:800:0:140,scale=960:400")
    );

    let tff = Some(crate::interlace::FieldOrder::Tff);
    let (_, _, vf) = compute_output_params(
        720,
        576,
        None,
        Some("crop=704:576:8:0"),
        Some(288),
        tff,
        PixelSubsampling::Yuv420,
        "t",
    );
    assert_eq!(
        vf.as_deref(),
        Some(
            "scale=720:576,crop=704:576:8:0,bwdif=mode=send_frame:parity=tff:deint=all,scale=352:288"
        )
    );
}

#[test]
fn an_interlaced_crop_starts_on_the_next_whole_pair_of_chroma_rows_inside_it() {
    let tff = Some(crate::interlace::FieldOrder::Tff);
    let crop = |y, h, deinterlace| {
        compute_output_params(
            720,
            576,
            None,
            Some(&format!("crop=720:{h}:0:{y}")),
            None,
            deinterlace,
            PixelSubsampling::Yuv420,
            "t",
        )
        .1
        .map(|c| (c.y, c.h))
    };
    assert_eq!(crop(70, 436, tff), Some((72, 434)));
    assert_eq!(crop(72, 432, tff), Some((72, 432)));
    assert_eq!(crop(70, 436, None), Some((70, 436)));
    assert_eq!(crop(2, 572, tff), Some((4, 570)));
}

#[test]
fn an_interlaced_crop_without_vertically_subsampled_chroma_keeps_its_rows() {
    let tff = Some(crate::interlace::FieldOrder::Tff);
    for subsampling in [PixelSubsampling::Yuv422, PixelSubsampling::Yuv444] {
        let crop = compute_output_params(
            320,
            240,
            None,
            Some("crop=320:204:0:18"),
            None,
            tff,
            subsampling,
            "t",
        )
        .1
        .map(|c| (c.y, c.h));
        assert_eq!(crop, Some((18, 204)), "{subsampling:?}");
    }
}

#[test]
fn leading_frames_with_the_time_of_the_first_shown_one_are_counted() {
    assert_eq!(
        frames_before_first_shown(&[104.0, 104.0, 104.0, 146.0, 187.0], 104.0),
        2
    );
    assert_eq!(
        frames_before_first_shown(&[0.0, 41.0, 83.0, 125.0, 166.0], 125.0),
        3
    );
    assert_eq!(frames_before_first_shown(&[0.0, 41.0, 83.0], 0.0), 0);
}

#[test]
fn spans_match_within_two_frames_or_half_a_percent() {
    let frame_ms = 1000.0 / 24.0;
    assert!(spans_match(7_250.0 + 2.0 * frame_ms, 7_250.0, frame_ms));
    assert!(!spans_match(7_250.0 + 3.0 * frame_ms, 7_250.0, frame_ms));
    assert!(spans_match(100_490.0, 100_000.0, frame_ms));
    assert!(!spans_match(100_600.0, 100_000.0, frame_ms));
}

#[test]
fn leading_frames_stay_out_of_the_first_chunk_and_every_cut_moves() {
    let mut scenes = vec![scene(0, 0, 24), scene(1, 25, 99), scene(2, 100, 324)];
    shift_scenes(&mut scenes, 6);
    let bounds: Vec<(u64, u64)> = scenes
        .iter()
        .map(|s| (s.start_frame, s.end_frame))
        .collect();
    assert_eq!(bounds, [(6, 30), (31, 105), (106, 330)]);
}

#[test]
fn scale_above_the_source_height_is_not_an_upscale() {
    let (scale, _, vf) = compute_output_params(
        1280,
        720,
        None,
        None,
        Some(1080),
        None,
        PixelSubsampling::Yuv420,
        "t",
    );
    assert_eq!(scale, None);
    assert_eq!(vf, None);
}

#[test]
fn a_scale_reaches_the_target_height_exactly() {
    assert_eq!(fit_scale(3800, 2140, None, 1080), Some((1918, 1080)));
    assert_eq!(fit_scale(1420, 804, None, 480), Some((848, 480)));
    assert_eq!(fit_scale(240, 138, None, 88), Some((152, 88)));
    assert_eq!(fit_scale(1920, 1080, None, 721), Some((1280, 720)));
    for h in (66..=4320).step_by(2) {
        assert_eq!(
            fit_scale(h * 16 / 9, h, None, 64).map(|s| s.1),
            Some(64),
            "height {h}"
        );
    }
}

#[test]
fn a_picture_wider_than_16_9_fills_the_width_of_the_format() {
    assert_eq!(fit_scale(3840, 1600, None, 1080), Some((1920, 800)));
    assert_eq!(fit_scale(3840, 2076, None, 1080), Some((1920, 1038)));
    assert_eq!(fit_scale(3840, 2156, None, 1080), Some((1920, 1078)));
    assert_eq!(fit_scale(3840, 1600, None, 720), Some((1280, 534)));
    assert_eq!(fit_scale(2048, 858, None, 1080), Some((1920, 804)));
    assert_eq!(fit_scale(2560, 1080, None, 1080), Some((1920, 810)));
    assert_eq!(fit_scale(1920, 800, None, 1080), None);
    assert_eq!(fit_scale(3840, 4, None, 64), Some((114, 2)));
}

#[test]
fn a_picture_of_16_9_or_narrower_keeps_the_size_its_height_gives_it() {
    for th in (64..2160).step_by(2) {
        assert_eq!(
            fit_scale(3840, 2160, None, th).map(|s| s.1),
            Some(th),
            "target {th}"
        );
    }
    assert_eq!(fit_scale(160, 90, None, 64), Some((114, 64)));
    assert_eq!(fit_scale(2880, 2160, None, 1080), Some((1440, 1080)));
    assert_eq!(fit_scale(720, 576, Some((64, 45)), 480), Some((600, 480)));
    assert_eq!(fit_scale(3840, 2160, None, 2160), None);
}

#[test]
fn an_anamorphic_picture_counts_the_width_a_player_shows() {
    assert_eq!(fit_scale(720, 432, Some((64, 45)), 360), Some((450, 270)));
    assert_eq!(fit_scale(1440, 800, Some((4, 3)), 720), Some((960, 534)));
    assert_eq!(fit_scale(1440, 800, Some((4, 3)), 1080), None);
    assert_eq!(fit_scale(1440, 800, Some((0, 1)), 720), Some((1280, 712)));
}

fn scene(index: usize, start: u64, end: u64) -> SceneEntry {
    SceneEntry {
        index,
        start_frame: start,
        end_frame: end,
    }
}

#[test]
fn a_chunk_list_with_a_gap_is_refused_instead_of_encoded_short() {
    assert!(validate_scene_list(&[scene(0, 0, 99), scene(1, 100, 239)], 0, 240).is_ok());

    let gap = validate_scene_list(&[scene(0, 0, 99), scene(1, 120, 239)], 0, 240).unwrap_err();
    assert!(
        format!("{gap:#}").contains("gap or an overlap"),
        "got: {gap:#}"
    );

    let overlap = validate_scene_list(&[scene(0, 0, 99), scene(1, 90, 239)], 0, 240).unwrap_err();
    assert!(
        format!("{overlap:#}").contains("gap or an overlap"),
        "got: {overlap:#}"
    );

    assert!(validate_scene_list(&[scene(0, 1, 239)], 0, 240).is_err());
    assert!(validate_scene_list(&[scene(0, 0, 238)], 0, 240).is_err());
    assert!(validate_scene_list(&[scene(0, 0, 240)], 0, 240).is_err());
    assert!(validate_scene_list(&[], 0, 240).is_err());
}

#[test]
fn a_chunk_list_may_start_after_the_leading_frames_it_was_told_about() {
    assert!(validate_scene_list(&[scene(0, 6, 99), scene(1, 100, 239)], 6, 240).is_ok());
    assert!(validate_scene_list(&[scene(0, 6, 99), scene(1, 100, 239)], 0, 240).is_err());
    assert!(validate_scene_list(&[scene(0, 0, 99), scene(1, 100, 239)], 6, 240).is_err());
}

#[test]
fn only_timestamps_that_drift_from_the_frame_rate_are_kept() {
    // 23.976 fps in a millisecond timebase: rounding, not a variable rate.
    let cfr: Vec<f64> = (0..10_000)
        .map(|i| (i as f64 * 1001.0 / 24.0).round() + 80.0)
        .collect();
    assert_eq!(vfr_timestamps(&cfr, 24000, 1001, "t"), None);

    let vfr: Vec<f64> = (0..30)
        .map(|i| i as f64 * 1000.0 / 30.0)
        .chain((0..60).map(|i| 1000.0 + i as f64 * 1000.0 / 60.0))
        .map(|t| t + 500.0)
        .collect();
    let kept = vfr_timestamps(&vfr, 45, 1, "t").expect("variable rate not detected");
    assert_eq!(kept[0], 0.0);
    assert!((kept[30] - 1000.0).abs() < 1e-9);

    let mut backwards = vfr.clone();
    backwards.swap(40, 41);
    assert_eq!(vfr_timestamps(&backwards, 45, 1, "t"), None);
    assert_eq!(vfr_timestamps(&[], 24, 1, "t"), None);
}

#[test]
fn a_repeated_timestamp_is_raised_and_the_variable_rate_stays() {
    let mut vfr: Vec<f64> = (0..30)
        .map(|i| i as f64 * 1000.0 / 30.0)
        .chain((0..60).map(|i| 1000.0 + i as f64 * 1000.0 / 60.0))
        .collect();
    vfr[50] = vfr[49];
    let kept =
        vfr_timestamps(&vfr, 45, 1, "t").expect("a repeated value fell back to a constant rate");
    assert_eq!(kept.len(), vfr.len());
    assert_eq!(kept[50], vfr[49] + 1.0);
    assert_eq!(kept[51], vfr[51]);
    assert!(kept.windows(2).all(|w| w[1] > w[0]));
}

#[test]
fn a_run_of_repeats_pushes_on_only_as_far_as_it_has_to() {
    let ts = [0.0, 100.0, 100.0, 100.0, 101.5, 300.0, 400.0];
    assert_eq!(
        vfr_timestamps(&ts, 24, 1, "t").expect("variable rate not detected"),
        [0.0, 100.0, 101.0, 102.0, 103.0, 300.0, 400.0]
    );
}

/// Frame times in whole milliseconds, as Matroska stores them, from fields per frame at 60000/1001 fields.
fn shown_for(fields: impl IntoIterator<Item = u32>) -> Vec<f64> {
    let mut t = 0;
    let mut ts = Vec::new();
    for f in fields {
        ts.push((t as f64 * 1001.0 / 60.0).round());
        t += f;
    }
    ts
}

fn pulldown(frames: usize) -> impl Iterator<Item = u32> {
    [3, 2].into_iter().cycle().take(frames)
}

#[test]
fn soft_telecine_film_plays_at_23_976_fps() {
    let ts = shown_for(pulldown(240));
    let runs = pulldown_runs(&ts);
    assert_eq!(runs, [(0, 238)]);
    assert_eq!(film_rate(&ts, &runs), Some((24000, 1001)));

    let at_60: Vec<f64> = shown_for(pulldown(240))
        .iter()
        .map(|t| t * 1000.0 / 1001.0)
        .collect();
    assert_eq!(film_rate(&at_60, &pulldown_runs(&at_60)), Some((24, 1)));
}

#[test]
fn film_between_video_gets_even_times_and_the_video_keeps_its_own() {
    let ts = shown_for([2; 30].into_iter().chain(pulldown(101)).chain([2; 60]));
    let runs = pulldown_runs(&ts);
    assert_eq!(runs, [(30, 130)]);
    assert_eq!(film_rate(&ts, &runs), None);

    let mut even = ts.clone();
    even_out(&mut even, &runs);
    assert_eq!(even[..=30], ts[..=30]);
    assert_eq!(even[131..], ts[131..]);
    let film = (ts[131] - ts[30]) / 101.0;
    assert!((film - 1001.0 / 24.0).abs() < 0.2, "{film}");
    assert!(
        even[30..=131]
            .windows(2)
            .all(|w| (w[1] - w[0] - film).abs() < 1e-9)
    );
}

#[test]
fn a_run_starts_and_ends_on_three_fields_and_needs_eight_frames() {
    let ts = shown_for(
        [2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2]
            .into_iter()
            .chain([2; 10])
            .chain([3, 2, 3, 2, 3, 2])
            .chain([2; 10]),
    );
    assert_eq!(pulldown_runs(&ts), [(1, 9)]);
}

#[test]
fn steady_and_variable_rates_without_the_pattern_are_no_pulldown() {
    let ntsc: Vec<f64> = (0..500)
        .map(|i| (i as f64 * 1001.0 / 24.0).round())
        .collect();
    let field_rate = shown_for([2; 500]);
    let doubled = shown_for([1; 100].into_iter().chain([2; 100]));
    let dropped = shown_for([2; 50].into_iter().chain([4]).chain([2; 50]));
    for ts in [ntsc, field_rate, doubled, dropped] {
        assert!(pulldown_runs(&ts).is_empty());
    }
}

#[test]
fn scene_detection_brings_a_frame_of_another_size_to_the_source_size_before_cropping() {
    let (_, _, vf) = compute_output_params(
        640,
        360,
        None,
        Some("crop=640:272:0:44"),
        None,
        None,
        PixelSubsampling::Yuv420,
        "t",
    );
    assert_eq!(vf.as_deref(), Some("scale=640:360,crop=640:272:0:44"));
}
