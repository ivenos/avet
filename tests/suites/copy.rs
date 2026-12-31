//! video = copy from every container, checked against the lossless pattern each fixture was made from.

use std::path::{Path, PathBuf};

use avet_tests::{T, chmod, copy, write};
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

// copy_codecs keeps an AV1 video as it is, without the GPU target quality needs, and still encodes any other
#[rstest]
fn copy_codecs(t: T) {
    let profile = "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\ncopy_codecs = [\"av1\"]\n";
    let quality = format!("{profile}[target_quality]\njod = 9.5\n");
    let out = run(&t, "av1_grain.mkv", &quality);
    t.assert_log_contains("the video is av1, which copy_codecs keeps: copying it");
    t.assert_packets_identical(&out, "v:0", &t.fixture("av1_grain.mkv"), "v:0");

    std::fs::remove_file(&out).expect("remove the output");
    let out = run(&t, "sdr_simple.mkv", profile);
    t.assert_video_codec(&out, "av1");
    t.assert_log_not_contains("copying it");
}

// mkvmerge stops at a read error in a TS as at the end of the file: the copy is made again, unless it ends early at the same place twice
#[rstest]
#[case::once("[ ! -e /output/cut ]", false)]
#[case::always("true", true)]
fn ends_early(t: T, #[case] cut: &str, #[case] fails: bool) {
    let (i, o) = t.folders();
    copy(&t.fixture("gop_h264.ts"), &i.join("p/test.ts"));
    write(&i.join("p/encode.toml"), COPY);
    let mkvmerge = t.dir.join("mkvmerge");
    write(
        &mkvmerge,
        format!(
            r#"#!/bin/sh
out=""; prev=""
for arg; do [ "$prev" = -o ] && out=$arg; prev=$arg; done
/usr/bin/mkvmerge "$@"; rc=$?
case "$out" in
*/muxed.mkv)
    if {cut}; then
        touch /output/cut
        ffmpeg -nostdin -v error -y -i "$out" -map 0 -c copy -t 2 "$out.cut.mkv" && mv "$out.cut.mkv" "$out"
    fi
    ;;
esac
exit $rc
"#
        ),
    );
    chmod(&mkvmerge, 0o755);
    let avet = t
        .avet(&i, &o)
        .docker_arg("-v")
        .docker_arg(format!(
            "{}:/usr/local/bin/mkvmerge:ro,z",
            mkvmerge.display()
        ))
        .start(1);
    let (out, failed) = (o.join("test.mkv"), o.join(".avet_test/.failed"));
    if !avet.wait_for_file(if fails { &failed } else { &out }, 60) {
        t.fail("the copy that ended early was neither made again nor refused");
    }
    avet.kill();
    t.assert_log_contains("job failed - retrying");
    if fails {
        t.assert_file_not_exists(&out);
        t.assert_file_exists(&i.join("p/test.ts"));
    } else {
        t.assert_frames_identical(&out, &t.fixture("gop_h264.ts"));
    }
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

// AVI with B-frames whose video starts at the first key frame after its sound, which has no time of its own
#[rstest]
#[case::copy(COPY)]
#[case::encode("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n")]
fn late_avi(t: T, #[case] profile: &str) {
    let (i, o) = t.folders();
    // With a time for every frame.
    let reference = t.dir.join("reference.mkv");
    t.ff()
        .args("-fflags +genpts -i")
        .arg(t.fixture("gop_mpeg4.avi"))
        .args("-ss 1.55 -map 0 -c copy")
        .arg(&reference)
        .output();
    t.ff()
        .arg("-i")
        .arg(t.fixture("gop_mpeg4.avi"))
        .args("-ss 1.55 -map 0 -c copy")
        .arg(i.join("p/test.avi"))
        .output();
    write(&i.join("p/encode.toml"), profile);
    t.avet(&i, &o)
        .scene_repair()
        .must_run(&o.join("test.mkv"), 120);
    t.assert_av_sync(&o.join("test.mkv"), &reference, 0);
}

// AVI has no presentation times: B-frames of H.264 and packed ones of Xvid are copied in the order they are shown
#[rstest]
#[case::h264(false)]
#[case::packed_xvid(true)]
fn avi_b_frames(t: T, #[case] packed: bool) {
    let (i, o) = t.folders();
    let (source, out) = (i.join("p/test.avi"), o.join("test.mkv"));
    if packed {
        copy(&t.asset("xvid_packed.avi"), &source);
    } else {
        t.ff()
            .args("-i")
            .arg(t.fixture("pattern.mkv"))
            .args("-map 0:v -map 0:a:0 -c:v libx264 -preset medium -bf 3 -c:a ac3")
            .arg(&source)
            .output();
    }
    write(&i.join("p/encode.toml"), COPY);
    t.avet(&i, &o).must_run(&out, 120);
    // The decoder returns the frames in the order they are shown.
    let times: Vec<f64> = t
        .ffprobe()
        .args("-v error -select_streams v:0 -show_entries frame=pts_time -of csv=p=0")
        .arg(&out)
        .stdout()
        .lines()
        .filter_map(|time| time.trim_end_matches(',').parse().ok())
        .collect();
    if times.len() < 2 || times.windows(2).any(|w| w[1] <= w[0]) {
        t.fail(format!(
            "copied AVI: the times of the frames fall: {times:?}"
        ));
    }
}

// mkvmerge reads neither the colors of VP9 in an MP4 nor the boxes with its mastering display and light levels
#[rstest]
fn mp4_colors(t: T) {
    let (i, o) = t.folders();
    let (source, out) = (t.dir.join("vp9.mp4"), o.join("test.mkv"));
    t.ff()
        .arg("-i")
        .arg(t.fixture("dv81_hdr10plus.mkv"))
        .args("-map 0:v:0 -c:v libvpx-vp9 -deadline realtime -cpu-used 8")
        .arg(&source)
        .output();
    copy(&source, &i.join("p/test.mp4"));
    write(&i.join("p/encode.toml"), COPY);
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_video_codec(&out, "vp9");
    t.assert_color_transfer(&out, "smpte2084");
    t.assert_color_primaries(&out, "bt2020");
    t.assert_hdr_static_match(&out, &source);
}

// The frames the edit list hides play in front, with silence under them.
#[rstest]
fn cut(t: T) {
    let out = run(&t, "gop_cut.mp4", COPY);
    t.assert_av_sync(&out, &t.fixture("gop_cut.mp4"), 0);
}

// Opus has a codec delay of its own on top of what the edit list hides, Vorbis has whole packets hidden.
#[rstest]
#[case::opus("libopus")]
#[case::vorbis("libvorbis")]
fn cut_recoded(t: T, #[case] codec: &str) {
    let (i, o) = t.folders();
    let (whole, cut) = (t.dir.join("whole.mp4"), i.join("p/test.mp4"));
    t.ff()
        .arg("-i")
        .arg(t.fixture("gop_h264.mp4"))
        // At full length ffmpeg's libvorbis ends in a packet its MP4 muxer refuses.
        .args("-map 0:v -map 0:a:0 -t 9.5 -c:v copy -c:a")
        .arg(codec)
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
