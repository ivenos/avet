use super::*;
use crate::config::SceneDetectionConfig;

fn opts() -> EncodeOptions {
    EncodeOptions {
        fps_num: 24,
        fps_den: 1,
        ..Default::default()
    }
}

#[test]
fn fingerprint_changes_with_profile() {
    use crate::config::Encoder;
    let args = vec!["--crf".to_string(), "28".to_string()];
    let sc = SceneDetectionConfig::default();
    let enc = Some(Encoder::SvtAv1);
    let base = profile_fingerprint(enc, &args, &opts(), &sc, None);

    assert_eq!(base, profile_fingerprint(enc, &args, &opts(), &sc, None));

    // Resuming across a switch would merge one binary's chunks into the other's.
    assert_ne!(
        base,
        profile_fingerprint(Some(Encoder::SvtAv1Hdr), &args, &opts(), &sc, None)
    );

    let args2 = vec!["--crf".to_string(), "30".to_string()];
    assert_ne!(base, profile_fingerprint(enc, &args2, &opts(), &sc, None));

    let mut o = opts();
    o.scale = Some((1920, 1080));
    assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

    let tq = crate::config::TargetQualityConfig {
        jod: 9.6,
        ..Default::default()
    };
    assert_ne!(
        base,
        profile_fingerprint(enc, &args, &opts(), &sc, Some(&tq))
    );
    let higher = crate::config::TargetQualityConfig {
        jod: 9.7,
        ..Default::default()
    };
    assert_ne!(
        profile_fingerprint(enc, &args, &opts(), &sc, Some(&tq)),
        profile_fingerprint(enc, &args, &opts(), &sc, Some(&higher))
    );

    let mut o = opts();
    o.dynamic_hdr = DynamicHdr {
        hdr10plus: true,
        dolby_vision: false,
    };
    let hdr10plus = profile_fingerprint(enc, &args, &o, &sc, None);
    assert_ne!(base, hdr10plus);
    o.dynamic_hdr.dolby_vision = true;
    assert_ne!(hdr10plus, profile_fingerprint(enc, &args, &o, &sc, None));

    // Falling back to the decoder's values must not resume onto bitstream chunks.
    let mut o = opts();
    o.dynamic_hdr = DynamicHdr {
        hdr10plus: true,
        dolby_vision: false,
    };
    o.hdr10plus_frames = Some(crate::hevc::Hdr10PlusFrames::default());
    assert_ne!(hdr10plus, profile_fingerprint(enc, &args, &o, &sc, None));

    let mut o = opts();
    o.fps_den = 2;
    assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

    let mut o = opts();
    o.misread_by_ffvship = true;
    assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

    let mut o = opts();
    o.apply_film_grain = true;
    assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

    let mut o = opts();
    o.crop = Some(Crop {
        w: 1920,
        h: 800,
        x: 0,
        y: 140,
    });
    assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

    let mut o = opts();
    o.target_bit_depth = Some(10);
    assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

    let mut o = opts();
    o.deinterlace = Some(crate::interlace::FieldOrder::Tff);
    assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));

    let mut o = opts();
    o.restore_film_grain = true;
    assert_ne!(base, profile_fingerprint(enc, &args, &o, &sc, None));
}

#[test]
fn the_lp_avet_adds_on_a_single_cpu_leaves_the_fingerprint_as_it_was() {
    let strings = |args: &[&str]| args.iter().map(ToString::to_string).collect::<Vec<_>>();
    let on_one_cpu = strings(&["--crf", "28", "--lp", "1"]);

    let config = Config::from_str_for_test("encoder = \"svt-av1\"\n").unwrap();
    assert_eq!(
        fingerprint_args(&config, &on_one_cpu),
        strings(&["--crf", "28"])
    );

    let config =
        Config::from_str_for_test("encoder = \"svt-av1\"\n[encoder_params]\nlp = 1\n").unwrap();
    assert_eq!(fingerprint_args(&config, &on_one_cpu), on_one_cpu);
}

#[test]
fn the_encoder_rate_is_a_reduced_fraction() {
    assert_eq!(reduced_rate(300, 2), (150, 1));
    assert_eq!(reduced_rate(1000, 4), (250, 1));
    assert_eq!(reduced_rate(240_000, 2002), (120_000, 1001));
    assert_eq!(reduced_rate(24_000, 1001), (24_000, 1001));
    assert_eq!(reduced_rate(25, 1), (25, 1));
}

#[test]
fn a_changed_profile_discards_scenes_chunks_and_target_quality_results() {
    let dir = tempfile::TempDir::new().unwrap();
    let temp = TempDir::for_video(dir.path(), "film");
    temp.create_dirs().unwrap();
    invalidate_stale_cache(&temp, "old", "t").unwrap();
    let chunk = temp.chunks_dir.join("00001.ivf");
    for path in [&temp.scenes_path, &temp.done_path, &temp.tq_path, &chunk] {
        std::fs::write(path, "x").unwrap();
    }

    invalidate_stale_cache(&temp, "old", "t").unwrap();
    assert!(temp.tq_path.exists());
    assert!(chunk.exists());

    invalidate_stale_cache(&temp, "new", "t").unwrap();
    for path in [&temp.scenes_path, &temp.done_path, &temp.tq_path, &chunk] {
        assert!(!path.exists(), "{} survived", path.display());
    }
}

#[test]
fn a_restart_sweeps_what_a_killed_measurement_left_behind() {
    let dir = tempfile::TempDir::new().unwrap();
    let leftovers = [
        "probe_00001_30.ivf",
        "cvvdp_00001_30.json",
        "cambi_00001_30.json",
        "reference_00001.mkv",
        "grain_00001.ivf",
    ];
    for name in leftovers {
        std::fs::write(dir.path().join(name), "x").unwrap();
    }
    let scenes = dir.path().join("scenes.json");
    std::fs::write(&scenes, "[]").unwrap();

    sweep_probe_leftovers(dir.path(), "t");

    for name in leftovers {
        assert!(!dir.path().join(name).exists(), "{name} survived");
    }
    assert!(scenes.exists());
}

#[test]
fn a_key_at_its_default_leaves_the_fingerprint_as_it_was() {
    // What a release adding a key looks like to a job already in flight.
    assert_eq!(changed_fields(&SceneDetectionConfig::default()), "");
    let sc = SceneDetectionConfig {
        min_scene_len: 12,
        speed: crate::config::SceneDetectionSpeedConfig::Fast,
        ..Default::default()
    };
    assert_eq!(changed_fields(&sc), r#"min_scene_len=12,speed="fast""#);

    let tq = crate::config::TargetQualityConfig {
        jod: 9.6,
        max_cambi: Some(5.0),
        ..Default::default()
    };
    assert_eq!(changed_fields(&tq), "jod=9.6,max_cambi=5.0");
}
