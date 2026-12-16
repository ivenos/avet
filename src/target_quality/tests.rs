use super::*;

fn p(crf: f64, jod: f64, size_pct: f64) -> Probe {
    Probe {
        crf,
        jod,
        cambi: None,
        size_pct,
    }
}

fn pc(crf: f64, jod: f64, score: f64, diff: f64) -> Probe {
    Probe {
        crf,
        jod,
        cambi: Some(Cambi { score, diff }),
        size_pct: 50.0,
    }
}

fn jod(jod: f64) -> Floor {
    Floor {
        jod,
        max_cambi: None,
        max_cambi_diff: None,
    }
}

fn cambi(max_cambi: Option<f64>, max_cambi_diff: Option<f64>) -> Floor {
    Floor {
        jod: 9.5,
        max_cambi,
        max_cambi_diff,
    }
}

#[test]
fn a_gpu_that_breaks_mid_job_is_retried_and_a_bad_file_is_not() {
    use std::os::unix::process::ExitStatusExt;
    let (aborted, exit1) = (
        std::process::ExitStatus::from_raw(6),
        std::process::ExitStatus::from_raw(1 << 8),
    );
    let transient = |status, stderr| {
        gpu_error("FFVship", status, stderr)
            .downcast_ref::<crate::job::Transient>()
            .is_some()
    };

    assert!(transient(
        exit1,
        "VshipException\nInternalError: A GPU Call failed inside Vship. This may be due to a bad environment but is likely due to a bug in Vship.\n - At line 923 of src/Vulkan/butter/../util/vulkanHelper.hpp\nDetail: failed to create vulkan instance!\n"
    ));
    assert!(transient(
        exit1,
        "VshipException\nBadDeviceArgument: Vship received a bad gpu_id argument either you specified a number >= to your gpu count, either it was negative\n - At line 184 of src/Vulkan/butter/../util/vulkanDeviceManager.hpp\n"
    ));
    assert!(transient(
        aborted,
        "VshipException\nOutOfVRAM: Vship was not able to perform GPU memory allocation. (Advice) Reduce or Set numStream argument\n - At line 43 of csf.hpp\n\nAssertion failed!\nMessage    : Failed to initialize GPU Worker"
    ));
    assert!(transient(
        aborted,
        "Assertion failed!\nMessage    : Pinned buffer allocation failed in allocate_external_rgb_buffer"
    ));

    assert!(!transient(
        aborted,
        "VshipException\nBadDisplayModel: Vship was not able to find a corresponding model as specified.\n - At line 1 of x.hpp\nDetail: Display Unset, wrong display name?\n\nAssertion failed!\nMessage    : Failed to initialize GPU Worker"
    ));
    assert!(!transient(
        aborted,
        "VshipException\nBadJson: Vship failed to parse the json\nDetail: OutOfVRAM: not a type here"
    ));
    assert!(!transient(
        aborted,
        "Assertion failed!\nExpression : indexer != nullptr\nMessage    : FFMS2: Failed to create indexer for file [nope.ivf] - Can't open 'nope.ivf'"
    ));
    assert!(!transient(
        exit1,
        "Error: could not open the distorted file"
    ));
}

#[test]
fn display_model_follows_the_signaled_transfer() {
    let args = |t: &str| vec!["--transfer-characteristics".to_string(), t.to_string()];

    assert_eq!(
        display_model_for(3840, 2160, (3840, 2160), &args("16")).describe(),
        "3840x2160 HDR"
    );
    assert_eq!(
        display_model_for(3840, 2160, (3840, 2160), &args("18")).describe(),
        "3840x2160 HDR"
    );
    assert_eq!(
        display_model_for(1280, 720, (1280, 720), &args("18")).describe(),
        "1280x720 HDR"
    );

    // An SDR source signals bt709; an HDR display costs it ~2.5 JOD.
    assert_eq!(
        display_model_for(1920, 1080, (1920, 1080), &args("1")).describe(),
        "1920x1080 SDR"
    );
    assert_eq!(
        display_model_for(3840, 2160, (3840, 2160), &[]).describe(),
        "3840x2160 SDR"
    );
}

#[test]
fn the_display_config_carries_the_comparison_resolution() {
    let pq = vec!["--transfer-characteristics".to_string(), "16".to_string()];

    // Vship reads pixels-per-degree off the model, so this is what fixes the reading.
    let hdr = display_model_for(1920, 1080, (1920, 1080), &pq).config_json();
    assert!(hdr.contains("\"resolution\":[1920,1080]"), "{hdr}");
    assert!(hdr.contains("\"colorspace\":\"HDR\""), "{hdr}");
    assert!(hdr.contains("\"max_luminance\":1500"), "{hdr}");
    assert!(
        hdr.starts_with(&format!("{{\"{}\":", DisplayModel::KEY)),
        "{hdr}"
    );

    let sdr = display_model_for(3840, 2160, (3840, 2160), &[]).config_json();
    assert!(sdr.contains("\"resolution\":[3840,2160]"), "{sdr}");
    assert!(sdr.contains("\"colorspace\":\"sRGB\""), "{sdr}");
    assert!(sdr.contains("\"max_luminance\":200"), "{sdr}");

    // Vship errors out on a model that is missing any of these.
    for key in [
        "viewing_distance_meters",
        "diagonal_size_inches",
        "contrast",
        "E_ambient",
    ] {
        assert!(sdr.contains(key), "{key} missing from {sdr}");
    }
    assert!(
        !sdr.contains('\n'),
        "the config goes through argv as one token"
    );
}

#[test]
fn sdr_is_scored_in_the_dark_room_of_the_hdr_display() {
    let pq = vec!["--transfer-characteristics".to_string(), "16".to_string()];
    for config in [
        display_model_for(1920, 1080, (1920, 1080), &pq).config_json(),
        display_model_for(1920, 1080, (1920, 1080), &[]).config_json(),
    ] {
        assert!(
            config.contains("\"contrast\":1000000,\"E_ambient\":10,"),
            "{config}"
        );
    }
}

#[test]
fn a_crop_keeps_the_pixels_of_the_uncropped_frame() {
    let pitch = |m: DisplayModel| m.diagonal_inches / f64::from(m.width).hypot(f64::from(m.height));
    let full = display_model_for(1920, 1080, (1920, 1080), &[]);
    assert!((full.diagonal_inches - 30.0).abs() < 1e-9);
    assert!(
        full.config_json()
            .contains("\"diagonal_size_inches\":30.000"),
        "{}",
        full.config_json()
    );

    for (w, h) in [(1920, 800), (1440, 1080), (1440, 800)] {
        let cropped = display_model_for(w, h, (1920, 1080), &[]);
        assert!((pitch(cropped) - pitch(full)).abs() < 1e-12, "{w}x{h}");
    }

    // The same picture without the bars a crop would have removed.
    for (w, h) in [(1440, 1080), (1920, 800)] {
        let native = display_model_for(w, h, (w, h), &[]);
        assert!((pitch(native) - pitch(full)).abs() < 1e-12, "{w}x{h}");
    }
}

#[test]
fn a_scaled_picture_fills_the_panel_as_the_source_did() {
    let source = display_model_for(3840, 1600, (3840, 2160), &[]);
    let scaled = source.scaled((1920, 800));
    assert!(
        scaled.config_json().contains("\"resolution\":[1920,800]"),
        "{}",
        scaled.config_json()
    );
    assert_eq!(scaled.diagonal_inches, source.diagonal_inches);
    assert_eq!(scaled.describe(), "1920x800 SDR");
}

#[test]
fn the_first_hardware_gpu_that_passes_is_chosen() {
    let all = |_: u32| true;
    let devices =
        list_gpus("GPU 0: NVIDIA GeForce RTX 5060 Ti\nGPU 1: llvmpipe (LLVM 22.1.7, 256 bits)\n");
    assert_eq!(first_usable(&devices, false, all).map(|g| g.id), Some(0));

    let devices = list_gpus("GPU 0: llvmpipe (LLVM 22.1.7)\nGPU 1: Intel Graphics\n");
    assert_eq!(first_usable(&devices, false, all).map(|g| g.id), Some(1));
    assert_eq!(first_usable(&devices, true, all).map(|g| g.id), Some(0));

    let devices = list_gpus(
        "GPU 0: Intel(R) HD Graphics 4600 (HSW GT2)\nGPU 1: AMD Radeon RX 7600 (RADV NAVI33)\n",
    );
    assert_eq!(
        first_usable(&devices, false, |id| id != 0).map(|g| g.id),
        Some(1)
    );
    assert!(first_usable(&devices, false, |_| false).is_none());

    let software = list_gpus("GPU 0: llvmpipe (LLVM 22.1.7)\n");
    assert_eq!(software.len(), 1);
    assert!(!software[0].hardware);
    assert!(first_usable(&software, false, all).is_none());
}

#[test]
fn a_metric_json_left_empty_or_cut_short_is_retried() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("m.json");
    for (text, transient) in [
        ("", true),
        ("[[9.9],[9.8", true),
        ("[[9.9],[9.8]]", false),
        ("{\"frames\": 1}", false),
    ] {
        std::fs::write(&path, text).unwrap();
        let res = read_metric_json(&path, "FFVship");
        assert_eq!(
            res.as_ref().err().is_some_and(crate::job::is_transient),
            transient,
            "{text:?}"
        );
    }
}

#[test]
fn a_score_file_a_tool_left_as_avet_created_it_is_retried() {
    let dir = tempfile::TempDir::new().unwrap();
    let json = dir.path().join("cvvdp.json");
    create_score_file(&json).unwrap();
    assert_eq!(std::fs::read(&json).unwrap().len(), 0);
    assert!(crate::job::is_transient(
        &read_metric_json(&json, "FFVship").unwrap_err()
    ));

    let missing_dir = create_score_file(&dir.path().join("gone/cvvdp.json")).unwrap_err();
    assert!(
        !crate::job::is_transient(&missing_dir),
        "got: {missing_dir:#}"
    );
}

#[test]
fn parse_cvvdp_takes_last_cumulative() {
    assert!((parse_cvvdp("[[9.95],[9.90],[9.83]]").unwrap() - 9.83).abs() < 1e-9);
    assert!(parse_cvvdp("[]").is_err());
}

/// As FFVship prints it, between its index and progress lines.
fn verbose(source: [&str; 5], encoded: [&str; 5]) -> String {
    let block = |r: [&str; 5]| {
        format!(
            "Source Size: 320x240\nSample Type: Uint8_t\nColor Family: {}\nRange: {}\nSubsampling (log): 1x1\nChroma Location: Left\n\
             YUV Matrix: {}\nTransfer Function: {}\nPrimaries: {}\n",
            r[0], r[1], r[2], r[3], r[4]
        )
    };
    format!(
        "Successfully read index from [src.ffindex]\n-------Source-Colorspace--------\n{}------Encoded-Colorspace--------\n{}[|||] 12/12",
        block(source),
        block(encoded)
    )
}

#[test]
fn ffvships_own_reading_of_the_two_files_is_what_is_compared() {
    let sdr = ["YUV", "Limited", "BT709", "BT709", "BT709"];
    let (source, encoded) = parse_readings(&verbose(sdr, sdr)).unwrap();
    assert!(source.same_picture(&encoded) && !source.hdr());
    assert_eq!(
        source.to_string(),
        "YUV Limited range, matrix BT709, transfer BT709, primaries BT709"
    );

    // A crop under 650 rows, read with the other matrix; full range lost on the way.
    for other in [
        ["YUV", "Limited", "BT470_BG", "BT470_BG", "BT470_BG"],
        ["YUV", "Full", "BT709", "BT709", "BT709"],
    ] {
        let (source, encoded) = parse_readings(&verbose(sdr, other)).unwrap();
        assert!(!source.same_picture(&encoded), "{other:?}");
    }

    let pq = ["YUV", "Limited", "BT2020_NCL", "PQ", "BT2020"];
    assert!(parse_readings(&verbose(pq, pq)).unwrap().0.hdr());
    assert!(
        parse_readings(&verbose(
            ["YUV", "Limited", "BT2020_NCL", "HLG", "BT2020"],
            pq
        ))
        .unwrap()
        .0
        .hdr()
    );

    let rgb = ["RGB", "Full", "RGB", "sRGB", "BT709"];
    let (source, encoded) = parse_readings(&verbose(
        rgb,
        ["YUV", "Limited", "BT470_BG", "sRGB", "BT709"],
    ))
    .unwrap();
    assert!(source.same_picture(&encoded));
    let (source, encoded) = parse_readings(&verbose(
        rgb,
        ["YUV", "Limited", "BT470_BG", "BT470_BG", "BT470_BG"],
    ))
    .unwrap();
    assert!(!source.same_picture(&encoded));

    assert_eq!(
        parse_readings("Successfully read index from [src.ffindex]\n[|||] 12/12"),
        None
    );
    assert_eq!(
        parse_readings("-------Source-Colorspace--------\nRange: Limited\n"),
        None
    );
}

#[test]
fn an_untagged_matrix_is_tagged_as_ffvship_guesses_it_from_the_source_height() {
    let matrix = |height| source_reading_tags(&[], height, false);
    assert_eq!(matrix(1080), [("--matrix-coefficients", "1")]);
    assert_eq!(matrix(651), [("--matrix-coefficients", "1")]);
    assert_eq!(matrix(650), [("--matrix-coefficients", "5")]);
    assert_eq!(matrix(576), [("--matrix-coefficients", "5")]);

    let tagged = ["--matrix-coefficients".to_string(), "9".to_string()];
    assert!(source_reading_tags(&tagged, 2160, false).is_empty());
    assert_eq!(
        source_reading_tags(&tagged, 2160, true),
        [
            ("--transfer-characteristics", "13"),
            ("--color-primaries", "1")
        ]
    );
}

#[test]
fn the_finished_chunk_is_measured_with_the_tags_its_probes_carried() {
    assert_eq!(
        av1_metadata_filter(&source_reading_tags(&[], 720, false)).as_deref(),
        Some("av1_metadata=matrix_coefficients=1")
    );
    assert_eq!(
        av1_metadata_filter(&source_reading_tags(&[], 480, true)).as_deref(),
        Some("av1_metadata=matrix_coefficients=5:transfer_characteristics=13:color_primaries=1")
    );
    assert_eq!(av1_metadata_filter(&[]), None);
}

#[test]
fn round_to_step_quarters_and_clamps() {
    assert_eq!(round_to_step(28.1, 14.0, 45.0), 28.0);
    assert_eq!(round_to_step(28.2, 14.0, 45.0), 28.25);
    assert_eq!(round_to_step(28.4, 14.0, 45.0), 28.5);
    assert_eq!(round_to_step(10.0, 14.0, 45.0), 14.0);
    assert_eq!(round_to_step(99.0, 14.0, 45.0), 45.0);
}

#[test]
fn chunk_size_pct_uses_actual_source_bytes() {
    let cum = [0u64, 100, 300, 600, 1000];
    assert_eq!(chunk_size_pct(300, &cum, 0, 2), 50.0);
    assert_eq!(chunk_size_pct(200, &cum, 3, 3), 50.0);
    assert_eq!(chunk_size_pct(300, &cum, 0, 99), 0.0);
    assert_eq!(chunk_size_pct(300, &[], 0, 2), 0.0);
}

#[test]
fn a_deinterlaced_chunk_is_measurable_only_against_a_reference() {
    let mut opts = EncodeOptions::default();
    assert!(measurable(&opts));
    opts.deinterlace = Some(crate::interlace::FieldOrder::Tff);
    assert!(!measurable(&opts));
    opts.scale = Some((320, 180));
    assert!(measurable(&opts));
    opts.scale = None;
    opts.mirror = Some(crate::ffms2::Mirror::Vertical);
    assert!(measurable(&opts));
}

#[test]
fn a_chunk_starting_in_the_last_64_frames_or_three_per_thread_is_near_the_end() {
    assert!(starts_near_end(936, 1000, 8));
    assert!(!starts_near_end(935, 1000, 8));
    assert!(starts_near_end(928, 1000, 24));
    assert!(!starts_near_end(927, 1000, 24));
    assert!(starts_near_end(0, 64, 1));
    assert!(!starts_near_end(0, 65, 1));
    assert!(starts_near_end(999, 1000, 0));
}

#[test]
fn only_a_scaled_mirrored_or_linearly_decoded_chunk_is_held_against_a_reference() {
    let deinterlaced = EncodeOptions {
        deinterlace: Some(crate::interlace::FieldOrder::Tff),
        ..Default::default()
    };
    assert!(!uses_reference(&EncodeOptions::default()));
    assert!(!uses_reference(&deinterlaced));
    assert!(uses_reference(&EncodeOptions {
        scale: Some((320, 180)),
        ..Default::default()
    }));
    assert!(uses_reference(&EncodeOptions {
        mirror: Some(crate::ffms2::Mirror::Horizontal),
        ..Default::default()
    }));
    assert!(uses_reference(&EncodeOptions {
        scale: Some((320, 180)),
        ..deinterlaced
    }));
    assert!(uses_reference(&EncodeOptions {
        linear_decode: true,
        ..Default::default()
    }));
}

#[test]
fn decide_picks_highest_crf_above_floor() {
    let pts = vec![
        p(30.0, 9.6, 50.0),
        p(32.0, 9.52, 45.0),
        p(36.0, 9.5, 40.0),
        p(40.0, 9.2, 35.0),
    ];
    let r = decide(&pts, &jod(9.5), 90.0, 14.0);
    assert_eq!(r.crf, 36.0);
    assert!(matches!(r.outcome, SolveOutcome::Met));
}

#[test]
fn decide_cap_binds_over_floor() {
    // floor CRF (20) is over the size cap; a higher CRF (25) is under it -> cap wins
    let pts = vec![p(20.0, 9.6, 120.0), p(25.0, 9.3, 80.0)];
    let r = decide(&pts, &jod(9.5), 90.0, 14.0);
    assert_eq!(r.crf, 25.0);
    assert!(matches!(r.outcome, SolveOutcome::CapBinding));
}

#[test]
fn decide_floor_unreachable_uses_best_quality() {
    // all below floor -> highest jod (crf 30)
    let pts = vec![p(30.0, 9.0, 50.0), p(35.0, 8.8, 40.0), p(40.0, 8.5, 30.0)];
    let r = decide(&pts, &jod(9.5), 90.0, 14.0);
    assert_eq!(r.crf, 30.0);
    assert!(matches!(r.outcome, SolveOutcome::FloorUnreachable));
}

#[test]
fn seed_uses_encoder_crf_when_present() {
    let mut config = Config {
        encoder: Some(crate::config::Encoder::SvtAv1),
        ..Default::default()
    };
    config
        .encoder_params
        .insert("crf".into(), toml::Value::Integer(28));
    assert_eq!(seed_crf(&config, 14.0, 45.0), 28.0);
    config
        .encoder_params
        .insert("crf".into(), toml::Value::Integer(60));
    assert_eq!(seed_crf(&config, 14.0, 45.0), 45.0);
    config.encoder_params.clear();
    assert_eq!(seed_crf(&config, 18.0, 44.0), 31.0);
}

#[test]
fn without_a_probe_holding_both_the_best_scored_one_under_the_cap_is_used() {
    let pts = vec![
        p(17.0, 9.6, 130.0),
        p(26.75, 9.428, 74.0),
        p(35.5, 9.487, 29.0),
    ];
    let r = decide(&pts, &jod(9.5), 90.0, 1.0);
    assert_eq!(r.crf, 35.5);
    assert!(matches!(r.outcome, SolveOutcome::CapBinding));
}

#[test]
fn decide_floor_unreachable_still_respects_the_cap() {
    // The best-quality probe is four times the size of the source.
    let pts = vec![p(1.0, 9.0, 398.0), p(20.0, 8.8, 120.0), p(35.0, 8.5, 60.0)];
    let r = decide(&pts, &jod(9.5), 90.0, 14.0);
    assert_eq!(r.crf, 35.0);
    assert!(matches!(r.outcome, SolveOutcome::FloorUnreachable));
}

#[test]
fn a_chunk_with_every_probe_over_the_cap_is_reported_as_over_it_not_as_missing_the_floor() {
    // Pre-compressed source: the floor holds everywhere, the cap nowhere.
    let pts = vec![p(35.0, 9.6, 300.0), p(41.0, 9.5, 259.0)];
    let r = decide(&pts, &jod(9.5), 90.0, 14.0);
    assert_eq!(r.crf, 41.0);
    assert_eq!(r.size_pct, 259.0);
    assert!(matches!(
        r.outcome,
        SolveOutcome::OverCap { floor_held: true }
    ));

    let pts = vec![p(35.0, 9.4, 300.0), p(41.0, 9.3, 259.0)];
    assert!(matches!(
        decide(&pts, &jod(9.5), 90.0, 14.0).outcome,
        SolveOutcome::OverCap { floor_held: false }
    ));
}

#[test]
fn a_crf_that_holds_jod_but_bands_is_not_chosen() {
    let pts = vec![pc(30.0, 9.90, 0.4, 0.4), pc(36.0, 9.85, 2.5, 2.5)];
    let r = decide(&pts, &cambi(None, Some(1.0)), 90.0, 14.0);
    assert_eq!(r.crf, 30.0);
    assert_eq!(
        r.cambi,
        Some(Cambi {
            score: 0.4,
            diff: 0.4
        })
    );
    assert!(matches!(r.outcome, SolveOutcome::Met));

    // Without the limit the same probes settle on the higher CRF.
    assert_eq!(decide(&pts, &jod(9.5), 90.0, 14.0).crf, 36.0);
}

#[test]
fn the_total_and_the_diff_limit_are_checked_separately() {
    // A source that bands on its own: high total, nothing added by the encode.
    let banded_source = pc(30.0, 9.9, 6.0, 0.0);
    assert!(cambi(None, Some(1.0)).holds(&banded_source));
    assert!(!cambi(Some(5.0), None).holds(&banded_source));
    assert!(!cambi(Some(5.0), Some(1.0)).holds(&banded_source));

    // A clean source the encode bands: low total, all of it added.
    let added = pc(30.0, 9.9, 3.0, 3.0);
    assert!(cambi(Some(5.0), None).holds(&added));
    assert!(!cambi(None, Some(1.0)).holds(&added));
    assert!(cambi(Some(5.0), Some(3.0)).holds(&added));
}

#[test]
fn cambi_is_measured_only_for_a_probe_that_holds_jod() {
    assert!(cambi(Some(5.0), None).needs_cambi(9.5));
    assert!(cambi(None, Some(1.0)).needs_cambi(9.8));
    assert!(!cambi(Some(5.0), Some(1.0)).needs_cambi(9.49));
    assert!(!jod(9.5).needs_cambi(9.8));
}

#[test]
fn a_missing_cambi_reading_never_holds_a_cambi_floor() {
    assert!(!cambi(Some(5.0), None).holds(&p(30.0, 9.9, 50.0)));
    assert!(!cambi(None, Some(1.0)).holds(&p(30.0, 9.9, 50.0)));
    assert!(jod(9.5).holds(&p(30.0, 9.9, 50.0)));
}

#[test]
fn banding_alone_bisects_instead_of_following_the_jod_secant() {
    let floor = cambi(Some(5.0), None);
    let next = |pts: &[Probe]| next_probe(pts, &floor, 90.0, 1.0, 70.0, false);

    // JOD is far above the floor, so its line would step one grid point at a time.
    let pts = [pc(20.0, 9.90, 4.5, 0.5), pc(40.0, 9.85, 7.0, 3.0)];
    assert_eq!(next(&pts), Some(30.0));
    let pts = [
        pc(20.0, 9.90, 4.5, 0.5),
        pc(30.0, 9.88, 4.8, 0.8),
        pc(40.0, 9.85, 7.0, 3.0),
    ];
    assert_eq!(next(&pts), Some(35.0));
}

#[test]
fn a_jod_failure_still_follows_the_line_with_a_cambi_floor_set() {
    // Both bracket ends are clean on CAMBI, so the JOD line places 35.
    let pts = vec![pc(30.0, 9.7, 0.2, 0.2), pc(40.0, 9.3, 0.6, 0.6)];
    assert_eq!(
        next_probe(&pts, &cambi(Some(5.0), Some(1.0)), 90.0, 1.0, 70.0, false),
        Some(35.0)
    );
}

#[test]
fn a_probe_over_the_cap_is_followed_up_where_its_size_is_estimated_to_fit() {
    // 120 % at 30 and 60 % at 40 cross 90 % a little above 34; the floor is out of reach either way.
    let pts = vec![p(30.0, 9.2, 120.0), p(40.0, 9.0, 60.0)];
    assert_eq!(
        next_probe(&pts, &jod(9.5), 90.0, 1.0, 70.0, false),
        Some(34.25)
    );
    // Where the floor holds further up than the cap asks for, the floor places the probe.
    let pts = vec![p(30.0, 9.9, 120.0), p(40.0, 9.2, 60.0)];
    assert_eq!(
        next_probe(&pts, &jod(9.5), 90.0, 1.0, 70.0, false),
        Some(35.5)
    );
    let pts = vec![p(34.0, 9.9, 91.0), p(34.25, 9.2, 89.0)];
    assert_eq!(next_probe(&pts, &jod(9.5), 90.0, 1.0, 70.0, false), None);
}

#[test]
fn cambi_thresholds_follow_pq_only_for_a_pq_transfer() {
    let args = |t: &str| vec!["--transfer-characteristics".to_string(), t.to_string()];
    assert_eq!(cambi_feature(&args("16")), "cambi=full_ref=true:eotf=pq");
    assert_eq!(cambi_feature(&args("18")), "cambi=full_ref=true");
    assert_eq!(cambi_feature(&args("1")), "cambi=full_ref=true");
    assert_eq!(cambi_feature(&[]), "cambi=full_ref=true");
}

#[test]
fn vmaf_scores_the_cambi_of_a_pq_encode_with_pq_thresholds() {
    let feature = |transfer: &str| {
        let opts = EncodeOptions {
            hdr_args: vec!["--transfer-characteristics".into(), transfer.into()],
            ..Default::default()
        };
        let args = cambi_args(&opts, 4);
        let at = args.iter().position(|a| a == "--feature").unwrap();
        args[at + 1].clone()
    };
    assert_eq!(feature("16"), "cambi=full_ref=true:eotf=pq");
    assert_eq!(feature("1"), "cambi=full_ref=true");
}

#[test]
fn a_cambi_fifo_opens_in_a_private_directory_whatever_another_user_left_in_the_temp_dir() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let tmp = tempfile::TempDir::new().unwrap();
    // In a sticky /tmp, remove_file can't take another user's file, nor anyone a non-empty directory.
    let taken = tmp
        .path()
        .join(format!("avet_{}_cambi_00001_30.y4m", std::process::id()));
    std::fs::create_dir(&taken).unwrap();
    std::fs::write(taken.join("x"), "").unwrap();

    let fifo = Fifo::create(tmp.path(), "cambi_00001_30.y4m").unwrap();
    let other = Fifo::create(tmp.path(), "cambi_00001_30.y4m").unwrap();
    let dir = fifo.path.parent().unwrap().to_path_buf();
    assert_ne!(dir, tmp.path());
    assert_ne!(dir, other.path.parent().unwrap());
    let meta = std::fs::metadata(&dir).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o700);
    assert!(std::fs::metadata(&fifo.path).unwrap().file_type().is_fifo());
    drop(fifo);
    assert!(!dir.exists());
}

#[test]
fn parse_cambi_reads_the_total_under_either_name_and_the_diff() {
    let raw = |total_key: &str| {
        let frames: Vec<String> = (0..20)
            .map(|i| format!(
                r#"{{"frameNum":{i},"metrics":{{"{total_key}":{},"cambi_source":0.5,"cambi_full_reference":{}}}}}"#,
                i as f64 * 0.5, i as f64 * 0.25,
            ))
            .collect();
        format!(
            r#"{{"version":"3f9e02a","fps":15.2,"frames":[{}],"pooled_metrics":{{}},"aggregate_metrics":{{}}}}"#,
            frames.join(",")
        )
    };
    let expected = Cambi {
        score: 9.0,
        diff: 4.5,
    };
    assert_eq!(parse_cambi(&raw("cambi")).unwrap(), expected);
    // What libvmaf writes with eotf=pq, measured on v3.2.0.
    assert_eq!(parse_cambi(&raw("cambi_eotf_pq")).unwrap(), expected);

    assert!(parse_cambi(r#"{"frames":[]}"#).is_err());
    assert!(parse_cambi(r#"{"frames":[{"metrics":{"cambi":1.0}}]}"#).is_err());
    assert!(parse_cambi(r#"{"frames":[{"metrics":{"cambi_full_reference":1.0}}]}"#).is_err());
}

#[test]
fn worst_frames_is_a_nearest_rank_percentile() {
    assert_eq!(worst_frames(&mut [3.0]), 3.0);
    assert_eq!(
        worst_frames(&mut (1..=100).map(f64::from).collect::<Vec<_>>()),
        95.0
    );
    assert_eq!(
        worst_frames(&mut (1..=24).rev().map(f64::from).collect::<Vec<_>>()),
        23.0
    );
}

fn tq(jod: f64) -> TargetQualityConfig {
    TargetQualityConfig {
        jod,
        ..Default::default()
    }
}

fn run_solve(
    cfg: &TargetQualityConfig,
    seed: f64,
    mut curve: impl FnMut(f64) -> Probe,
) -> (SolveResult, Vec<f64>) {
    let mut calls = Vec::new();
    let res = solve(cfg, seed, &mut |crf| {
        calls.push(crf);
        Ok(curve(crf))
    })
    .expect("a search over a working probe must not fail");
    (res, calls)
}

fn check_probes(cfg: &TargetQualityConfig, calls: &[f64]) {
    assert!(
        calls.len() <= cfg.max_probes as usize,
        "{} probes for a budget of {}: {calls:?}",
        calls.len(),
        cfg.max_probes
    );
    for crf in calls {
        assert!(
            *crf >= cfg.min_crf as f64 && *crf <= cfg.max_crf as f64,
            "probed crf {crf} outside {}..={}",
            cfg.min_crf,
            cfg.max_crf
        );
        assert!(
            (crf / CRF_STEP).fract().abs() < 1e-9,
            "probed crf {crf} is off the grid"
        );
    }
    for (i, a) in calls.iter().enumerate() {
        assert!(
            !calls[i + 1..].iter().any(|b| (a - b).abs() < 1e-9),
            "crf {a} probed twice, which costs a whole encode and measurement: {calls:?}"
        );
    }
}

#[test]
fn the_search_settles_on_the_highest_crf_that_still_holds_the_floor() {
    // 9.5 JOD is held up to crf 26.0 exactly, and lost from 26.25 on.
    let cfg = tq(9.5);
    let (res, calls) = run_solve(&cfg, 35.5, |crf| p(crf, 10.0 - 0.02 * (crf - 1.0), 50.0));
    check_probes(&cfg, &calls);
    assert_eq!(res.crf, 26.0);
    assert!(matches!(res.outcome, SolveOutcome::Met));
}

#[test]
fn min_probes_keeps_the_search_from_stopping_at_the_first_good_reading() {
    let flat = |crf: f64| p(crf, 9.52, 50.0);

    let (_, two) = run_solve(&tq(9.5), 30.0, flat);
    assert_eq!(two.len(), 2);

    let cfg = TargetQualityConfig {
        min_probes: 5,
        ..tq(9.5)
    };
    let (res, more) = run_solve(&cfg, 30.0, flat);
    check_probes(&cfg, &more);
    assert_eq!(more, [30.0, 30.75, 70.0]);
    assert!(matches!(res.outcome, SolveOutcome::Met));
}

#[test]
fn a_black_chunk_goes_straight_to_max_crf() {
    let cfg = tq(9.5);
    let (res, calls) = run_solve(&cfg, 35.5, |crf| p(crf, 10.0, 5.0));
    assert_eq!(calls, [35.5, 55.5, 70.0]);
    assert_eq!(res.crf, 70.0);
}

#[test]
fn a_binding_size_cap_does_not_leave_the_chunk_at_a_far_probe() {
    // A clip's measured curve: the second probe overshoots to max_crf, the rest creep in from below.
    let curve = [
        (1.0, 9.995),
        (20.0, 9.9427),
        (30.0, 9.9162),
        (40.0, 9.8553),
        (50.0, 9.7599),
        (60.0, 9.533),
        (70.0, 9.2),
    ];
    let jod = |crf: f64| {
        let i = curve
            .windows(2)
            .position(|w| crf <= w[1].0)
            .unwrap_or(curve.len() - 2);
        let ((c0, j0), (c1, j1)) = (curve[i], curve[i + 1]);
        j0 + (crf - c0) / (c1 - c0) * (j1 - j0)
    };
    let cfg = TargetQualityConfig {
        max_encoded_percent: 50.0,
        ..tq(9.8)
    };
    let (res, calls) = run_solve(&cfg, 25.0, |crf| {
        p(crf, jod(crf), 120.0 * (-0.1 * (crf - 35.5)).exp())
    });
    check_probes(&cfg, &calls);
    assert!(
        matches!(res.outcome, SolveOutcome::Met),
        "settled on crf {} via {calls:?}",
        res.crf
    );
    assert!(
        res.jod <= cfg.jod + cfg.tolerance,
        "settled on crf {} via {calls:?}",
        res.crf
    );
}

#[test]
fn a_source_too_small_to_beat_sends_the_search_after_the_size_cap() {
    let cfg = tq(9.5);
    let (res, calls) = run_solve(&cfg, 20.0, |crf| {
        p(crf, 9.9 - 0.01 * crf, 260.0 - 4.0 * crf)
    });
    check_probes(&cfg, &calls);
    assert!(
        res.size_pct <= cfg.max_encoded_percent,
        "settled on {}% size",
        res.size_pct
    );
    assert!(matches!(
        res.outcome,
        SolveOutcome::CapBinding | SolveOutcome::Met
    ));
}

#[test]
fn a_floor_no_crf_reaches_spends_the_budget_and_stops() {
    let cfg = TargetQualityConfig {
        max_probes: 5,
        ..tq(9.9)
    };
    let (res, calls) = run_solve(&cfg, 35.0, |crf| p(crf, 9.0 - 0.01 * crf, 50.0));
    check_probes(&cfg, &calls);
    assert!(matches!(res.outcome, SolveOutcome::FloorUnreachable));
    assert_eq!(res.crf, calls.iter().copied().fold(f64::MAX, f64::min));
}

#[test]
fn a_search_that_max_probes_cuts_short_says_so() {
    let curve = |crf: f64| {
        p(
            crf,
            9.75 - 0.0115 * crf,
            185.0 * (-0.0475 * (crf - 1.0)).exp(),
        )
    };
    let cfg = TargetQualityConfig {
        max_probes: 2,
        min_crf: 1,
        max_crf: 65,
        max_encoded_percent: 90.0,
        ..tq(9.5)
    };
    let (res, calls) = run_solve(&cfg, 65.0, curve);
    check_probes(&cfg, &calls);
    assert_eq!(calls.len(), 2);
    assert!(
        matches!(res.outcome, SolveOutcome::ProbesSpent),
        "probed {calls:?}"
    );

    let (res, _) = run_solve(
        &TargetQualityConfig {
            max_probes: 7,
            ..cfg
        },
        65.0,
        curve,
    );
    assert!(matches!(res.outcome, SolveOutcome::Met));
}

#[test]
fn a_probe_that_fails_ends_the_search_instead_of_settling_on_a_guess() {
    let res = solve(&tq(9.5), 30.0, &mut |crf| {
        if crf == 30.0 {
            Ok(p(crf, 9.2, 50.0))
        } else {
            bail!("FFVship failed")
        }
    });
    let Err(err) = res else {
        panic!("a failed measurement was swallowed")
    };
    assert!(err.to_string().contains("FFVship"));
}

#[test]
fn a_probe_over_the_cap_ends_the_search_below_it() {
    let cfg = tq(9.85);
    let (res, calls) = run_solve(&cfg, 35.5, |crf| {
        p(
            crf,
            10.0 - 6.074e-4 * crf.powf(1.802),
            120.0 * (-0.07 * (crf - 35.5)).exp(),
        )
    });
    check_probes(&cfg, &calls);
    assert!(
        calls.iter().all(|&c| c >= 35.5),
        "probed below an over-cap crf: {calls:?}"
    );
    assert!(
        (39.75..=40.0).contains(&res.crf),
        "settled on crf {} via {calls:?}",
        res.crf
    );
    assert!(matches!(res.outcome, SolveOutcome::CapBinding));
}

#[test]
fn the_budget_holds_on_a_curve_the_search_cannot_bracket() {
    // Non-monotonic: the interpolation aims at nothing and must still stop.
    let cfg = TargetQualityConfig {
        max_probes: 6,
        ..tq(9.5)
    };
    let (_, calls) = run_solve(&cfg, 35.0, |crf| {
        p(crf, 9.5 + (crf * 7.0).sin() * 0.3, 80.0)
    });
    check_probes(&cfg, &calls);
}

/// JOD by CRF of five 4K HDR clips, measured with svt-av1-hdr and joined by straight lines.
const MEASURED: [(&str, [(f64, f64); 6]); 5] = [
    (
        "desert",
        [
            (1.0, 9.995),
            (20.0, 9.8594),
            (30.0, 9.7502),
            (40.0, 9.5082),
            (50.0, 9.2802),
            (60.0, 9.0419),
        ],
    ),
    (
        "interrogation",
        [
            (1.0, 9.995),
            (20.0, 9.9177),
            (30.0, 9.869),
            (40.0, 9.8173),
            (50.0, 9.7694),
            (60.0, 9.6111),
        ],
    ),
    (
        "space",
        [
            (1.0, 9.995),
            (20.0, 9.7862),
            (30.0, 9.7437),
            (40.0, 9.6834),
            (50.0, 9.6355),
            (60.0, 9.3644),
        ],
    ),
    (
        "village",
        [
            (1.0, 9.995),
            (20.0, 9.9427),
            (30.0, 9.9162),
            (40.0, 9.8553),
            (50.0, 9.7599),
            (60.0, 9.533),
        ],
    ),
    (
        "wreck",
        [
            (1.0, 9.995),
            (20.0, 9.9325),
            (30.0, 9.8755),
            (40.0, 9.8277),
            (50.0, 9.7378),
            (60.0, 9.4905),
        ],
    ),
];

fn measured_jod(curve: &[(f64, f64)], crf: f64) -> f64 {
    let i = curve
        .windows(2)
        .position(|w| crf <= w[1].0)
        .unwrap_or(curve.len() - 2);
    let ((c0, j0), (c1, j1)) = (curve[i], curve[i + 1]);
    j0 + (crf - c0) / (c1 - c0) * (j1 - j0)
}

/// The answer a search with a probe at every CRF would give.
fn oracle(cfg: &TargetQualityConfig, jod: impl Fn(f64) -> f64, size: impl Fn(f64) -> f64) -> f64 {
    let grid = (cfg.min_crf * 4..=cfg.max_crf * 4).map(|i| f64::from(i) * CRF_STEP);
    let fits: Vec<f64> = grid
        .filter(|&c| size(c) <= cfg.max_encoded_percent)
        .collect();
    let both = fits
        .iter()
        .copied()
        .filter(|&c| jod(c) >= cfg.jod)
        .reduce(f64::max);
    both.or(fits.first().copied()).unwrap_or(cfg.max_crf as f64)
}

#[test]
fn the_measured_curves_are_solved_no_worse_than_before() {
    let (mut runs, mut near, mut probes, mut worst) = (0u32, 0u32, 0usize, 0f64);
    for (name, curve) in &MEASURED {
        let jod = |crf: f64| measured_jod(curve, crf);
        for (size_at_seed, slope) in [
            (0.0, 0.0),
            (60.0, 0.04),
            (90.0, 0.07),
            (120.0, 0.1),
            (180.0, 0.07),
            (300.0, 0.04),
        ] {
            let size = |crf: f64| size_at_seed * (-slope * (crf - 35.5)).exp();
            for seed in [30.0, 35.5, 45.0] {
                for target in (0..=12).map(|i| 9.3 + f64::from(i) * 0.05) {
                    let cfg = tq(target);
                    let (res, calls) = run_solve(&cfg, seed, |crf| p(crf, jod(crf), size(crf)));
                    check_probes(&cfg, &calls);
                    let gap = (res.crf - oracle(&cfg, jod, size)).abs();
                    assert!(
                        gap <= 9.0,
                        "{name} at {target:.2} from {seed}, size {size_at_seed}/{slope}: crf {} via {calls:?}",
                        res.crf
                    );
                    runs += 1;
                    near += u32::from(gap <= 0.5);
                    probes += calls.len();
                    worst = worst.max(gap);
                }
            }
        }
    }
    // 79.2 % at 3.82 probes when this was written; a change may only move them the right way.
    let (near, probes) = (
        f64::from(near) / f64::from(runs),
        probes as f64 / f64::from(runs),
    );
    assert!(
        near >= 0.79 && probes <= 3.85,
        "{:.1}% within half a CRF at {probes:.2} probes, worst {worst}",
        near * 100.0
    );
}

use proptest::prelude::*;

proptest! {
    #[test]
    fn the_search_keeps_to_budget_range_and_grid_on_any_curve(
        (min_crf, max_crf) in (1u32..=40).prop_flat_map(|lo| (Just(lo), lo + 1..=70)),
        (min_probes, max_probes) in (2u32..=5).prop_flat_map(|lo| (Just(lo), lo..=lo + 5)),
        jod in 5.0f64..9.99,
        tolerance in 0.0f64..0.2,
        max_encoded_percent in 1.0f64..150.0,
        max_cambi in prop::option::weighted(0.3, 0.0f64..10.0),
        max_cambi_diff in prop::option::weighted(0.3, 0.0f64..5.0),
        seed in -10.0f64..80.0,
        (slope, noise, wave, decay, banding) in (0.0f64..0.1, 0.0f64..0.5, prop::option::weighted(0.2, 0.0f64..3.0), 0.02f64..0.1, 0.0f64..0.2),
        mut state in 1u64..u64::MAX,
    ) {
        let cfg = TargetQualityConfig {
            jod, min_crf, max_crf, min_probes, max_probes, tolerance, max_encoded_percent, max_cambi, max_cambi_diff,
            ..Default::default()
        };
        let floor = Floor::new(&cfg);
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        // Readings scatter and need not fall with the CRF; the size does.
        let (res, calls) = run_solve(&cfg, seed, |crf| {
            let jod = 10.0 - slope * crf - (random() - 0.5) * noise + wave.map_or(0.0, |w| (crf * w).sin() * 0.4);
            let cambi = floor.needs_cambi(jod).then(|| Cambi { score: crf * banding + random(), diff: crf * banding / 2.0 + random() / 2.0 });
            Probe { crf, jod, cambi, size_pct: 400.0 * (-decay * crf).exp() }
        });
        check_probes(&cfg, &calls);
        prop_assert!(calls.iter().any(|crf| (crf - res.crf).abs() < 1e-9), "settled on an unprobed crf {}: {calls:?}", res.crf);

        let over_cap = |crf: f64| 400.0 * (-decay * crf).exp() > max_encoded_percent;
        for (i, crf) in calls.iter().enumerate() {
            prop_assert!(!calls[..i].iter().any(|earlier| over_cap(*earlier) && crf < earlier), "probed below an over-cap crf: {calls:?}");
        }
    }
}

#[test]
fn measure_args_offsets_the_chunk_and_turns_the_crop_into_edge_amounts() {
    let opts = |crop, reference| MeasureOpts {
        distorted: Path::new("probe.ivf"),
        reference,
        source: Path::new("film.mkv"),
        index: Path::new("film.ffindex"),
        work_dir: Path::new("."),
        start: 720,
        frames: 48,
        crop,
        source_width: 1920,
        source_height: 1080,
        display_model: display_model_for(1920, 940, (1920, 940), &[]),
        gpu_id: 1,
        stem: "film",
        tag: "00003_28",
    };
    let pair =
        |args: &[String], flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());

    // The probe holds the chunk's frames from 0; the source has them from 720.
    let plain = measure_args(&opts(None, None));
    assert_eq!(pair(&plain, "--start").as_deref(), Some("720"));
    assert_eq!(pair(&plain, "--encoded-offset").as_deref(), Some("-720"));
    assert_eq!(
        pair(&plain, "--displayModel").as_deref(),
        Some(DisplayModel::KEY)
    );
    assert!(pair(&plain, "--displayConfig").is_some_and(|c| c.contains("[1920,940]")));
    assert_eq!(pair(&plain, "--gpu-id").as_deref(), Some("1"));
    assert!(plain.iter().any(|a| a == "--verbose"));
    assert!(!plain.iter().any(|a| a.starts_with("--crop")));

    let crop = Some(Crop {
        w: 1920,
        h: 800,
        x: 0,
        y: 140,
    });
    let cropped = measure_args(&opts(crop, None));
    assert_eq!(pair(&cropped, "--cropLeftSource").as_deref(), Some("0"));
    assert_eq!(pair(&cropped, "--cropTopSource").as_deref(), Some("140"));
    assert_eq!(pair(&cropped, "--cropRightSource").as_deref(), Some("0"));
    assert_eq!(pair(&cropped, "--cropBottomSource").as_deref(), Some("140"));

    let pillar = measure_args(&opts(
        Some(Crop {
            w: 1440,
            h: 1080,
            x: 240,
            y: 0,
        }),
        None,
    ));
    assert_eq!(pair(&pillar, "--cropLeftSource").as_deref(), Some("240"));
    assert_eq!(pair(&pillar, "--cropRightSource").as_deref(), Some("240"));
    assert_eq!(pair(&pillar, "--cropTopSource").as_deref(), Some("0"));
    assert_eq!(pair(&pillar, "--cropBottomSource").as_deref(), Some("0"));

    // A reference holds the chunk as the probe does: cropped, and from frame 0.
    let reference = measure_args(&opts(crop, Some(Path::new("reference_00003.mkv"))));
    assert!(
        !reference
            .iter()
            .any(|a| a.starts_with("--crop") || a == "--start" || a == "--encoded-offset"),
        "{reference:?}"
    );
    assert!(pair(&reference, "--displayConfig").is_some());
}

#[test]
fn decide_prefers_the_highest_crf_holding_both_constraints() {
    let pts = vec![
        p(20.0, 9.9, 95.0),
        p(30.0, 9.7, 80.0),
        p(36.0, 9.5, 70.0),
        p(44.0, 9.1, 50.0),
    ];
    let r = decide(&pts, &jod(9.5), 90.0, 14.0);
    assert_eq!(r.crf, 36.0);
    assert!(matches!(r.outcome, SolveOutcome::Met));
}
