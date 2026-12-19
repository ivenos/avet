use super::*;

#[test]
fn the_conversion_is_named_by_what_reaches_the_encoder() {
    let decoded = |bit_depth| PixelFormat {
        pix_fmt: 0,
        bit_depth,
    };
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
#[cfg(target_pointer_width = "64")]
fn the_frame_struct_is_laid_out_like_ffms_h() {
    use std::mem::{offset_of, size_of};
    assert_eq!(size_of::<FFMS_Frame>(), 256);
    assert_eq!(offset_of!(FFMS_Frame, content_light_level_average), 216);
    assert_eq!(offset_of!(FFMS_Frame, dolby_vision_rpu), 224);
    assert_eq!(offset_of!(FFMS_Frame, dolby_vision_rpu_size), 232);
    assert_eq!(offset_of!(FFMS_Frame, hdr10_plus), 240);
    assert_eq!(offset_of!(FFMS_Frame, hdr10_plus_size), 248);
}

#[test]
fn a_decoded_format_other_than_plain_420_at_8_or_10_bits_is_refused() {
    FFMS_INIT.call_once(|| unsafe { FFMS_Init(0, 0) });
    for (known, depth) in [("yuv420p", 8), ("yuvj420p", 8), ("yuv420p10le", 10)] {
        let raw = get_pixel_format(known);
        let detected = detect_pixel_format(raw).unwrap();
        assert_eq!(
            (detected.pix_fmt, detected.bit_depth),
            (raw, depth),
            "{known}"
        );
    }

    for name in ["nv12", "p010le", "yuva420p", "yuv420p12le", "yuv422p"] {
        let raw = get_pixel_format(name);
        assert!(raw >= 0, "{name} is unknown to this libavutil");
        assert_eq!(
            detect_pixel_format(raw).unwrap_err().to_string(),
            format!(
                "the video is {name}, and avet takes 4:2:0 at 8 or 10 bits only: convert the source to yuv420p or yuv420p10le first"
            )
        );
    }

    assert!(
        detect_pixel_format(-1)
            .unwrap_err()
            .to_string()
            .starts_with("the video has an unknown pixel format, and avet takes 4:2:0")
    );
}

fn frame_at(
    width: c_int,
    height: c_int,
    pix_fmt: c_int,
    data: [usize; 3],
    linesize: [c_int; 3],
) -> FFMS_Frame {
    let mut frame: FFMS_Frame = unsafe { std::mem::zeroed() };
    frame.encoded_width = width;
    frame.encoded_height = height;
    frame.encoded_pixel_format = pix_fmt;
    frame.scaled_width = 1280;
    frame.scaled_height = 720;
    for i in 0..3 {
        frame.data[i] = std::ptr::without_provenance(data[i]);
        frame.linesize[i] = linesize[i];
    }
    frame
}

fn output_of(pix_fmt: c_int, bit_depth: u32) -> VideoInfo {
    VideoInfo {
        width: 1280,
        height: 720,
        fps_num: 24,
        fps_den: 1,
        sar_num: 1,
        sar_den: 1,
        num_frames: 1,
        pixel_format: PixelFormat { pix_fmt, bit_depth },
        rotated_or_mirrored: false,
    }
}

#[test]
fn a_frame_ffms2_left_at_another_size_or_format_is_not_read_as_the_output() {
    FFMS_INIT.call_once(|| unsafe { FFMS_Init(0, 0) });
    let yuv420 = get_pixel_format("yuv420p");
    let info = output_of(yuv420, 8);
    let base = 0x10_0000;
    let scaler_buffer = [base, base + 1280 * 720, base + 1280 * 720 + 640 * 360];

    assert!(VideoSource::holds_output(
        &frame_at(
            1280,
            720,
            yuv420,
            [base, 0x90_0000, 0xA0_0000],
            [1312, 656, 656]
        ),
        &info
    ));
    assert!(VideoSource::holds_output(
        &frame_at(
            1280,
            720,
            get_pixel_format("yuvj420p"),
            [base, 0x90_0000, 0xA0_0000],
            [1312, 656, 656]
        ),
        &info
    ));
    assert!(VideoSource::holds_output(
        &frame_at(1280, 64, yuv420, scaler_buffer, [1280, 640, 640]),
        &info
    ));
    assert!(VideoSource::holds_output(
        &frame_at(1920, 1080, yuv420, scaler_buffer, [1280, 640, 640]),
        &info
    ));
    assert!(VideoSource::holds_output(
        &frame_at(
            1280,
            720,
            get_pixel_format("yuv444p"),
            scaler_buffer,
            [1280, 640, 640]
        ),
        &info
    ));

    assert!(!VideoSource::holds_output(
        &frame_at(
            1280,
            64,
            yuv420,
            [base, 0x90_0000, 0xA0_0000],
            [1312, 656, 656]
        ),
        &info
    ));
    assert!(!VideoSource::holds_output(
        &frame_at(
            1920,
            720,
            yuv420,
            [base, base + 1920 * 720, base + 1920 * 720 + 960 * 360],
            [1920, 960, 960]
        ),
        &info
    ));
    assert!(!VideoSource::holds_output(
        &frame_at(
            1280,
            720,
            get_pixel_format("yuv422p"),
            [base, 0x90_0000, 0xA0_0000],
            [1312, 656, 656]
        ),
        &info
    ));
}

#[test]
fn the_scaler_buffer_of_a_ten_bit_output_has_two_bytes_a_sample() {
    FFMS_INIT.call_once(|| unsafe { FFMS_Init(0, 0) });
    let info = output_of(get_pixel_format("yuv420p10le"), 10);
    let base = 0x10_0000;
    let buffer = [base, base + 2560 * 720, base + 2560 * 720 + 1280 * 360];
    assert!(VideoSource::holds_output(
        &frame_at(
            640,
            360,
            get_pixel_format("yuv420p"),
            buffer,
            [2560, 1280, 1280]
        ),
        &info
    ));
    assert!(!VideoSource::holds_output(
        &frame_at(
            640,
            360,
            get_pixel_format("yuv420p"),
            buffer,
            [1280, 640, 640]
        ),
        &info
    ));
}

#[test]
fn a_format_name_with_a_nul_is_no_format() {
    assert_eq!(get_pixel_format("yuv420p\0"), -1);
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
        assert!(layout(name).not_yuv(), "{name}");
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
        assert!(!layout(name).not_yuv(), "{name}");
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

fn aom_params() -> AVFilmGrainAOMParams {
    let mut p: AVFilmGrainAOMParams = unsafe { std::mem::zeroed() };
    p.num_y_points = 2;
    p.y_points[..3].copy_from_slice(&[[0, 40], [255, 60], [9, 9]]);
    p.num_uv_points = [1, 0];
    p.uv_points[0][..2].copy_from_slice(&[[128, 30], [9, 9]]);
    p.uv_points[1][0] = [9, 9];
    p.scaling_shift = 10;
    p.ar_coeff_lag = 1;
    p.ar_coeffs_y = [7; 24];
    p.ar_coeffs_uv = [[-3; 25], [99; 25]];
    p.ar_coeff_shift = 8;
    p.grain_scale_shift = 1;
    p.uv_mult = [-128, 42];
    p.uv_mult_luma = [64, 42];
    p.uv_offset = [-256, 42];
    p.overlap_flag = 1;
    p
}

#[test]
fn ffms2_grain_reads_as_coded_with_only_the_values_the_bitstream_carries() {
    let grain = aom_params().film_grain(0x1_2345);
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
fn ffms2_grain_without_luma_points_has_one_chroma_coefficient_less() {
    let mut p = aom_params();
    p.num_y_points = 0;
    p.chroma_scaling_from_luma = 1;
    let model = p.film_grain(1).model;
    assert_eq!(model.ar_coeffs_y, vec![0; 4]);
    assert_eq!(model.ar_coeffs_cb, vec![-3, -3, -3, -3, 0]);
    assert_eq!(model.ar_coeffs_cr, vec![99, 99, 99, 99, 0]);
}
