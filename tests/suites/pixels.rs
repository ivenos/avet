//! Pixel formats and color: bit depth, chroma subsampling, range, siting, HDR static metadata.

use std::path::PathBuf;

use avet_tests::{T, copy, mkdirs, read, write};
use rstest::rstest;

use crate::t;

const COLOR_ENTRY: &str =
    "stream=color_range,color_space,color_transfer,color_primaries,chroma_location";

fn extension(file: &str) -> &str {
    file.rsplit('.').next().unwrap_or(file)
}

fn encode(t: &T, fixture: &str, avet_lines: &str) -> (PathBuf, PathBuf) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    let src = t.fixture(fixture);
    copy(&src, &i.join(format!("p/test.{}", extension(fixture))));
    write(
        &i.join("p/encode.toml"),
        format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 40\n[avet]\n{avet_lines}\n"
        ),
    );
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 180);
    (o, src)
}

// HDR10: every static metadata value kept
#[rstest]
fn hdr_static(t: T) {
    let (o, src) = encode(&t, "pattern_hdr10.mkv", "");
    let out = o.join("test.mkv");
    t.assert_video_pix_fmt(&out, "yuv420p10le");
    t.assert_frames_match(&out, &src);
    t.assert_hdr_static_match(&out, &src);
    t.assert_stream_value(
        &out,
        "v:0",
        "stream=color_range,color_space,color_transfer,color_primaries",
        "tv bt2020nc smpte2084 bt2020",
    );
}

// top-left chroma siting survives
#[rstest]
fn topleft(t: T) {
    let (o, src) = encode(&t, "pattern_topleft.mkv", "");
    let out = o.join("test.mkv");
    t.assert_frames_match(&out, &src);
    t.assert_stream_value(&out, "v:0", COLOR_ENTRY, "tv bt709 bt709 bt709 topleft");
}

// a downscale keeps the chroma where the source has it
#[rstest]
#[case::left(0, "left")]
#[case::topleft(2, "topleft")]
fn scaled_chroma(t: T, #[case] coded: u8, #[case] location: &str) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    let out = o.join("test.mkv");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    let src = t.dir.join("source.mp4");
    t.ff()
        .arg("-i")
        .arg(t.fixture("chroma_edges.mkv"))
        .args("-c copy -bsf:v")
        .arg(format!("h264_metadata=chroma_sample_loc_type={coded}"))
        .arg(&src)
        .output();
    copy(&src, &i.join("p/test.mp4"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 1\n[avet]\nscale = 180\n",
    );
    t.avet(&i, &o).must_run(&out, 180);
    t.assert_frames_match_with(
        &out,
        &src,
        &format!("scale=320:180:flags=lanczos:in_chroma_loc={location}:out_chroma_loc={location}"),
        50.0,
    );
    t.assert_stream_value(&out, "v:0", "stream=chroma_location", location);
}

// what the supported sources leave out fails before the source is indexed, a frame rate avet counts from the index before the scenes are detected
#[rstest]
#[case::pattern_rgb("pattern_rgb.mkv", "the video is RGB", "indexing")]
#[case::pattern_gray("pattern_gray.mkv", "the video is grayscale", "indexing")]
#[case::color_full8("color_full8.mkv", "the video is full range", "indexing")]
#[case::color_mjpeg("color_mjpeg.avi", "the video is full range", "indexing")]
#[case::color_fcc("color_fcc.mkv", "the fcc color matrix", "indexing")]
#[case::color_240m("color_240m.mkv", "the smpte240m color matrix", "indexing")]
#[case::color_log100("color_log100.mkv", "a logarithmic transfer", "indexing")]
#[case::pattern_422("pattern_422.mkv", "the video is yuv422p10le", "indexing")]
#[case::pattern_444("pattern_444.mkv", "the video is yuv444p", "indexing")]
#[case::pattern_12bit("pattern_12bit.mkv", "the video is yuv420p12le", "indexing")]
#[case::pattern_dv("pattern_dv.avi", "the video is yuv411p", "indexing")]
#[case::pattern_pixcrop(
    "pattern_pixcrop.mkv",
    "the video is cropped by its container",
    "indexing"
)]
#[case::pattern_120fps(
    "pattern_120fps.mkv",
    "frames per second on average, and avet takes up to 60 only",
    "scene detection"
)]
fn refused(t: T, #[case] fixture: &str, #[case] message: &str, #[case] step: &str) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    copy(
        &t.fixture(fixture),
        &i.join(format!("p/test.{}", extension(fixture))),
    );
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 55\n",
    );
    t.avet(&i, &o).run_timed(60, "job failed");
    t.assert_log_contains(message);
    t.assert_log_not_contains(step);
    t.assert_file_exists(&o.join(".avet_test/.failed"));
    t.assert_file_not_exists(&o.join("test.mkv"));
}

// interlaced: one frame per frame, fields kept apart; flagged alone, left as it is
#[rstest]
fn interlaced(t: T) {
    let (o, src) = encode(&t, "pattern_interlaced.mkv", "keep_temp = true");
    let out = o.join("test.mkv");
    t.assert_log_contains("interlaced, top field first");
    t.assert_frames_match_with(
        &out,
        &src,
        "bwdif=mode=send_frame:parity=tff:deint=all",
        26.0,
    );
    t.assert_frame_times_match(&out, &src);
    if read(&o.join(".avet_test/interlace.cache")).trim_end_matches('\n') != "tff" {
        t.fail("interlaced: not detected as top field first");
    }
}

#[rstest]
fn interlaced_bff(t: T) {
    let (o, src) = encode(&t, "pattern_interlaced_bff.mkv", "");
    let out = o.join("test.mkv");
    t.assert_log_contains("interlaced, bottom field first");
    t.assert_frames_match_with(
        &out,
        &src,
        "bwdif=mode=send_frame:parity=bff:deint=all",
        26.0,
    );
    t.assert_frame_times_match(&out, &src);
}

#[rstest]
fn interlaced_scaled(t: T) {
    let (o, src) = encode(&t, "pattern_interlaced.mkv", "scale = 90");
    // Downscaled chroma costs a few dB, more on arm64.
    t.assert_frames_match_with(
        &o.join("test.mkv"),
        &src,
        "bwdif=mode=send_frame:parity=tff:deint=all,scale=160:90:flags=lanczos",
        22.0,
    );
}

#[rstest]
fn flagged(t: T) {
    let (o, src) = encode(&t, "pattern_flagged.mkv", "keep_temp = true");
    t.assert_log_contains("flagged interlaced, but the frames are not");
    t.assert_frames_match(&o.join("test.mkv"), &src);
    if read(&o.join(".avet_test/interlace.cache")).trim_end_matches('\n') != "progressive" {
        t.fail("flagged: deinterlaced although the frames are progressive");
    }
}

// film frames 90 to 212 with soft telecine between interlaced video: left as they are, in even steps
#[rstest]
fn hybrid(t: T) {
    let (o, src) = encode(&t, "pattern_hybrid.mkv", "");
    let out = o.join("test.mkv");
    t.assert_log_contains("soft telecine in parts of the video");
    t.assert_log_contains("interlaced, top field first");
    t.assert_frames_match_with(
        &out,
        &src,
        "bwdif=mode=send_frame:parity=tff:deint=all:enable='not(between(n,91,213))'",
        26.0,
    );
    let times = t.frame_times(&out);
    for (frame, step) in times.windows(2).enumerate() {
        let ms = step[1] - step[0];
        let uneven = if (90..=212).contains(&frame) {
            !(41.0..=42.6).contains(&ms)
        } else {
            !(32.8..=34.2).contains(&ms)
        };
        if uneven {
            t.fail(format!("hybrid: frame {frame} lasts {ms:.1} ms"));
            break;
        }
    }
}

// a chunk that ends one frame after the film frames: its last frame is deinterlaced too
#[rstest]
fn hybrid_chunk_end(t: T) {
    write(
        &t.dir.join("out/.avet_test/scenes.json"),
        "[{\"index\":0,\"start_frame\":0,\"end_frame\":213},{\"index\":1,\"start_frame\":214,\"end_frame\":302}]\n",
    );
    let (o, src) = encode(&t, "pattern_hybrid.mkv", "");
    t.assert_log_contains("reusing scenes.json");
    t.assert_frames_match_with(
        &o.join("test.mkv"),
        &src,
        "bwdif=mode=send_frame:parity=tff:deint=all:enable='not(between(n,91,212))'",
        26.0,
    );
}

// an interlace check that cannot be saved still deinterlaces
#[rstest]
fn interlace_cache_dir(t: T) {
    mkdirs(&t.dir.join("out/.avet_test/interlace.cache"));
    let (o, src) = encode(&t, "pattern_interlaced.mkv", "");
    t.assert_log_contains("could not write interlace cache");
    t.assert_frames_match_with(
        &o.join("test.mkv"),
        &src,
        "bwdif=mode=send_frame:parity=tff:deint=all",
        26.0,
    );
}

// bit_depth converts without touching the picture
#[rstest]
fn up8to10(t: T) {
    let (o, src) = encode(&t, "pattern.mkv", "bit_depth = 10");
    let out = o.join("test.mkv");
    t.assert_video_pix_fmt(&out, "yuv420p10le");
    t.assert_frames_match(&out, &src);
}

// 8-bit chroma, dithered differently by avet and by the reference conversion.
#[rstest]
fn down10to8(t: T) {
    let (o, src) = encode(&t, "pattern_hdr10.mkv", "bit_depth = 8");
    let out = o.join("test.mkv");
    t.assert_video_pix_fmt(&out, "yuv420p");
    t.assert_frames_match_with(&out, &src, "null", 26.0);
}

// the color description stays: SD primaries, HLG, center siting
#[rstest]
#[case::color_pal("color_pal.mkv")]
#[case::color_ntsc("color_ntsc.mkv")]
#[case::color_center("color_center.mkv")]
#[case::hlg("hlg.mkv")]
fn color(t: T, #[case] fixture: &str) {
    let (o, src) = encode(&t, fixture, "");
    let out = o.join("test.mkv");
    t.assert_frames_match(&out, &src);
    let color = t.stream_value(&src, "v:0", COLOR_ENTRY);
    if color == "-" || color.matches("unknown").count() >= 3 {
        t.fail(format!("{fixture} carries no color description to keep"));
    }
    t.assert_stream_value(&out, "v:0", COLOR_ENTRY, &color);
}
