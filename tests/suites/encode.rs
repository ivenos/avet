use std::path::Path;

use avet_tests::number;
use avet_tests::{Job, T, copy};
use rstest::rstest;

use crate::t;

fn setup(t: &T, profile: &str) -> Job {
    let job = t.job();
    job.write_profile(profile);
    job
}

fn setup_with(t: &T, fixture: &str, profile: &str) -> Job {
    let job = setup(t, profile);
    copy(&t.fixture(fixture), &job.source("test.mkv"));
    job
}

fn keyframes(t: &T, job: &Job) -> String {
    t.keyframe_indices(&job.result())
        .iter()
        .map(|frame| format!("{frame} "))
        .collect()
}

// output video codec is av1
#[rstest]
fn codec(t: T) {
    let job = setup(
        &t,
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.mkvmerge()
        .args("-q -o")
        .arg(job.source("test.mkv"))
        .args("--default-track-flag 0:yes --language 0:jpn")
        .arg(t.fixture("sdr_simple.mkv"))
        .output();
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_video_codec(&job.result(), "av1");
    t.assert_stream_value(
        &job.result(),
        "v:0",
        "stream_disposition=default:stream_tags=language",
        "1 jpn",
    );
}

// manual keyint in encoder_params wins over auto-keyint, which the log leaves out
#[rstest]
fn keyint_override(t: T) {
    let job = setup_with(
        &t,
        "sdr_simple.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\nkeyint = 240\n[avet]\nkeyint = true\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_not_contains("auto-keyint");
    t.assert_log_contains("keyint=240");
    t.assert_log_not_contains("keyint=120");
}

// auto-HDR param skipped when encoder_params has the same key
#[rstest]
fn hdr_override(t: T) {
    let job = setup_with(
        &t,
        "hdr10.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset           = 12\ncrf              = 50\ncolor-primaries  = 1\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("color-primaries=1");
    t.assert_color_primaries(&job.result(), "bt709");
}

// auto-keyint with no manual override: a keyframe every five seconds
#[rstest]
fn auto_keyint(t: T) {
    let job = setup_with(
        &t,
        "sdr_simple.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeyint = true\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("auto-keyint: 120");
    let keyframes = keyframes(&t, &job);
    if keyframes != "0 120 " {
        t.fail(format!(
            "auto-keyint: keyframes at [{keyframes}], expected 0 and 120"
        ));
    }
}

// a manual keyint reaches the bitstream too
#[rstest]
fn manual_keyint(t: T) {
    let job = setup_with(
        &t,
        "sdr_simple.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\nkeyint = 30\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    let keyframes = keyframes(&t, &job);
    if keyframes != "0 30 60 90 120 150 180 210 " {
        t.fail(format!(
            "keyint=30: keyframes at [{keyframes}], expected every 30 frames"
        ));
    }
}

// bit_depth: 8 to 10 bits and back, conversion logged; a matching depth logs none
#[rstest]
fn depth_8to10(t: T) {
    let job = setup_with(
        &t,
        "sdr_simple.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nbit_depth = 10\n[scene_detection]\nextra_split = 24\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_video_pix_fmt(&job.result(), "yuv420p10le");
    t.assert_log_contains("[test] bit-depth conversion: 8-bit to 10-bit");
    if t.logs_raw()
        .lines()
        .filter(|line| line.contains("bit-depth conversion"))
        .count()
        != 1
    {
        t.fail("bit_depth 8 to 10: the conversion is not logged once per file");
    }
}

#[rstest]
fn depth_10to8(t: T) {
    let job = setup_with(
        &t,
        "hdr10.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nbit_depth = 8\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_video_pix_fmt(&job.result(), "yuv420p");
    t.assert_log_contains("bit-depth conversion: 10-bit to 8-bit");
}

#[rstest]
fn depth_matching(t: T) {
    let job = setup_with(
        &t,
        "sdr_simple.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nbit_depth = 8\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_video_pix_fmt(&job.result(), "yuv420p");
    t.assert_log_not_contains("bit-depth conversion");
}

// SVT-AV1-Essential turns 8-bit into 10-bit without bit_depth, and the log says so
#[rstest]
fn essential_8bit(t: T) {
    let job = setup_with(
        &t,
        "sdr_simple.mkv",
        "encoder = \"svt-av1-essential\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_video_pix_fmt(&job.result(), "yuv420p10le");
    t.assert_log_contains("[test] bit-depth conversion: 8-bit to 10-bit");
}

// video = copy: video kept, only audio re-encoded, no encoder needed
#[rstest]
fn video_copy(t: T) {
    let job = setup_with(
        &t,
        "sdr_named_audio.mkv",
        "[avet]\nvideo = \"copy\"\n[audio]\nmode    = \"encode\"\ncodec   = \"libopus\"\nbitrate = \"256k\"\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("copy video");
    t.assert_video_codec(&job.result(), "h264");
    t.assert_audio_codec(&job.result(), 0, "opus");
    t.assert_audio_title(&job.result(), 0, "Deutsch Dolby Digital 5.1 (Opus)");
}

// variable frame rate: the output keeps the source timestamps
#[rstest]
fn vfr(t: T) {
    let job = setup_with(
        &t,
        "sdr_vfr.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("variable frame rate");
    t.assert_video_frames(&job.result(), 180);
    let listing = t
        .ffprobe()
        .args("-v error -select_streams v:0 -show_entries packet=pts_time -of csv=p=0")
        .arg(job.result())
        .stdout();
    let mut times: Vec<&str> = listing.lines().collect();
    times.sort_by(|a, b| number(a).total_cmp(&number(b)).then_with(|| a.cmp(b)));
    let picked = [times.get(60), times.get(179)];
    let pts: String = picked
        .iter()
        .flatten()
        .map(|time| format!("{time} "))
        .collect();
    let within = |time: Option<&&str>, low: f64, high: f64| {
        time.is_some_and(|time| number(time) > low && number(time) < high)
    };
    if !(within(picked[0], 1.99, 2.01) && within(picked[1], 3.97, 3.99)) {
        t.fail(format!(
            "vfr: frames 60 and 179 at {pts}s, expected 2.0 and 3.983"
        ));
    }
}

// on a single CPU SvtAv1EncApp needs a level of parallelism, or it crashes
#[rstest]
fn single_cpu(t: T) {
    let job = setup_with(
        &t,
        "sdr_simple.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&job.input, &job.output)
        .cpuset("0")
        .must_run(&job.result(), 180);
    t.assert_log_contains("lp=1");
}

// what the decoder hands out other than plain 4:2:0 fails before the encode
#[rstest]
fn decoded_format(t: T) {
    let job = setup(
        &t,
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 24 -c:v ffv1 -pix_fmt yuva420p")
        .arg(job.source("test.mkv"))
        .output();
    t.avet(&job.input, &job.output).run_timed(60, "job failed");
    t.assert_log_contains("the video is yuva420p, and avet takes 4:2:0 at 8 or 10 bits only");
    t.assert_log_not_contains("scene detection");
    t.assert_file_exists(&job.state(".failed"));
    t.assert_file_not_exists(&job.result());
}

fn film_grain(t: &T, file: &Path) -> Vec<String> {
    t.ffprobe()
        .args("-v error -export_side_data film_grain -select_streams v:0 -show_entries")
        .arg("frame=media_type:frame_side_data=seed,chroma_scaling_from_luma,scaling_shift,ar_coeff_lag,ar_coeff_shift,grain_scale_shift,overlap_flag,limit_output_range:frame_side_data_component=y_points_value,y_points_scaling,ar_coeffs_y,uv_points_value,uv_points_scaling,ar_coeffs_uv,uv_mult,uv_mult_luma,uv_offset")
        .args("-of compact=p=0:nk=1")
        .arg(file)
        .stdout()
        .lines()
        .map(str::to_string)
        .collect()
}

// an AV1 source's film grain reaches every output frame with its seed, across chunks and over the profile's
#[rstest]
#[case::svt_av1("svt-av1")]
#[case::svt_av1_hdr("svt-av1-hdr")]
#[case::svt_av1_essential("svt-av1-essential")]
fn source_film_grain(t: T, #[case] encoder: &str) {
    let job = setup_with(
        &t,
        "av1_grain.mkv",
        &format!(
            "encoder = \"{encoder}\"\n[encoder_params]\npreset = 12\ncrf = 50\nfilm-grain = 8\n[scene_detection]\nextra_split = 24\n"
        ),
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains(
        "film grain: the source's own is carried over in place of encoder_params.film-grain",
    );
    t.assert_log_not_contains("film-grain=8");
    let source = film_grain(&t, &t.fixture("av1_grain.mkv"));
    let output = film_grain(&t, &job.result());
    if source.len() != 48 || source[0] == "video" || source[20] == "video" || source[36] != "video"
    {
        t.fail(format!(
            "{encoder}: av1_grain.mkv has grain [{}]",
            source.join(", ")
        ));
    }
    let differ: Vec<usize> = (0..source.len().max(output.len()))
        .filter(|&frame| source.get(frame) != output.get(frame))
        .collect();
    if !differ.is_empty() {
        t.fail(format!(
            "{encoder}: the film grain of frames {differ:?} differs from the source's, first {:?} against {:?}",
            output.get(differ[0]),
            source.get(differ[0])
        ));
    }
}
