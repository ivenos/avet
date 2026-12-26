//! Frame geometry: crop, scale, odd sizes and sample aspect ratio, checked on content.

use std::path::PathBuf;

use avet_tests::{T, mkdirs, write};
use regex::Regex;
use rstest::rstest;

use crate::t;

fn extension(file: &str) -> &str {
    file.rsplit('.').next().unwrap_or(file)
}

fn encode(t: &T, fixture: &str, avet_lines: &str) -> (PathBuf, PathBuf) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    let src = t.fixture(fixture);
    avet_tests::copy(&src, &i.join(format!("p/test.{}", extension(fixture))));
    write(
        &i.join("p/encode.toml"),
        format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 40\n[avet]\n{avet_lines}\n"
        ),
    );
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 180);
    (o, src)
}

// crop: exactly the picture, no line off, bars uneven so a mirrored crop shows
#[rstest]
fn crop(t: T) {
    let (o, src) = encode(&t, "pattern_bars.mkv", "crop = true");
    t.assert_log_contains("auto-crop: detected crop=640:276:0:44");
    t.assert_frames_match_with(&o.join("test.mkv"), &src, "crop=640:276:0:44", 26.0);
}

// auto-crop of an interlaced picture from row 6 starts two rows further in, where the fields keep their chroma rows
#[rstest]
fn interlaced_crop(t: T) {
    let (o, src) = encode(&t, "pattern_interlaced_bars.mkv", "crop = true");
    let out = o.join("test.mkv");
    t.assert_log_contains("interlaced, top field first");
    t.assert_log_contains("auto-crop: detected crop=320:172:0:6");
    t.assert_stream_value(&out, "v:0", "stream=width,height", "320 170");
    t.assert_frames_match_with(
        &out,
        &src,
        "crop=320:170:0:8,bwdif=mode=send_frame:parity=tff:deint=all",
        26.0,
    );
}

// crop, then scale what is left: wider than 16:9, it fills the width of the frame
#[rstest]
fn crop_scale(t: T) {
    let (o, src) = encode(&t, "pattern_bars.mkv", "crop = true\nscale = 180");
    // Downscaled chroma planes cost a few dB, still twice what a shifted frame reaches.
    t.assert_frames_match_with(
        &o.join("test.mkv"),
        &src,
        "crop=640:276:0:44,scale=320:138:flags=lanczos",
        22.0,
    );
}

// scale alone
#[rstest]
fn scale(t: T) {
    let (o, src) = encode(&t, "pattern.mkv", "scale = 90");
    t.assert_frames_match_with(
        &o.join("test.mkv"),
        &src,
        "scale=160:90:flags=lanczos",
        22.0,
    );
}

// an untagged HD source scaled to SD is tagged with the BT.709 its height had
#[rstest]
fn untagged_hd(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    let out = o.join("test.mkv");
    let source = i.join("p/test.mkv");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    t.ff()
        .args("-f lavfi -i testsrc2=size=1280x720:rate=24 -frames:v 24 -c:v libx264")
        .args("-preset ultrafast -pix_fmt yuv420p")
        .arg(&source)
        .output();
    if t.stream_value(&source, "v:0", "stream=color_space") != "unknown" {
        t.fail("untagged_hd: the source carries a matrix");
    }
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nscale = 360\n",
    );
    t.avet(&i, &o).must_run(&out, 180);
    t.assert_stream_value(
        &out,
        "v:0",
        "stream=color_space,color_transfer,color_primaries",
        "bt709 bt709 bt709",
    );
}

// an odd frame size loses its last column and row, and nothing else
#[rstest]
fn odd(t: T) {
    let (o, src) = encode(&t, "pattern_odd.mkv", "");
    t.assert_log_contains("odd frame size 321x181");
    t.assert_frames_match_with(&o.join("test.mkv"), &src, "crop=320:180:0:0", 26.0);
}

// anamorphic: the picture stays 16:9 on screen, scaled or not
#[rstest]
fn anamorphic(t: T) {
    let (o, src) = encode(&t, "pattern_anamorphic.mkv", "");
    let out = o.join("test.mkv");
    t.assert_frames_match(&out, &src);
    t.assert_stream_value(
        &out,
        "v:0",
        "stream=sample_aspect_ratio,display_aspect_ratio",
        "64:45 16:9",
    );
}

#[rstest]
fn anamorphic_scaled(t: T) {
    let (o, src) = encode(&t, "pattern_anamorphic.mkv", "scale = 144");
    let out = o.join("test.mkv");
    t.assert_frames_match_with(&out, &src, "scale=180:144:flags=lanczos", 22.0);
    t.assert_stream_value(
        &out,
        "v:0",
        "stream=width,height,sample_aspect_ratio,display_aspect_ratio",
        "180 144 64:45 16:9",
    );
}

// anamorphic and wider than 16:9 on screen: the frame counts the width a player shows
#[rstest]
fn anamorphic_wide_scaled(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    let out = o.join("test.mkv");
    let bars = t.dir.join("anamorphic_bars.mkv");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    t.mkvmerge()
        .args("-q -o")
        .arg(&bars)
        .args("--display-dimensions 0:1280x360")
        .arg(t.fixture("pattern_bars.mkv"))
        .output();
    avet_tests::copy(&bars, &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 40\n[avet]\ncrop = true\nscale = 180\n",
    );
    t.avet(&i, &o).must_run(&out, 180);
    t.assert_stream_value(
        &out,
        "v:0",
        "stream=width,height,sample_aspect_ratio",
        "160 70 2:1",
    );
    t.assert_frames_match_with(
        &out,
        &bars,
        "crop=640:276:0:44,scale=160:70:flags=lanczos",
        22.0,
    );
}

// columns the stream crops on the left stay out of the picture
#[rstest]
#[case::plain("[encoder_params]\npreset = 8\ncrf = 10\n")]
#[case::target_quality(
    "[encoder_params]\npreset = 10\n[target_quality]\njod = 9.5\nprobe_preset = 10\nmax_probes = 2\n"
)]
fn cropped_by_the_stream(t: T, #[case] settings: &str) {
    let job = t.job();
    let source = job.source("test.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=640x360:rate=24 -frames:v 24 -c:v libx264 -crf 5")
        .args("-x264-params crop-rect=16,0,8,0")
        .arg(&source)
        .output();
    let cropped = t.dir.join("source.mkv");
    avet_tests::copy(&source, &cropped);
    job.write_profile(&format!("encoder = \"svt-av1\"\n{settings}"));
    t.avet(&job.input, &job.output)
        .software_gpu()
        .must_run(&job.result(), 180);
    t.assert_frames_match(&job.result(), &cropped);
}

// a rotated or mirrored picture fails, as the supported sources leave it out
#[rstest]
#[case::rot90("rot90")]
#[case::hflip("hflip")]
#[case::sei_vflip("sei_vflip")]
fn turned(t: T, #[case] name: &str) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    avet_tests::copy(
        &t.fixture(&format!("pattern_{name}.mp4")),
        &i.join("p/test.mp4"),
    );
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 55\n",
    );
    t.avet(&i, &o).run_timed(60, "job failed");
    t.assert_log_contains("the video is rotated or mirrored on playback");
    t.assert_file_exists(&o.join(".avet_test/.failed"));
    t.assert_file_not_exists(&o.join("test.mkv"));
}

// video = copy keeps the aspect ratio
// Each fixture with the property it is here for: expected and actual come from the same probe, so an entry the probe stops reporting would compare "-" against "-".
#[rstest]
#[case::pattern_anamorphic(
    "pattern_anamorphic.mkv",
    "stream=sample_aspect_ratio,display_aspect_ratio"
)]
fn copy(t: T, #[case] fixture: &str, #[case] entry: &str) {
    let name = format!("copy_{}", fixture.split('.').next().unwrap_or(fixture));
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    let out = o.join("test.mkv");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    avet_tests::copy(
        &t.fixture(fixture),
        &i.join(format!("p/test.{}", extension(fixture))),
    );
    write(&i.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    t.avet(&i, &o).must_run(&out, 120);
    let expected = t.stream_value(&t.fixture(fixture), "v:0", entry);
    if expected == "-" {
        t.fail(format!("{name}: the fixture carries no {entry}"));
    }
    t.assert_stream_value(&out, "v:0", entry, &expected);
}

// a stream that turns interlaced after its start, with key frames 2 s apart, is found and deinterlaced
#[rstest]
fn late_interlaced(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    let out = o.join("test.mkv");
    let progressive = t.dir.join("prog.ts");
    let interlaced = t.dir.join("inter.ts");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    let pattern = "geq=lum=128+60*sin(X/9+N*1.7)+50*cos(Y/7-N*1.1):cb=128+60*sin(X/40+Y/9+N*1.3):cr=128+60*cos(Y/7-X/70-N*1.1)";
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -f lavfi -i")
        .arg(format!(
            "nullsrc=size=320x180:rate=25,{pattern},format=yuv420p"
        ))
        .args("-frames:v 150 -c:v libx264 -qp 8 -preset ultrafast -g 50 -muxdelay 0")
        .arg(&progressive)
        .ok()
    {
        t.fail("late_interlaced: could not build the progressive part");
    }
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -f lavfi -i")
        .arg(format!(
            "nullsrc=size=320x180:rate=50,{pattern},format=yuv420p"
        ))
        .args("-frames:v 300 -vf tinterlace=mode=interleave_top,setfield=tff -c:v libx264 -qp 8")
        .args("-preset ultrafast -flags +ildct+ilme -x264opts tff=1 -g 50 -muxdelay 0")
        .args("-output_ts_offset 6.08")
        .arg(&interlaced)
        .ok()
    {
        t.fail("late_interlaced: could not build the interlaced part");
    }
    let mut source = std::fs::read(&progressive).unwrap_or_default();
    source.extend(std::fs::read(&interlaced).unwrap_or_default());
    write(&i.join("p/test.ts"), source);
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 11\ncrf = 20\n",
    );
    t.avet(&i, &o).must_run(&out, 240);
    t.assert_log_contains("interlaced, top field first");
    let report = t
        .ffmpeg()
        .args("-hide_banner -i")
        .arg(&out)
        .args("-map 0:v:0 -vf select='gte(n,160)',idet -f null -")
        .both();
    let combed = report
        .lines()
        .rfind(|line| line.contains("Multi frame detection"))
        .and_then(|line| Regex::new(r"TFF: *([0-9]+)").unwrap().captures(line))
        .and_then(|found| found[1].parse::<i64>().ok());
    match combed {
        Some(frames) if frames <= 10 => {}
        Some(frames) => t.fail(format!(
            "late_interlaced: idet still finds {frames} combed frames in the output"
        )),
        None => t.fail("late_interlaced: idet reports nothing for the output"),
    }
}

// HEVC with a picture per field is refused instead of losing every other one, and copied as it is
#[rstest]
fn hevc_fields(t: T) {
    let source = t.dir.join("fields.mkv");
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -f lavfi")
        .args("-i testsrc2=size=320x360:rate=50:duration=2,interlace")
        .args("-vf separatefields,format=yuv420p -c:v libx265 -preset ultrafast")
        .args("-x265-params interlace=tff:log-level=none")
        .arg(&source)
        .ok()
    {
        t.fail("hevc_fields: could not build the source");
    }

    let encoded = t.job_in("encode");
    avet_tests::copy(&source, &encoded.source("test.mkv"));
    encoded.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&encoded.input, &encoded.output)
        .run_timed(60, "job failed");
    t.assert_log_contains("each field as a picture of its own");
    t.assert_file_not_exists(&encoded.result());

    let copied = t.job_in("copy");
    avet_tests::copy(&source, &copied.source("test.mkv"));
    copied.write_profile("[avet]\nvideo = \"copy\"\n");
    t.avet(&copied.input, &copied.output)
        .must_run(&copied.result(), 60);
}
