use avet_tests::{T, copy, mkdirs, nonempty, write};
use rstest::rstest;

use crate::t;

// letterboxed source: height reduced after crop, crop.cache written
#[rstest]
fn letterbox(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_blackbars.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ncrop      = true\nkeep_temp = true\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_video_height(&output.join("test.mkv"), 360);
    t.assert_log_contains("auto-crop");
    t.assert_file_exists(&output.join(".avet_test/crop.cache"));
    if !nonempty(&output.join(".avet_test/crop.cache")) {
        t.fail("crop.cache is empty after detection");
    }
}

// clean source: cropdetect finds no bars, height unchanged
// 360 is not a multiple of 16: rounding the box to 16 reports 640x352 for a frame with no
// bars, and that passes the "did this change anything" check as a real crop.
#[rstest]
fn no_bars(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ncrop = true\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_video_height(&output.join("test.mkv"), 360);
    t.assert_log_contains("no black bars");
}

// crop cache hit: second run uses cached result
#[rstest]
fn cache_hit(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output.join(".avet_test"));
    copy(&t.fixture("sdr_blackbars.mkv"), &input.join("p/test.mkv"));
    // Not the box cropdetect finds: with that one the assertion below passes either way.
    write(&output.join(".avet_test/crop.cache"), "crop=640:240:0:120");
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ncrop      = true\nkeep_temp = true\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_log_contains("(cached)");
    // The cached value has to reach the encode, not just the log line.
    t.assert_video_height(&output.join("test.mkv"), 240);
}

// crop + scale: crop runs first, the scale target applies to what is left
#[rstest]
fn crop_scale(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_blackbars.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ncrop  = true\nscale = 240\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    // Uncropped, 640x480 would scale to 320x240 and pass a height check just as well.
    t.assert_stream_value(
        &output.join("test.mkv"),
        "v:0",
        "stream=width,height",
        "426 240",
    );
}

// empty cache to "no black bars (cached)"
#[rstest]
fn empty_cache(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output.join(".avet_test"));
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(&output.join(".avet_test/crop.cache"), "");
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ncrop = true\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_log_contains("no black bars (cached)");
}

// an all-dark scene boxes the only lit part, which is no crop
#[rstest]
fn implausible(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("pattern_dark.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\ncrop      = true\nkeep_temp = true\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_log_contains("ignoring implausible");
    t.assert_video_height(&output.join("test.mkv"), 180);
    t.assert_stream_value(
        &output.join("test.mkv"),
        "v:0",
        "stream=width,height",
        "320 180",
    );
    t.assert_file_not_exists(&output.join(".avet_test/crop.cache"));
}

// a full-frame scene between the cropdetect windows, as in a film with IMAX scenes, keeps its picture
#[rstest]
fn full_frame_scene(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("crop_imax.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\ncrop = true\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 180);
    t.assert_log_contains("no black bars detected");
    t.assert_stream_value(
        &output.join("test.mkv"),
        "v:0",
        "stream=width,height",
        "320 180",
    );
}

// a full-frame scene without a keyframe of its own, which only one cropdetect window sees
#[rstest]
fn full_frame_scene_between_keyframes(t: T) {
    let job = t.job();
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24:duration=60")
        .arg("-vf")
        .arg("drawbox=h=22:c=black:t=fill:enable='not(between(t,37,39))',drawbox=y=158:h=22:c=black:t=fill:enable='not(between(t,37,39))'")
        .args("-c:v libx264 -preset veryfast -crf 20 -pix_fmt yuv420p -g 240 -sc_threshold 0")
        .arg(job.source("test.mkv"))
        .output();
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\ncrop = true\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_video_height(&job.result(), 180);
}

// a full-frame opening that ends before the third keyframe and the first cropdetect window
#[rstest]
fn full_frame_opening(t: T) {
    let job = t.job();
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24:duration=60")
        .arg("-vf")
        .arg("drawbox=h=22:c=black:t=fill:enable='gte(t,1.5)',drawbox=y=158:h=22:c=black:t=fill:enable='gte(t,1.5)'")
        .args("-c:v libx264 -preset veryfast -crf 20 -pix_fmt yuv420p -g 24 -sc_threshold 0")
        .arg(job.source("test.mkv"))
        .output();
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\ncrop = true\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_video_height(&job.result(), 180);
}
