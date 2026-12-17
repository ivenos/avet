use super::*;
use std::collections::HashMap;
use std::path::PathBuf;

const CHUNK: SceneEntry = SceneEntry {
    index: 0,
    start_frame: 0,
    end_frame: 99,
};

fn params(pairs: &[(&str, i64)]) -> HashMap<String, toml::Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), toml::Value::Integer(*v)))
        .collect()
}

fn cfg(encoder_params: HashMap<String, toml::Value>) -> Config {
    Config {
        encoder: Some(Encoder::SvtAv1),
        encoder_params,
        ..Default::default()
    }
}

#[test]
fn a_copied_video_has_to_arrive_under_the_codec_of_the_source() {
    let names = |codecs: &[&str]| codecs.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        copied_video_problem(&names(&["h264"]), &names(&["h264"])),
        None
    );
    assert_eq!(
        copied_video_problem(&names(&["h264", "hevc"]), &names(&["hevc", "h264"])),
        None
    );
    assert_eq!(copied_video_problem(&names(&[]), &names(&[])), None);
    assert!(
        copied_video_problem(&names(&["mjpeg"]), &names(&[]))
            .unwrap()
            .contains("no video track")
    );
    assert!(
        copied_video_problem(&names(&["ffv1"]), &names(&["unknown"]))
            .unwrap()
            .contains("unknown")
    );
}

#[test]
fn svt_av1_gets_a_level_of_parallelism_on_a_single_cpu() {
    assert!(single_cpu_args(&cfg(params(&[])), Some(1)).is_some());
    assert!(single_cpu_args(&cfg(params(&[])), Some(2)).is_none());
    assert!(single_cpu_args(&cfg(params(&[])), None).is_none());
    assert!(single_cpu_args(&cfg(params(&[("lp", 3)])), Some(1)).is_none());
    let hdr = Config {
        encoder: Some(Encoder::SvtAv1Hdr),
        ..Default::default()
    };
    assert!(single_cpu_args(&hdr, Some(1)).is_none());

    let status = |list: &str| {
        format!("Name:\tavet\nCpus_allowed:\tff\nCpus_allowed_list:\t{list}\nMems_allowed:\t1\n")
    };
    assert_eq!(allowed_cpus(&status("0")), Some(1));
    assert_eq!(allowed_cpus(&status("5")), Some(1));
    assert_eq!(allowed_cpus(&status("0-23")), Some(24));
    assert_eq!(allowed_cpus(&status("0,2,4-7")), Some(6));
    assert_eq!(allowed_cpus("Name:\tavet\n"), None);
}

#[test]
fn svt_av1_essential_turns_its_luminance_bias_off_for_hdr_as_on_a_source_it_reads_itself() {
    let tags = |pairs: &[(&str, &str)]| -> Vec<String> {
        pairs
            .iter()
            .flat_map(|(k, v)| [k.to_string(), v.to_string()])
            .collect()
    };
    let essential = |encoder_params| Config {
        encoder: Some(Encoder::SvtAv1Essential),
        ..cfg(encoder_params)
    };
    let pq = tags(&[("--transfer-characteristics", "16")]);
    let hlg = tags(&[("--transfer-characteristics", "18")]);
    let mastered = tags(&[
        ("--transfer-characteristics", "1"),
        (
            "--mastering-display",
            "G(0.17,0.797)B(0.131,0.046)R(0.708,0.292)WP(0.3127,0.329)L(1000,0.0001)",
        ),
    ]);
    let sdr = tags(&[("--transfer-characteristics", "1")]);
    let off = Some(["--luminance-qp-bias".to_string(), "0".to_string()]);

    assert_eq!(essential_hdr_args(&essential(params(&[])), &pq), off);
    assert_eq!(essential_hdr_args(&essential(params(&[])), &hlg), off);
    assert_eq!(essential_hdr_args(&essential(params(&[])), &mastered), off);
    assert_eq!(essential_hdr_args(&essential(params(&[])), &sdr), None);
    assert_eq!(essential_hdr_args(&essential(params(&[])), &[]), None);
    assert_eq!(
        essential_hdr_args(&essential(params(&[("luminance-qp-bias", 20)])), &pq),
        None
    );
    assert_eq!(essential_hdr_args(&cfg(params(&[])), &pq), None);

    let opts = EncodeOptions {
        hdr_args: pq,
        fps_num: 24,
        fps_den: 1,
        ..Default::default()
    };
    let merged = merged_encoder_args(&essential(params(&[("luminance-qp-bias", 20)])), &opts);
    assert_eq!(arg_value(&merged, "--luminance-qp-bias"), Some("20"));
    assert_eq!(
        merged
            .iter()
            .filter(|a| *a == "--luminance-qp-bias")
            .count(),
        1
    );
    let merged = merged_encoder_args(&essential(params(&[])), &opts);
    assert_eq!(arg_value(&merged, "--luminance-qp-bias"), Some("0"));
}

#[test]
fn the_reference_is_tagged_as_the_encode_is() {
    let args = |pairs: &[(&str, &str)]| -> Vec<String> {
        pairs
            .iter()
            .flat_map(|(k, v)| [k.to_string(), v.to_string()])
            .collect()
    };

    let pq = args(&[
        ("--preset", "6"),
        ("--color-primaries", "9"),
        ("--transfer-characteristics", "16"),
        ("--matrix-coefficients", "9"),
        ("--chroma-sample-position", "2"),
    ]);
    assert_eq!(
        reference_tags(&pq),
        "setparams=range=tv:chroma_location=topleft:color_primaries=9:color_trc=16:colorspace=9"
    );
}

#[test]
fn what_the_encode_leaves_untagged_the_reference_does_too_so_ffvship_guesses_both_alike() {
    let args = |pairs: &[(&str, &str)]| -> Vec<String> {
        pairs
            .iter()
            .flat_map(|(k, v)| [k.to_string(), v.to_string()])
            .collect()
    };
    assert_eq!(
        reference_tags(&args(&[("--crf", "30")])),
        "setparams=range=tv:chroma_location=left"
    );
    assert_eq!(
        reference_tags(&args(&[
            ("--color-range", "1"),
            ("--chroma-sample-position", "1")
        ])),
        "setparams=range=pc:chroma_location=left"
    );
}

#[test]
fn build_encoder_args_includes_params() {
    let config = cfg(params(&[("crf", 28), ("preset", 6)]));
    let opts = EncodeOptions {
        fps_num: 24,
        fps_den: 1,
        ..Default::default()
    };

    let out = PathBuf::from("/tmp/chunk.ivf");
    let args = build_encoder_args(&config, &out, &opts).unwrap();

    let pair = |flag: &str, value: &str| args.windows(2).any(|w| w[0] == flag && w[1] == value);
    assert!(pair("-b", "/tmp/chunk.ivf"));
    assert!(pair("--crf", "28"));
    assert!(pair("--preset", "6"));
}

#[test]
fn auto_keyint_skipped_when_manual() {
    let config = cfg(params(&[("keyint", 240)]));
    let opts = EncodeOptions {
        keyint: Some(120),
        fps_num: 24,
        fps_den: 1,
        ..Default::default()
    };

    let out = PathBuf::from("/tmp/chunk.ivf");
    let args = build_encoder_args(&config, &out, &opts).unwrap();

    let keyint_pos = args.iter().position(|a| a == "--keyint").unwrap();
    assert_eq!(args[keyint_pos + 1], "240");
    assert_eq!(args.iter().filter(|a| *a == "--keyint").count(), 1);
}

#[test]
fn auto_keyint_injected_when_not_manual() {
    let config = cfg(HashMap::new());
    let opts = EncodeOptions {
        keyint: Some(120),
        fps_num: 24,
        fps_den: 1,
        ..Default::default()
    };

    let out = PathBuf::from("/tmp/chunk.ivf");
    let args = build_encoder_args(&config, &out, &opts).unwrap();

    let keyint_pos = args.iter().position(|a| a == "--keyint").unwrap();
    assert_eq!(args[keyint_pos + 1], "120");
}

#[test]
fn a_decode_error_reaches_the_log_and_a_broken_pipe_does_not() {
    let decode = Err(anyhow::anyhow!("FFMS_GetFrame(5000) failed").context("write Y4M frames"));
    assert!(
        feed_failure(decode)
            .unwrap()
            .contains("FFMS_GetFrame(5000)")
    );

    let pipe = Err(
        anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            .context("write Y4M frames"),
    );
    assert_eq!(feed_failure(pipe), None);

    assert_eq!(feed_failure(Ok(())), None);
}

#[test]
fn an_encoder_that_rejects_its_arguments_waits_for_an_edit_of_encode_toml_and_a_killed_one_is_retried()
 {
    use std::os::unix::process::ExitStatusExt;
    let exit = |code: i32| ExitStatus::from_raw(code << 8);
    let transient = |e: &anyhow::Error| e.downcast_ref::<crate::job::Transient>().is_some();

    let typo = tool_failure(
        "encoder",
        exit(1),
        "Unprocessed tokens: --prest \nError in configuration, could not begin encoding! ...",
        0,
    );
    assert!(
        !transient(&typo) && format!("{typo:#}").contains("--prest"),
        "got: {typo:#}"
    );
    let too_wide = tool_failure(
        "encoder",
        exit(1),
        "Svt[error]: Source Width must be less than or equal to 16384",
        0,
    );
    assert!(!transient(&too_wide), "got: {too_wide:#}");

    let killed = tool_failure("encoder", ExitStatus::from_raw(9), "Encoding          ", 0);
    assert!(
        transient(&killed) && killed.downcast_ref::<crate::job::Killed>().is_some(),
        "got: {killed:#}"
    );
}

#[test]
fn a_filter_that_dies_before_its_first_frame_is_blamed_and_not_the_starved_encoder() {
    let broken_pipe = "Error submitting a packet to the muxer: Broken pipe";
    assert!(encoder_to_blame(
        false,
        broken_pipe,
        true,
        "Error: EncoderMode must be in the range of [-1-13]"
    ));
    assert!(encoder_to_blame(
        false,
        broken_pipe,
        false,
        "Encoding          \nSvt[error]: bug"
    ));
    assert!(!encoder_to_blame(
        false,
        "No such filter: 'bwdfi'",
        false,
        "Svt[error]: Forced Max Width must be at least 1"
    ));
    assert!(!encoder_to_blame(
        false,
        "Invalid data found when processing input",
        true,
        "Encoding          "
    ));
    assert!(!encoder_to_blame(true, "", true, "Encoding          "));
}

#[test]
fn a_chunk_left_short_is_retried_and_one_with_extra_frames_is_not() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("00001.ivf");
    std::fs::write(&path, b"").unwrap();

    let scene = SceneEntry {
        index: 0,
        start_frame: 0,
        end_frame: 47,
    };
    let err = ensure_complete(&path, &scene).unwrap_err();
    assert!(
        err.downcast_ref::<crate::job::Transient>().is_some(),
        "got: {err:#}"
    );
    assert!(
        format!("{err:#}").contains("0 of its 48 frames"),
        "got: {err:#}"
    );

    let mut ivf = b"DKIF\0\0\x20\0".to_vec();
    ivf.resize(32, 0);
    for pts in 0..49u64 {
        ivf.extend_from_slice(&0u32.to_le_bytes());
        ivf.extend_from_slice(&pts.to_le_bytes());
    }
    std::fs::write(&path, &ivf).unwrap();
    let err = ensure_complete(&path, &scene).unwrap_err();
    assert!(
        err.downcast_ref::<crate::job::Transient>().is_none(),
        "got: {err:#}"
    );
}

#[test]
fn a_mirror_turns_the_deinterlaced_fields_and_not_the_combed_frame() {
    let format = PixelFormat {
        pix_fmt: 0,
        bit_depth: 8,
        subsampling: PixelSubsampling::Yuv422,
    };
    let opts = EncodeOptions {
        deinterlace: Some(crate::interlace::FieldOrder::Tff),
        mirror: Some(Mirror::Vertical),
        scale: Some((320, 180)),
        ..Default::default()
    };
    let chain = filter_chain(&opts, &format, &CHUNK);
    assert_eq!(
        &chain[..2],
        ["bwdif=mode=send_frame:parity=tff:deint=all", "vflip"]
    );
    assert!(chain[2].starts_with("scale=320:180"), "{chain:?}");
    assert_eq!(
        filter_chain(
            &EncodeOptions {
                mirror: Some(Mirror::Horizontal),
                ..Default::default()
            },
            &PixelFormat {
                subsampling: PixelSubsampling::Yuv420,
                ..format
            },
            &CHUNK,
        ),
        ["hflip"]
    );
}

#[test]
fn the_deinterlacer_leaves_out_the_film_frames_inside_the_chunk_one_frame_late() {
    let format = PixelFormat {
        pix_fmt: 0,
        bit_depth: 8,
        subsampling: PixelSubsampling::Yuv420,
    };
    let opts = EncodeOptions {
        deinterlace: Some(crate::interlace::FieldOrder::Tff),
        film_frames: vec![(10, 19), (100, 200), (300, 400)],
        ..Default::default()
    };
    let chunk = |start_frame, end_frame| SceneEntry {
        index: 1,
        start_frame,
        end_frame,
    };
    assert_eq!(
        filter_chain(&opts, &format, &chunk(15, 150)),
        [
            "bwdif=mode=send_frame:parity=tff:deint=all:enable='not(between(n,1,5)+between(n,86,136))'"
        ]
    );
    assert_eq!(
        filter_chain(&opts, &format, &chunk(20, 99)),
        ["bwdif=mode=send_frame:parity=tff:deint=all"]
    );
    assert_eq!(
        filter_chain(&opts, &format, &chunk(320, 330)),
        ["bwdif=mode=send_frame:parity=tff:deint=all:enable='not(between(n,1,11))'"]
    );
}

#[test]
fn a_flip_that_moves_sited_chroma_runs_at_full_chroma_resolution() {
    let yuv420 = PixelFormat {
        pix_fmt: 0,
        bit_depth: 10,
        subsampling: PixelSubsampling::Yuv420,
    };
    let flip = |mirror, loc| {
        filter_chain(
            &EncodeOptions {
                mirror: Some(mirror),
                chroma_loc: Some(loc),
                ..Default::default()
            },
            &yuv420,
            &CHUNK,
        )
    };
    assert_eq!(
        flip(Mirror::Horizontal, "left"),
        [
            "scale=iw:ih:in_chroma_loc=left,format=yuv444p10le",
            "hflip",
            "scale=iw:ih:in_chroma_loc=left:out_chroma_loc=left",
            "format=yuv420p10le",
        ]
    );
    assert_eq!(
        flip(Mirror::Vertical, "topleft")[..2],
        [
            "scale=iw:ih:in_chroma_loc=topleft,format=yuv444p10le",
            "vflip"
        ]
    );
    assert_eq!(flip(Mirror::Vertical, "left"), ["vflip"]);
    assert_eq!(flip(Mirror::Horizontal, "center"), ["hflip"]);
    assert!(!Mirror::Vertical.moves_chroma("topleft", PixelSubsampling::Yuv422));
    assert!(Mirror::Horizontal.moves_chroma("left", PixelSubsampling::Yuv422));
}

#[test]
fn auto_hdr_skipped_when_manual_override() {
    let config = cfg(params(&[("color-primaries", 1)]));
    let opts = EncodeOptions {
        hdr_args: vec![
            "--color-primaries".into(),
            "9".into(),
            "--transfer-characteristics".into(),
            "16".into(),
        ],
        fps_num: 24,
        fps_den: 1,
        ..Default::default()
    };

    let args = merged_encoder_args(&config, &opts);
    let pos = args.iter().position(|a| a == "--color-primaries").unwrap();
    assert_eq!(args[pos + 1], "1");
    assert_eq!(args.iter().filter(|a| *a == "--color-primaries").count(), 1);
    assert!(
        args.windows(2)
            .any(|w| w[0] == "--transfer-characteristics" && w[1] == "16")
    );
}
