use super::*;

#[test]
fn the_conversion_is_named_by_what_reaches_the_encoder() {
    let decoded = |depth| FrameFormat::with_depth(depth).unwrap();
    assert_eq!(
        conversion_note(&decoded(8), Some(10)).as_deref(),
        Some("bit-depth conversion: 8-bit to 10-bit")
    );
    assert_eq!(
        conversion_note(&decoded(10), Some(8)).as_deref(),
        Some("bit-depth conversion: 10-bit to 8-bit")
    );
    assert_eq!(conversion_note(&decoded(8), None), None);
    assert_eq!(conversion_note(&decoded(10), Some(10)), None);
}

#[test]
fn a_decoded_format_other_than_plain_420_at_8_or_10_bits_is_refused() {
    let detect = |name| FrameFormat::of_source(PixelFormat::from_name(name).unwrap());
    for (known, depth) in [("yuv420p", 8), ("yuvj420p", 8), ("yuv420p10le", 10)] {
        let detected = detect(known).unwrap();
        assert_eq!(detected.pixel_format.name(), Some(known));
        assert_eq!(detected.bit_depth, depth, "{known}");
    }

    for name in ["nv12", "p010le", "yuva420p", "yuv420p12le", "yuv422p"] {
        assert_eq!(
            detect(name).unwrap_err().to_string(),
            format!(
                "the video is {name}, and avet takes 4:2:0 at 8 or 10 bits only: convert the source to yuv420p or yuv420p10le first"
            )
        );
    }
}

#[test]
fn a_format_name_with_a_nul_is_no_format() {
    assert_eq!(PixelFormat::from_name("yuv420p\0"), None);
    assert_eq!(pixel_layout_of("yuv\0420p"), None);
}

#[test]
fn full_width_chroma_and_what_is_not_yuv_are_read_off_the_format_itself() {
    let layout = |name: &str| {
        pixel_layout_of(name).unwrap_or_else(|| panic!("{name} is unknown to this libavutil"))
    };
    for name in [
        "gbrp",
        "rgb24",
        "bgr0",
        "pal8",
        "gray",
        "gray10le",
        "ya8",
        "monow",
        "gbrp12le",
        "x2rgb10le",
    ] {
        assert!(not_yuv(&layout(name)), "{name}");
    }
    for name in [
        "yuv420p",
        "yuvj420p",
        "yuv444p10le",
        "nv12",
        "yuyv422",
        "yuva420p",
        "yuv440p",
    ] {
        assert!(!not_yuv(&layout(name)), "{name}");
    }
    for (name, full_width) in [
        ("yuv444p", true),
        ("yuv440p", true),
        ("yuvj440p", true),
        ("yuv422p", false),
        ("yuv411p", false),
        ("yuv420p", false),
    ] {
        assert_eq!(layout(name).log2_chroma_w == 0, full_width, "{name}");
    }
    assert_eq!(pixel_layout_of("no-such-format"), None);
}

fn aom_params() -> ffms2::FilmGrain {
    ffms2::FilmGrain {
        seed: 0x1_2345,
        y_points: vec![[0, 40], [255, 60]],
        uv_points: [vec![[128, 30]], vec![]],
        scaling_shift: 10,
        ar_coeff_lag: 1,
        ar_coeffs_y: [7; 24],
        ar_coeffs_uv: [[-3; 25], [99; 25]],
        ar_coeff_shift: 8,
        grain_scale_shift: 1,
        uv_mult: [-128, 42],
        uv_mult_luma: [64, 42],
        uv_offset: [-256, 42],
        overlap: true,
        ..Default::default()
    }
}

#[test]
fn grain_reads_as_coded_with_only_the_values_the_bitstream_carries() {
    let grain = coded_film_grain(&aom_params());
    assert_eq!(grain.seed, 0x2345);
    assert_eq!(
        grain.model,
        GrainModel {
            ar_coeff_lag: 1,
            ar_coeff_shift: 8,
            grain_scale_shift: 1,
            scaling_shift: 10,
            chroma_scaling_from_luma: false,
            overlap: true,
            cb_mult: 0,
            cb_luma_mult: 192,
            cb_offset: 0,
            cr_mult: 0,
            cr_luma_mult: 0,
            cr_offset: 0,
            y_points: vec![[0, 40], [255, 60]],
            cb_points: vec![[128, 30]],
            cr_points: vec![],
            ar_coeffs_y: vec![7; 4],
            ar_coeffs_cb: vec![-3; 5],
            ar_coeffs_cr: vec![0; 5],
        }
    );
}

#[test]
fn grain_without_luma_points_has_one_chroma_coefficient_less() {
    let mut p = aom_params();
    p.y_points.clear();
    p.chroma_scaling_from_luma = true;
    let model = coded_film_grain(&p).model;
    assert_eq!(model.ar_coeffs_y, vec![0; 4]);
    assert_eq!(model.ar_coeffs_cb, vec![-3, -3, -3, -3, 0]);
    assert_eq!(model.ar_coeffs_cr, vec![99, 99, 99, 99, 0]);
}
