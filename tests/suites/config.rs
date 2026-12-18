//! Tests for config.rs: TOML parsing, validation errors, encoder param serialization.

use std::path::Path;

use avet_tests::{T, copy, read, write};
use regex::Regex;
use rstest::rstest;

use crate::t;

// unknown encoder value: TOML deserialization fails
#[rstest]
fn unknown_encoder(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "x264"
[encoder_params]
preset = 12
crf    = 50
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("parse encode.toml");
}

// invalid TOML syntax: parse error
#[rstest]
fn invalid_syntax(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(&i.join("p/encode.toml"), "this is not valid toml !!!\n");
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("parse encode.toml");
}

// audio.mode=encode without codec: validation error
#[rstest]
fn audio_no_codec(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
bitrate = "96k"
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("audio: codec required when mode = encode");
}

// codec_rule encode without bitrate: validation error
#[rstest]
fn codec_rule_no_bitrate(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio.codec_rules]
ac3 = { mode = "encode", codec = "aac" }
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("audio.codec_rules.ac3: bitrate required when mode = encode");
}

// TOML bool param serialized as 1/0, not true/false
#[rstest]
fn bool_param(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset       = 12
crf          = 50
fast-decode  = true
"#,
    );
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 120);
    t.assert_log_contains("fast-decode=1");
    t.assert_log_not_contains("fast-decode=true");
}

// all encoder param types appear in "encoder args:" log
#[rstest]
fn param_types(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset           = 12
crf              = 50
film-grain       = 8
film-grain-denoise = 0
tune             = 0
fast-decode      = 1
"#,
    );
    t.avet(&i, &o).must_run(&o.join("test.mkv"), 120);
    t.assert_log_contains("film-grain=8");
    t.assert_log_contains("film-grain-denoise=0");
    t.assert_log_contains("tune=0");
    t.assert_log_contains("fast-decode=1");
}

// audio.mode=encode without bitrate: validation error
#[rstest]
fn audio_no_bitrate(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode  = "encode"
codec = "aac"
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("audio: bitrate required when mode = encode");
}

// no encoder without video=copy: validation error
#[rstest]
fn no_encoder(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"[encoder_params]
preset = 12
crf    = 50
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("encoder is required");
}

// avet.bit_depth = 12: validation error
#[rstest]
fn bit_depth_12(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[avet]
bit_depth = 12
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("bit_depth");
}

// misspelled key is rejected, not silently ignored
#[rstest]
fn misspelled_key(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[avet]
bitdepth = 10
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("unknown field");
}

// misspelled section is rejected too
// Otherwise it parses as "no target quality configured" and the job runs on silently.
#[rstest]
fn misspelled_section(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[target_qualtiy]
jod = 9.5
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("unknown field");
}

// avet.scale = 0 is rejected instead of becoming a no-op
#[rstest]
fn scale_zero(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[avet]
scale = 0
"#,
    );
    t.avet(&i, &o).run_timed(15, "ERROR");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("avet.scale must be at least 64");
    // The profile is broken, not the file, so the next scan has to pick it up after the fix.
    t.assert_dir_not_exists(&o.join(".avet_test"));
}

// a key or value only the encoder checks marks the file failed until encode.toml is edited
#[rstest]
#[case::svt_av1("svt-av1")]
#[case::svt_av1_hdr("svt-av1-hdr")]
#[case::svt_av1_essential("svt-av1-essential")]
fn encoder_check(t: T, #[case] encoder: &str) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        format!("encoder = \"{encoder}\"\n[encoder_params]\npreset = 12\ncrf = 50\nprest = 6\n"),
    );
    t.avet(&i, &o).run_timed(60, "job failed");
    t.assert_log_contains("Error in configuration");
    t.assert_file_exists(&o.join(".avet_test/.failed"));
    t.assert_file_exists(&o.join(".avet_test/failed.profile"));
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.avet(&i, &o).rust_log("debug").run_timed(15, "no jobs");
    t.assert_log_contains("permanently failed");
    t.assert_log_contains("or change encode.toml to retry");
    write(
        &i.join("p/encode.toml"),
        format!("encoder = \"{encoder}\"\n[encoder_params]\npreset = 12\ncrf = 50\n"),
    );
    if !t.avet(&i, &o).run(&o.join("test.mkv"), 120) {
        t.fail(format!(
            "{encoder}: fixing the profile did not lift the marker"
        ));
    }
    t.assert_dir_not_exists(&o.join(".avet_test"));
}

// SvtAv1EncApp exits 0 on this one, and only its closed input shows it.
#[rstest]
fn preset_out_of_range(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 99\ncrf = 50\n",
    );
    t.avet(&i, &o).run_timed(60, "job failed");
    t.assert_log_contains("EncoderMode must be in the range");
    t.assert_file_exists(&o.join(".avet_test/.failed"));

    // a marker without the record of its profile, as written before there was one, stays
    let _ = std::fs::remove_file(o.join(".avet_test/failed.profile"));
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&i, &o).rust_log("debug").run_timed(15, "no jobs");
    t.assert_log_contains("permanently failed");
    t.assert_file_not_exists(&o.join("test.mkv"));
}

#[rstest]
fn audio_option(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(
        &i.join("p/encode.toml"),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "flac"
options = { compresion_level = 10 }
"#,
    );
    t.avet(&i, &o).run_timed(120, "job failed");
    t.assert_file_not_exists(&o.join("test.mkv"));
    t.assert_log_contains("Option not found");
    t.assert_file_exists(&o.join(".avet_test/.failed"));
    write(
        &i.join("p/encode.toml"),
        read(&i.join("p/encode.toml")).replace("compresion_level", "compression_level"),
    );
    if !t.avet(&i, &o).run(&o.join("test.mkv"), 120) {
        t.fail("audio option: fixing the profile did not lift the marker");
    }
}

#[rstest]
fn too_wide(t: T) {
    let (i, o) = t.folders();
    t.ff()
        .args("-f lavfi -i testsrc2=size=16386x64:rate=24 -frames:v 24 -c:v ffv1")
        .arg(i.join("p/test.mkv"))
        .output();
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&i, &o).run_timed(120, "job failed");
    t.assert_log_contains("Source Width must be less than or equal to 16384");
    t.assert_file_exists(&o.join(".avet_test/.failed"));
}

#[rstest]
fn bug_report_level(t: T) {
    let (i, o) = t.folders();
    copy(&t.fixture("sdr_simple.mkv"), &i.join("p/test.mkv"));
    write(&i.join("p/empty.mkv"), "");
    write(
        &i.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    let template =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/ISSUE_TEMPLATE/bug_report.yml");
    let named = Regex::new(r".*`RUST_LOG=([^`]*)`").unwrap();
    let level = read(&template)
        .lines()
        .filter_map(|line| named.captures(line))
        .map(|found| found[1].to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let mut avet = t.avet(&i, &o);
    if level.is_empty() {
        t.fail("the bug report template names no RUST_LOG");
    } else {
        avet = avet.rust_log(&level);
    }
    if !avet.run(&o.join("test.mkv"), 120) {
        t.fail("bug report log level: no output");
    }
    t.assert_log_contains("skip: empty");
    t.assert_log_not_contains("SC-Detect");
}
