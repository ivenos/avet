//! Containers and GOP structures, checked against the lossless pattern each fixture was made from.

use std::path::PathBuf;

use avet_tests::{Job, T, copy, number, write};
use rstest::rstest;

use crate::t;

const ENCODE: &str = "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 40\n[scene_detection]\nextra_split = 24\n";

fn extension(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or_default()
}

fn mode_profile(mode: &str) -> &'static str {
    if mode == "copy" {
        "[avet]\nvideo = \"copy\"\n"
    } else {
        ENCODE
    }
}

fn run(t: &T, name: &str, fixture: &str, profile: &str) -> (Job, PathBuf) {
    let job = t.job_in(name);
    let source = t.fixture(fixture);
    copy(
        &source,
        &job.source(&format!("test.{}", extension(fixture))),
    );
    job.write_profile(profile);
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    (job, source)
}

fn listed(events: &[(f64, String, &str)]) -> String {
    events
        .iter()
        .map(|event| format!("{:.3} {} {}", event.0, event.1, event.2))
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_reaching_cues(t: &T, job: &Job, label: &str) {
    let near = |a: f64, b: f64, within: f64| a - b <= within && b - a <= within;
    let events = t.subtitle_events(&job.result(), "s:0");
    let reached = match events.as_slice() {
        [first, second] => {
            near(first.0, 0.0, 0.002)
                && near(number(&first.1), 1000.0, 2.0)
                && near(second.0, 2.0, 0.002)
                && near(number(&second.1), 500.0, 2.0)
        }
        _ => false,
    };
    if !reached {
        t.fail(format!(
            "reaching {label}: the cues are {}",
            listed(&events)
        ));
    }
    let text = t.subtitle_text(&job.result(), "s:0").join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text != "Reaches. Inside." {
        t.fail(format!("reaching {label}: the text is {text}"));
    }
}

// an MPEG-TS whose timestamps wrap a minute in
#[rstest]
fn wrap(t: T) {
    let (job, source) = run(&t, "wrap", "gop_wrap.m2ts", ENCODE);
    t.assert_frames_match(&job.result(), &t.fixture("long.mkv"));
    t.assert_frame_times_match(&job.result(), &t.fixture("long.mkv"));
    t.assert_av_sync(&job.result(), &t.fixture("long.mkv"), 0);
    t.assert_subtitle_events_match(&job.result(), "s:0", &source, "s:0");
}

// chunks start inside open GOPs, B-frame pyramids and CRA pictures, in every container
#[rstest]
#[case::h264_mkv("gop_h264.mkv")]
#[case::h264_mp4("gop_h264.mp4")]
#[case::h264_ts("gop_h264.ts")]
#[case::h264_flv("gop_h264.flv")]
#[case::h264_mov("gop_h264.mov")]
#[case::hevc_ts("gop_hevc.ts")]
#[case::mpeg2_m2ts("gop_mpeg2.m2ts")]
#[case::mpeg4_avi("gop_mpeg4.avi")]
#[case::vp9_webm("gop_vp9.webm")]
#[case::wrap_early("gop_wrap_early.ts")]
fn gop(t: T, #[case] fixture: &str) {
    let master = t.fixture("pattern.mkv");
    let (job, _) = run(&t, fixture, fixture, ENCODE);
    t.assert_frames_match(&job.result(), &master);
    t.assert_frame_times_match(&job.result(), &master);
    t.assert_av_sync(&job.result(), &master, 0);
    t.assert_decodes_cleanly(&job.result());
    if fixture == "gop_mpeg4.avi" {
        t.assert_log_contains("AVI with B-frames: working from a Matroska copy of the video");
    }
}

// H.264 with an intra refresh in place of key frames
#[rstest]
fn intra_refresh(t: T) {
    let job = t.job();
    let source = t.dir.join("refresh.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 240 -pix_fmt yuv420p")
        .args("-c:v libx264 -preset veryfast -crf 14 -g 48 -x264-params intra-refresh=1")
        .arg(&source)
        .output();
    copy(&source, &job.source("test.mkv"));
    job.write_profile(ENCODE);
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_frames_match(&job.result(), &source);
}

// VP8 whose alternate reference frames are packets of their own and never shown
#[rstest]
fn vp8_alt_ref(t: T) {
    let job = t.job();
    let source = t.dir.join("alt.webm");
    let shown = t.dir.join("shown.mkv");
    for pass in ["1", "2"] {
        t.ff()
            .args("-y -f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 200 -pix_fmt yuv420p")
            .args("-c:v libvpx -b:v 300k -maxrate 1000k -deadline good -cpu-used 0 -g 100")
            .args("-auto-alt-ref 1 -lag-in-frames 25 -arnr-maxframes 7 -arnr-strength 5")
            .args("-passlogfile")
            .arg(t.dir.join("vp8"))
            .args("-pass")
            .arg(pass)
            .arg(&source)
            .output();
    }
    t.ff()
        .arg("-i")
        .arg(&source)
        .args("-c:v ffv1")
        .arg(&shown)
        .output();
    if t.packet_count(&source) == t.packet_count(&shown) {
        t.fail("VP8: the source has no alternate reference frames");
    }
    copy(&source, &job.source("test.webm"));
    job.write_profile(ENCODE);
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_frames_match(&job.result(), &shown);
}

// AVCHD's .MTS and HDV's .m2t are transport streams like .ts
#[rstest]
#[case::mts("MTS", "gop_mpeg2.m2ts")]
#[case::m2t("m2t", "gop_h264.ts")]
fn ts_extension(t: T, #[case] extension: &str, #[case] fixture: &str) {
    let job = t.job();
    copy(
        &t.fixture(fixture),
        &job.source(&format!("test.{extension}")),
    );
    job.write_profile(ENCODE);
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_frames_match(&job.result(), &t.fixture("pattern.mkv"));
}

// an MP4 cut behind a keyframe: what the edit list hides stays hidden
// The cut starts the sound at 3.3 s and the picture at frame 80, 33 ms apart, as in the source.
#[rstest]
fn cut(t: T) {
    let (job, source) = run(&t, "cut", "gop_cut.mp4", ENCODE);
    t.assert_frames_match(&job.result(), &t.fixture("pattern_from80.mkv"));
    t.assert_frame_times_match(&job.result(), &t.fixture("pattern_from80.mkv"));
    t.assert_av_sync(&job.result(), &source, 0);
    t.assert_subtitle_events_match(&job.result(), "s:0", &source, "s:0");
}

// a subtitle that starts before picture and sound leaves all three in step
#[rstest]
fn early(
    t: T,
    #[values("srt.mkv", "pgs.mkv", "text.mp4", "text.mov")] source: &str,
    #[values("copy", "encode")] mode: &str,
) {
    let file = t.fixture(&format!("subs_early_{source}"));
    let job = t.job();
    copy(&file, &job.source(&format!("test.{}", extension(source))));
    job.write_profile(mode_profile(mode));
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_av_sync(&job.result(), &file, 0);
    t.assert_subtitle_events_match_from_picture(&job.result(), "s:0", &file, "s:0");
}

// a text cue from before the picture that reaches into it starts at the first picture, one that ends earlier stays out
#[rstest]
fn reaching(
    t: T,
    #[values("reach.mkv", "reach.mp4", "reach.mov")] source: &str,
    #[values("copy", "encode")] mode: &str,
) {
    let file = t.fixture(&format!("subs_{source}"));
    let job = t.job();
    copy(&file, &job.source(&format!("test.{}", extension(source))));
    job.write_profile(mode_profile(mode));
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_av_sync(&job.result(), &file, 0);
    assert_reaching_cues(&t, &job, &format!("{source} {mode}"));
}

// with sound before the picture, the cues before the picture go and the one that reaches in starts at it
#[rstest]
fn reaching_order(t: T) {
    let job = t.job();
    let srt = t.dir.join("order.srt");
    let source = t.dir.join("order.mkv");
    write(
        &srt,
        "1\n00:00:02,000 --> 00:00:06,000\nReaches.\n\n2\n00:00:02,500 --> 00:00:02,800\nGone.\n\n3\n00:00:03,500 --> 00:00:03,900\nBetween.\n\n4\n00:00:07,000 --> 00:00:07,500\nInside.\n\n",
    );
    t.mkvmerge()
        .args("-q -o")
        .arg(job.source("test.mkv"))
        .args("--sync 0:5000 --sync 1:3000")
        .arg(t.fixture("gop_h264.mkv"))
        .arg(&srt)
        .output();
    copy(&job.source("test.mkv"), &source);
    job.write_profile("[avet]\nvideo = \"copy\"\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_av_sync(&job.result(), &source, 0);
    assert_reaching_cues(&t, &job, "order");
}

// the same for cues that start after the sound or lead the picture by less than a second
#[rstest]
fn reaching_late(
    t: T,
    #[values("after_sound.mkv", "lead.mkv")] source: &str,
    #[values("copy", "encode")] mode: &str,
) {
    let file = t.fixture(&format!("subs_reach_{source}"));
    let job = t.job();
    copy(&file, &job.source("test.mkv"));
    job.write_profile(mode_profile(mode));
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_av_sync(&job.result(), &file, 0);
    assert_reaching_cues(&t, &job, &format!("{source} {mode}"));
}

// a bitmap cue still on screen at the first picture starts at it, from Matroska and MPEG-TS
#[rstest]
fn bitmap_reaching(
    t: T,
    #[values("pgs_reach.mkv", "pgs_reach.m2ts")] source: &str,
    #[values("copy", "encode")] mode: &str,
) {
    let file = t.fixture(&format!("subs_{source}"));
    let job = t.job();
    copy(&file, &job.source(&format!("test.{}", extension(source))));
    job.write_profile(mode_profile(mode));
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_av_sync(&job.result(), &file, 0);
    let events = t.subtitle_events(&job.result(), "s:0");
    let mut expected = Vec::new();
    let mut held = None;
    for event in t.subtitle_events(&file, "s:0") {
        if event.0 < 0.0 {
            held = Some((0.0, event.1, event.2));
            continue;
        }
        expected.extend(held.take());
        expected.push(event);
    }
    expected.extend(held);
    let same = !events.is_empty()
        && events.len() == expected.len()
        && events
            .iter()
            .zip(&expected)
            .all(|(a, b)| (a.0 - b.0).abs() <= 0.002 && a.1 == b.1 && a.2 == b.2);
    if !same {
        t.fail(format!(
            "bitmap reaching {source} {mode}: the cues are {}, expected {}",
            listed(&events),
            listed(&expected)
        ));
    }
}
