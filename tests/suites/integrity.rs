//! End-to-end integrity: every frame, timestamp, sample, subtitle, chapter and attachment.

use std::path::{Path, PathBuf};

use avet_tests::number;
use avet_tests::{T, write};
use rstest::rstest;

use crate::t;

fn source(t: &T) -> PathBuf {
    t.fixture("pattern.mkv")
}

fn assert_everything_but_video_kept(t: &T, out: &Path) {
    let source = source(t);
    t.assert_frame_times_match(out, &source);
    t.assert_av_sync(out, &source, 0);
    t.assert_av_sync(out, &source, 1);
    for spec in ["a:0", "a:1", "s:0", "s:1", "s:2"] {
        t.assert_packets_identical(out, spec, &source, spec);
        t.assert_stream_times_match(out, spec, &source, spec);
    }
    t.assert_tracks_match(out, &source, "a");
    t.assert_tracks_match(out, &source, "s");
    t.assert_chapters_match(out, &source);
    t.assert_attachments_match(out, &source);
    t.assert_decodes_cleanly(out);
}

#[rstest]
fn encoders(t: T) {
    for encoder in ["svt-av1", "svt-av1-hdr", "svt-av1-essential"] {
        // ten chunks or more: nothing lost, doubled, reordered or shifted anywhere
        let job = t.job_in(encoder);
        avet_tests::copy(&source(&t), &job.input.join("p/test.mkv"));
        write(
            &job.profile(),
            format!(
                r#"encoder = "{encoder}"
[encoder_params]
preset = 8
crf    = 40
[avet]
keep_temp = true
[scene_detection]
extra_split = 24
"#
            ),
        );
        t.avet(&job.input, &job.output).must_run(&job.result(), 180);
        let chunks = t.log_capture(r"\] ([0-9]*) chunks$");
        if chunks.parse::<u64>().unwrap_or(0) < 10 {
            t.fail(format!(
                "{encoder}: expected at least 10 chunks, got '{chunks}'"
            ));
        }
        t.assert_video_codec(&job.result(), "av1");
        t.assert_frames_match(&job.result(), &source(&t));
        assert_everything_but_video_kept(&t, &job.result());
        t.assert_keyframes_at_chunks(&job.result(), &job.output.join(".avet_test/scenes.json"));
        t.assert_log_not_contains(" WARN ");
        t.assert_log_not_contains("luminance-qp-bias");
        t.assert_seeks_land_on_frames(&job.result());
        // The source is archived, not rewritten.
        t.assert_same_bytes(&job.input.join("processed/test.mkv"), &source(&t));
    }

    for fork in ["svt-av1-hdr", "svt-av1-essential"] {
        if t.packet_hashes(&t.dir.join("svt-av1/out/test.mkv"), "v:0")
            == t.packet_hashes(&t.dir.join(fork).join("out/test.mkv"), "v:0")
        {
            t.fail(format!(
                "svt-av1 and {fork} produced the same bitstream - both ran the same binary"
            ));
        }
    }
}

// video = copy: the video stream comes through bit for bit
#[rstest]
fn copy(t: T) {
    let job = t.job();
    avet_tests::copy(&source(&t), &job.input.join("p/test.mkv"));
    write(
        &job.profile(),
        r#"[avet]
video = "copy"
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_packets_identical(&job.result(), "v:0", &source(&t), "v:0");
    assert_everything_but_video_kept(&t, &job.result());
}

// re-encoded audio keeps its sync, and a lossless target keeps every sample
#[rstest]
fn audio(t: T) {
    let job = t.job();
    avet_tests::copy(&source(&t), &job.input.join("p/test.mkv"));
    write(
        &job.profile(),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 8
crf    = 40
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "128k"
[audio.lossless]
codec   = "flac"
options = { compression_level = 12 }
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_codec(&job.result(), 0, "flac");
    t.assert_audio_codec(&job.result(), 1, "opus");
    t.assert_track_flags_match(&job.result(), &source(&t), "a");
    t.assert_audio_title(&job.result(), 0, "English (FLAC)");
    t.assert_audio_title(&job.result(), 1, "Kommentar (Opus)");
    t.assert_audio_samples_identical(&job.result(), &source(&t), 0);
    t.assert_av_sync(&job.result(), &source(&t), 0);
    t.assert_av_sync(&job.result(), &source(&t), 1);
    t.assert_frames_match(&job.result(), &source(&t));
}

// every channel stays on its own channel through Opus
#[rstest]
#[case::layout_71("71")]
#[case::layout_51side("51side")]
fn tones(t: T, #[case] layout: &str) {
    let job = t.job();
    avet_tests::copy(
        &t.fixture(&format!("tones_{layout}.mkv")),
        &job.input.join("p/test.mkv"),
    );
    write(
        &job.profile(),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 8
crf    = 40
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "256k"
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_codec(&job.result(), 0, "opus");
    match layout {
        "71" => t.assert_channel_frequencies(
            &job.result(),
            0,
            &[300, 500, 700, 90, 1100, 1300, 1700, 1900],
        ),
        // Opus has no side channels: 5.1(side) comes out as 5.1 with them as the back pair.
        "51side" => {
            t.assert_channel_frequencies(&job.result(), 0, &[300, 500, 700, 90, 1700, 1900])
        }
        _ => {}
    }
}

fn join_files(parts: &[&Path], whole: &Path) {
    let mut bytes = Vec::new();
    for part in parts {
        bytes.extend(
            std::fs::read(part).unwrap_or_else(|error| panic!("{}: {error}", part.display())),
        );
    }
    write(whole, bytes);
}

fn segment(t: &T, color: &str, size: &str, seconds: &str, offset: &str, file: &Path) {
    t.ff()
        .args("-f lavfi -i")
        .arg(format!("color={color}:s={size}:r=24:d={seconds}"))
        .args("-c:v libx264 -preset veryfast -bf 3 -refs 3 -pix_fmt yuv420p")
        .args("-x264-params scenecut=0:keyint=100:repeat-headers=1 -f mpegts -output_ts_offset")
        .arg(offset)
        .arg(file)
        .output();
}

// a few frames FFMS2 leaves at a smaller size fail the job instead of reading past them
#[rstest]
fn short_size_change(t: T) {
    let job = t.job();
    let (a, b, c) = (t.dir.join("a.ts"), t.dir.join("b.ts"), t.dir.join("c.ts"));
    segment(&t, "gray", "1280x720", "1", "0", &a);
    segment(&t, "red", "1280x64", "0.125", "1", &b);
    segment(&t, "gray", "1280x720", "1", "1.125", &c);
    join_files(&[&a, &b, &c], &job.input.join("p/test.ts"));
    write(
        &job.profile(),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 40\n",
    );
    t.avet(&job.input, &job.output).run_timed(120, "job failed");
    t.assert_log_contains("FFMS2 did not scale");
    t.assert_file_exists(&job.output.join(".avet_test/.failed"));
    t.assert_file_not_exists(&job.result());
    t.assert_file_exists(&job.input.join("p/test.ts"));
}

// a lasting size change, which FFMS2 scales, keeps every frame and the whole picture
#[rstest]
fn lasting_size_change(t: T) {
    let job = t.job();
    let (a, b) = (t.dir.join("a.ts"), t.dir.join("b.ts"));
    segment(&t, "gray", "640x360", "2", "0", &a);
    segment(&t, "red", "320x180", "2", "2", &b);
    join_files(&[&a, &b], &job.input.join("p/test.ts"));
    write(
        &job.profile(),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 40\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_not_contains("FFMS2 did not scale");
    t.assert_video_frames(&job.result(), 96);
    t.assert_video_height(&job.result(), 360);
    let stats = t
        .ffmpeg()
        .args("-hide_banner -loglevel error -i")
        .arg(job.result())
        .arg("-vf")
        .arg(r"select=eq(n\,72),crop=iw:ih/2:0:ih/2,signalstats,metadata=print:file=-")
        .args("-frames:v 1 -f null -")
        .both();
    if !stats.contains("YMAX") {
        t.fail("lasting size change: no luma values for the scaled picture");
    }
    let (mut low, mut high) = (0.0, 0.0);
    for line in stats.lines() {
        let value = number(line.split('=').nth(1).unwrap_or_default());
        if line.contains("YMIN") {
            low = value;
        }
        if line.contains("YMAX") {
            high = value;
        }
    }
    let spread = high - low;
    if spread >= 40.0 {
        t.fail(format!(
            "lasting size change: the scaled picture is not flat (luma spread '{spread}')"
        ));
    }
}

fn letterboxed(t: &T, picture: &str, pad: &str, offset: &str, file: &Path) {
    t.ff()
        .args("-f lavfi -i")
        .arg(format!("testsrc2=s={picture}:r=24:d=2,pad={pad}:black"))
        .args("-c:v libx264 -preset veryfast -bf 3 -pix_fmt yuv420p")
        .args("-x264-params keyint=100:repeat-headers=1 -f mpegts -output_ts_offset")
        .arg(offset)
        .arg(file)
        .output();
}

// a lasting size change with crop = true: cropdetect and scene detection see the frames at the size FFMS2 scales them to
#[rstest]
fn lasting_size_change_cropped(t: T) {
    let job = t.job();
    let (a, b) = (t.dir.join("a.ts"), t.dir.join("b.ts"));
    letterboxed(&t, "640x272", "640:360:0:44", "0", &a);
    letterboxed(&t, "320x136", "320:180:0:22", "2", &b);
    join_files(&[&a, &b], &job.input.join("p/test.ts"));
    write(
        &job.profile(),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 40\n[avet]\ncrop = true\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_video_frames(&job.result(), 96);
    t.assert_video_height(&job.result(), 272);
}

fn format_segment(t: &T, color: &str, seconds: &str, pix_fmt: &str, offset: &str, file: &Path) {
    t.ff()
        .args("-f lavfi -i")
        .arg(format!("color={color}:s=1280x720:r=24:d={seconds}"))
        .args("-c:v libx264 -preset veryfast -bf 3 -refs 3 -pix_fmt")
        .arg(pix_fmt)
        .args("-x264-params scenecut=0:keyint=100:repeat-headers=1 -f mpegts -output_ts_offset")
        .arg(offset)
        .arg(file)
        .output();
}

fn chroma_spread(t: &T, file: &Path) -> i64 {
    let stats = t
        .ffmpeg()
        .args("-hide_banner -loglevel quiet -i")
        .arg(file)
        .args("-vf format=yuv420p,signalstats,metadata=print:file=- -f null -")
        .both();
    if !stats.contains("VMAX") {
        t.fail(format!("no chroma values for {}", file.display()));
    }
    let (mut u, mut v, mut most) = (0.0, 0.0, 0.0);
    for line in stats.lines() {
        let value = number(line.split('=').nth(1).unwrap_or_default());
        if line.contains("UMIN") {
            u = value;
        }
        if line.contains("UMAX") && value - u > most {
            most = value - u;
        }
        if line.contains("VMIN") {
            v = value;
        }
        if line.contains("VMAX") && value - v > most {
            most = value - v;
        }
    }
    most as i64
}

// three frames in another pixel format are converted from their own chroma planes
#[rstest]
fn short_format_change(t: T) {
    let job = t.job();
    let (a, b, c) = (t.dir.join("a.ts"), t.dir.join("b.ts"), t.dir.join("c.ts"));
    format_segment(&t, "gray", "1", "yuv420p", "0", &a);
    format_segment(&t, "red", "0.125", "yuv444p", "1", &b);
    format_segment(&t, "gray", "1", "yuv420p", "1.125", &c);
    join_files(&[&a, &b, &c], &job.input.join("p/test.ts"));
    write(
        &job.profile(),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 20\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    let spread = chroma_spread(&t, &job.result());
    if spread >= 40 {
        t.fail(format!(
            "short format change: chroma of a flat picture spreads over {spread}"
        ));
    }
}

// the first frames in another pixel format are read from their own planes
#[rstest]
fn format_change_at_start(t: T) {
    let job = t.job();
    let (a, b) = (t.dir.join("a.ts"), t.dir.join("b.ts"));
    format_segment(&t, "red", "0.125", "yuv420p", "0", &a);
    format_segment(&t, "gray", "1", "yuv444p", "0.125", &b);
    join_files(&[&a, &b], &job.input.join("p/test.ts"));
    write(
        &job.profile(),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 20\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    let spread = chroma_spread(&t, &job.result());
    if spread >= 40 {
        t.fail(format!(
            "format change at the start: chroma of a flat picture spreads over {spread}"
        ));
    }
}
