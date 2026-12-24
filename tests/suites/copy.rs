//! video = copy from every container, checked against the lossless pattern each fixture was made from.

use std::path::{Path, PathBuf};

use avet_tests::{T, copy, write};
use rstest::rstest;

use crate::t;

const COPY: &str = "[avet]\nvideo = \"copy\"\n";

fn run(t: &T, fixture: &str, profile: &str) -> PathBuf {
    let (i, o) = t.folders();
    let extension = fixture.rsplit('.').next().unwrap_or_default();
    copy(&t.fixture(fixture), &i.join(format!("p/test.{extension}")));
    write(&i.join("p/encode.toml"), profile);
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 300);
    o.join("test.mkv")
}

#[rstest]
fn wrap(t: T) {
    let out = run(&t, "gop_wrap.m2ts", COPY);
    let src = t.fixture("gop_wrap.m2ts");
    t.assert_frames_identical(&out, &src);
    t.assert_av_sync(&out, &t.fixture("long.mkv"), 0);
    t.assert_subtitle_events_match(&out, "s:0", &src, "s:0");
}

// the same pictures, still in sync where mkvmerge sets its own time zero, with the first video and audio track default
#[rstest]
#[case::gop_h264_mp4("gop_h264.mp4")]
#[case::gop_h264_flv("gop_h264.flv")]
#[case::gop_h264_ts("gop_h264.ts")]
#[case::gop_mpeg4_avi("gop_mpeg4.avi")]
fn container(t: T, #[case] fixture: &str) {
    let out = run(&t, fixture, COPY);
    t.assert_frames_identical(&out, &t.fixture(fixture));
    t.assert_av_sync(&out, &t.fixture("pattern.mkv"), 0);
    t.assert_stream_value(&out, "v:0", "stream_disposition=default", "1");
    t.assert_stream_value(&out, "a:0", "stream_disposition=default", "1");
}

// a TS or M2TS cut mid-GOP with a stream copy stays in sync, whatever mkvmerge drops before the first key frame
#[rstest]
#[case::gop_h264_ts("gop_h264.ts")]
#[case::gop_hevc_ts("gop_hevc.ts")]
#[case::gop_mpeg2_m2ts("gop_mpeg2.m2ts")]
fn mid_gop(t: T, #[case] fixture: &str) {
    let (i, o) = t.folders();
    let extension = fixture.rsplit('.').next().unwrap_or_default();
    let cut = t.dir.join(format!("cut.{extension}"));
    t.ff()
        .arg("-i")
        .arg(t.fixture(fixture))
        .args("-ss 1.6 -map 0 -c copy -copyinkf")
        .arg(&cut)
        .output();
    copy(&cut, &i.join(format!("p/test.{extension}")));
    write(&i.join("p/encode.toml"), COPY);
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 120);
    t.assert_av_sync(&o.join("test.mkv"), &cut, 0);
}

// The frames the edit list hides play in front, with silence under them.
#[rstest]
fn cut(t: T) {
    let out = run(&t, "gop_cut.mp4", COPY);
    t.assert_av_sync(&out, &t.fixture("gop_cut.mp4"), 0);
}

// Opus has a codec delay of its own on top of what the edit list hides.
#[rstest]
fn cut_opus(t: T) {
    let (i, o) = t.folders();
    let (whole, cut) = (t.dir.join("whole.mp4"), i.join("p/test.mp4"));
    t.ff()
        .arg("-i")
        .arg(t.fixture("gop_h264.mp4"))
        .args("-map 0:v -map 0:a:0 -c:v copy -c:a libopus")
        .arg(&whole)
        .output();
    write(&i.join("p/encode.toml"), COPY);
    t.ff()
        .args("-ss 3.3 -i")
        .arg(&whole)
        .args("-map 0 -c copy")
        .arg(&cut)
        .output();
    let source = t.dir.join("cut.mp4");
    copy(&cut, &source);
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 120);
    t.assert_av_sync(&o.join("test.mkv"), &source, 0);
}

// Chapters move with the picture behind the frames the edit list hides.
#[rstest]
fn cut_chapters(t: T) {
    let (i, o) = t.folders();
    let chapters = t.dir.join("chapters.txt");
    write(
        &chapters,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=4000\n",
    );
    let source = t.dir.join("cut.mp4");
    t.ff()
        .arg("-i")
        .arg(t.fixture("gop_cut.mp4"))
        .arg("-i")
        .arg(&chapters)
        .args("-map 0:v -map 0:a -map_chapters 1 -c copy")
        .arg(&source)
        .output();
    copy(&source, &i.join("p/test.mp4"));
    write(&i.join("p/encode.toml"), COPY);
    let out = o.join("test.mkv");
    t.avet(&i, &o).must_run(&out, 120);
    let starts = |file: &Path| -> Vec<f64> { t.chapter_list(file).iter().map(|c| c.0).collect() };
    let (got, wanted) = (starts(&out), starts(&source));
    let close = got.iter().zip(&wanted).all(|(a, b)| (a - b).abs() <= 0.002);
    if wanted.len() != 2 || got.len() != 2 || !close {
        t.fail(format!(
            "cut_chapters: they start at {got:?} from the first frame, in the source at {wanted:?}"
        ));
    }
}

// mkvmerge drops MJPEG from MP4
#[rstest]
#[case::mjpeg("mjpeg", "mp4")]
fn uncopyable(t: T, #[case] codec: &str, #[case] extension: &str) {
    let (i, o) = t.folders();
    let source = i.join(format!("p/test.{extension}"));
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("pattern.mkv"))
        .args("-map 0:v -map 0:a:0 -frames:v 24 -c:v")
        .arg(codec)
        .args("-c:a aac")
        .arg(&source)
        .ok()
    {
        t.fail(format!("could not build the {codec} fixture"));
    }
    write(&i.join("p/encode.toml"), COPY);
    t.avet(&i, &o).run_timed(60, "job failed");
    t.assert_log_contains(&format!("mkvmerge could not copy the {codec} video"));
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_file_exists(&o.join(".avet_test/.failed"));
    t.assert_file_exists(&source);
}

// a cover picture is not the copied video
#[rstest]
fn cover(t: T) {
    let (i, o) = t.folders();
    let cover = t.dir.join("cover.jpg");
    let source = t.dir.join("source.mp4");
    t.ffmpeg()
        .args("-y -hide_banner -loglevel error -f lavfi -i color=red:s=64x64 -frames:v 1")
        .arg(&cover)
        .output();
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("pattern.mkv"))
        .arg("-i")
        .arg(&cover)
        .args("-map 0:v -map 0:a:0 -map 1:v -frames:v:0 24 -c:v:0 libx264 -preset ultrafast -c:a aac -c:v:1 copy -disposition:v:1 attached_pic")
        .arg(i.join("p/test.mp4"))
        .ok()
    {
        t.fail("could not build the cover fixture");
    }
    copy(&i.join("p/test.mp4"), &source);
    write(&i.join("p/encode.toml"), COPY);
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 120);
    t.assert_frames_identical(&o.join("test.mkv"), &source);
    t.assert_stream_value(
        &o.join("test.mkv"),
        "v",
        "stream=codec_name:stream_disposition=attached_pic",
        "h264 0 mjpeg 1",
    );
}

// with no other track the failure still names the video
#[rstest]
fn video_only(t: T) {
    let (i, o) = t.folders();
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("pattern.mkv"))
        .args("-map 0:v -frames:v 24 -c:v mjpeg")
        .arg(i.join("p/test.mp4"))
        .ok()
    {
        t.fail("could not build the MJPEG fixture");
    }
    write(&i.join("p/encode.toml"), COPY);
    t.avet(&i, &o).run_timed(60, "job failed");
    t.assert_log_contains("mkvmerge could not copy the mjpeg video");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_file_exists(&i.join("p/test.mp4"));
}
