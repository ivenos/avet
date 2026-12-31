//! Tests for scanner.rs: profile discovery, skip logic, file extensions, env vars.

use avet_tests::{T, copy, mkdirs, size, sleep, write};
use rstest::rstest;

use crate::t;

const PROFILE: &str = "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n";

// no encode.toml: profile skipped with a hint, and so is a video outside any profile
#[rstest]
fn no_profile(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &i.join("loose.mkv"));
    t.avet(&i, &o).rust_log("debug").run_timed(20, "no jobs");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_file_exists(&i.join("p/test.mkv"));
    t.assert_log_contains("avet started version=");
    t.assert_log_contains("no jobs");
    t.assert_log_contains("/input/p: it holds videos but no encode.toml");
    t.assert_log_contains("/input/loose.mkv: a video goes into a folder with an encode.toml");
    t.assert_log_not_contains("ERROR");
}

// existing output: job skipped, source not moved
#[rstest]
fn existing_output(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(&i.join("p/encode.toml"), PROFILE);
    write(&o.join("test.mkv"), "sentinel");
    let sentinel_size = size(&o.join("test.mkv"));
    t.avet(&i, &o)
        .rust_log("debug")
        .run_timed(15, "skip: output exists");
    let current_size = size(&o.join("test.mkv"));
    if current_size != sentinel_size {
        t.fail("existing output was overwritten");
    }
    t.assert_file_exists(&i.join("p/test.mkv"));
    t.assert_log_contains("skip: output exists");
}

// processed/ dir is never scanned for new jobs
#[rstest]
fn processed_skipped(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("processed"));
    mkdirs(&o);
    copy(&t.fixture("sdr_simple.mkv"), &i.join("processed/test.mkv"));
    write(&i.join("processed/encode.toml"), PROFILE);
    t.avet(&i, &o).rust_log("debug").run_timed(20, "no jobs");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("no jobs");
}

// POLL_INTERVAL env var is logged at startup
#[rstest]
fn poll_interval(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i);
    mkdirs(&o);
    let avet = t.avet(&i, &o).start(42);
    avet.wait_for_log("poll_s=42", 30);
    avet.kill();
    t.assert_log_contains("poll_s=42");
}

// .mp4 and .webm extensions both recognized by scanner
#[rstest]
fn extensions(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/a.mp4"));
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/b.webm"));
    write(&i.join("p/encode.toml"), PROFILE);
    t.avet(&i, &o).must_run(&o.join("b.mkv"), 240);
    t.assert_file_nonempty(&o.join("a.mkv"));
    t.assert_file_nonempty(&o.join("b.mkv"));
    t.assert_file_exists(&i.join("processed/a.mp4"));
    t.assert_file_exists(&i.join("processed/b.webm"));
}

// invalid POLL_INTERVAL: warning logged, default used
#[rstest]
fn invalid_poll_interval(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i);
    mkdirs(&o);
    let avet = t.avet(&i, &o).start("notanumber");
    avet.wait_for_log("poll_s=60\n", 30);
    avet.kill();
    t.assert_log_contains("invalid value");
    t.assert_log_contains("poll_s=60\n");
}

// a retry a very large POLL_INTERVAL away does not end avet
#[rstest]
fn huge_poll_interval(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(&i.join("p/encode.toml"), "not = [valid\n");
    let avet = t.avet(&i, &o).start("18446744073709551615");
    if !avet.wait_for_log("the profile p has an error - retrying", 60) {
        t.fail("huge POLL_INTERVAL: the refused encode.toml was not reported");
    }
    sleep(2.0);
    if !avet.running() {
        t.fail("huge POLL_INTERVAL: avet stopped running");
    }
    avet.kill();
    t.assert_log_contains("poll_s=4294967295");
}

// two files sharing a stem: neither runs
// Same output, same temp dir, same name under processed/.
#[rstest]
fn shared_stem(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("a"));
    mkdirs(&i.join("b"));
    mkdirs(&o);
    copy(&t.fixture("sdr_simple.mkv"), &i.join("a/test.mkv"));
    copy(&t.fixture("sdr_720p.mkv"), &i.join("b/test.mkv"));
    for p in ["a", "b"] {
        write(&i.join(p).join("encode.toml"), PROFILE);
    }
    t.avet(&i, &o).rust_log("debug").run_timed(20, "no jobs");
    t.assert_log_not_contains("encoding:");
    t.assert_file_exists(&i.join("a/test.mkv"));
    t.assert_file_exists(&i.join("b/test.mkv"));
    t.assert_log_contains("share this name");
}

// same stem, different extension, in one profile
#[rstest]
fn shared_stem_extension(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mp4"));
    write(&i.join("p/encode.toml"), PROFILE);
    t.avet(&i, &o).rust_log("debug").run_timed(20, "no jobs");
    t.assert_log_not_contains("encoding:");
    t.assert_log_contains("share this name");
}

// line breaks in folder and file names are encoded like any other name
#[rstest]
fn line_break_name(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    let nl = "Part\nTwo";
    mkdirs(&i.join("p").join(nl));
    mkdirs(&o);
    copy(
        &t.fixture("sdr_simple.mkv"),
        &i.join("p").join(nl).join(format!("{nl}.mkv")),
    );
    write(&i.join("p/encode.toml"), PROFILE);
    let out = o.join(nl).join(format!("{nl}.mkv"));
    t.avet(&i, &o).must_run(&out, 120);
    t.assert_video_codec(&out, "av1");
    t.assert_audio_track_count(&out, 1);
}

// an encode.toml in a folder inside a profile is ignored with a warning, and so is a video in a container avet doesn't read
#[rstest]
fn nested_profile(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p/Show A"));
    mkdirs(&o);
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/Show A/test.mkv"));
    write(&i.join("p/Show A/VTS_01_1.VOB"), "");
    write(&i.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    write(&i.join("p/Show A/encode.toml"), "encoder = \"svt-av1\"\n");
    t.avet(&i, &o).must_run(&o.join("Show A/test.mkv"), 120);
    t.assert_log_contains("Show A/encode.toml: only the encode.toml of the profile folder applies");
    t.assert_log_contains(
        "Show A/VTS_01_1.VOB: avet doesn't read .vob files, remux it into MKV first",
    );
    t.assert_video_codec(&o.join("Show A/test.mkv"), "h264");
}

// LOG_NAME_LENGTH cuts the name in front of a job's log lines, the start line shows the full path
#[rstest]
fn log_name_length(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i.join("p"));
    mkdirs(&o);
    copy(
        &t.fixture("sdr_simple.mkv"),
        &i.join("p/Dune.Part.Two.2024.2160p.UHD.BluRay.mkv"),
    );
    write(&i.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    let avet = t.avet(&i, &o).docker_args("-e LOG_NAME_LENGTH=10").start(2);
    if !avet.wait_for_file(&o.join("Dune.Part.Two.2024.2160p.UHD.BluRay.mkv"), 120) {
        t.fail("LOG_NAME_LENGTH: no output");
    }
    avet.kill();
    t.assert_log_contains(
        "[Dune.Part.…] starting /input/p/Dune.Part.Two.2024.2160p.UHD.BluRay.mkv",
    );
    t.assert_log_not_contains("[Dune.Part.Two");
}

#[rstest]
fn log_name_length_zero(t: T) {
    let i = t.dir.join("in");
    let o = t.dir.join("out");
    mkdirs(&i);
    mkdirs(&o);
    let avet = t.avet(&i, &o).docker_args("-e LOG_NAME_LENGTH=0").start(2);
    if !avet.wait_for_log(
        "LOG_NAME_LENGTH has invalid value \"0\" - logging full names",
        30,
    ) {
        t.fail("LOG_NAME_LENGTH=0: no warning");
    }
    avet.kill();
}
