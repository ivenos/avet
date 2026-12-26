//! Interrupted jobs: whatever a kill leaves behind, the finished file is the same.

use std::path::PathBuf;

use avet_tests::{Job, T, copy, mkdirs, nonempty, read, size, write};
use regex::Regex;
use rstest::rstest;

use crate::t;

fn setup(t: &T, name: &str, crf: u32) -> Job {
    let job = t.job_in(name);
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
    write_profile(&job, crf);
    job
}

fn write_profile(job: &Job, crf: u32) {
    write(
        &job.profile(),
        format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 4\ncrf = {crf}\n[scene_detection]\nextra_split = 24\n"
        ),
    );
}

fn assert_intact(t: &T, job: &Job) {
    let source = t.fixture("pattern.mkv");
    t.assert_frames_match(&job.result(), &source);
    t.assert_frame_times_match(&job.result(), &source);
    t.assert_av_sync(&job.result(), &source, 0);
    t.assert_av_sync(&job.result(), &source, 1);
    t.assert_decodes_cleanly(&job.result());
    t.assert_same_bytes(&job.input.join("processed/test.mkv"), &source);
}

fn finished_chunks(job: &Job) -> Vec<String> {
    let done = read(&job.state("done.json"));
    Regex::new(r#""(\d{5})""#)
        .unwrap()
        .captures_iter(&done)
        .map(|found| found[1].to_string())
        .collect()
}

/// Kills avet once LOG_PATTERN is logged. Returns how many chunks were finished, and how many there are.
fn killed_after(t: &T, job: &Job, log_pattern: &str) -> (usize, usize) {
    t.avet(&job.input, &job.output)
        .cpus("0.5")
        .run_timed(180, log_pattern);
    t.assert_log_contains(log_pattern);
    t.assert_file_not_exists(&job.result());
    if !nonempty(&job.state("done.json")) {
        t.fail("no chunk was finished before the kill");
    }
    let chunks = Regex::new(r"\] (\d+) chunks$").unwrap();
    let total = t
        .logs()
        .lines()
        .filter_map(|line| chunks.captures(line))
        .last()
        .and_then(|found| found[1].parse().ok())
        .unwrap_or(0);
    let finished = finished_chunks(job).len();
    if finished >= total {
        t.fail(format!(
            "the kill came after {finished} of {total} chunks, not mid-encode"
        ));
    }
    (finished, total)
}

// SVT-AV1 is deterministic, so a resumed encode has to match an uninterrupted one bit for bit.
#[rstest]
fn resumes_match_clean(t: T) {
    let clean = setup(&t, "clean", 40);
    t.avet(&clean.input, &clean.output)
        .must_run(&clean.result(), 300);

    // killed mid-encode: the next run keeps what was done and finishes the rest
    let plain = setup(&t, "plain", 40);
    let (finished, total) = killed_after(&t, &plain, "chunk 2/");
    t.avet(&plain.input, &plain.output)
        .rust_log("debug")
        .must_run(&plain.result(), 300);
    t.assert_log_contains("already done");
    t.assert_log_contains(&format!(
        "[test] resuming: {finished} of {total} chunks done"
    ));
    assert_intact(&t, &plain);
    t.assert_packets_identical(&plain.result(), "v:0", &clean.result(), "v:0");

    // a finished chunk cut short and half-written leftovers do not reach the output
    let damaged = setup(&t, "damaged", 40);
    killed_after(&t, &damaged, "chunk 3/");
    match finished_chunks(&damaged).first() {
        Some(chunk) => {
            let chunk = damaged.state("chunks").join(format!("{chunk}.ivf"));
            std::fs::OpenOptions::new()
                .write(true)
                .open(&chunk)
                .and_then(|file| file.set_len(200))
                .unwrap_or_else(|error| panic!("{}: {error}", chunk.display()));
        }
        None => t.fail("damaged: done.json lists no finished chunk"),
    }
    write(&damaged.state("video.ivf"), "not a video");
    write(&damaged.state("muxed.mkv"), "not a video");
    write(&damaged.state("frame-index.ffindex"), "not an index");
    write(&damaged.state("tracks.mkv"), "");
    t.avet(&damaged.input, &damaged.output)
        .must_run(&damaged.result(), 300);
    t.assert_log_contains("indexing again");
    assert_intact(&t, &damaged);
    t.assert_packets_identical(&damaged.result(), "v:0", &clean.result(), "v:0");

    // a profile change between the runs throws the old chunks away
    let changed = setup(&t, "changed", 45);
    killed_after(&t, &changed, "chunk 2/");
    write_profile(&changed, 40);
    t.avet(&changed.input, &changed.output)
        .must_run(&changed.result(), 300);
    t.assert_log_contains("encode profile changed");
    t.assert_log_not_contains("resuming:");
    assert_intact(&t, &changed);
    t.assert_packets_identical(&changed.result(), "v:0", &clean.result(), "v:0");
}

// new audio settings reach the output, though the chunks and tracks of the killed run are there
#[rstest]
fn audio_changed(t: T) {
    let job = setup(&t, "audio", 40);
    killed_after(&t, &job, "chunk 2/");
    let profile = read(&job.profile());
    write(
        &job.profile(),
        format!("{profile}[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"96k\"\n"),
    );
    t.avet(&job.input, &job.output)
        .rust_log("debug")
        .must_run(&job.result(), 300);
    t.assert_log_contains("already done");
    t.assert_audio_codec(&job.result(), 0, "opus");
}

// another video of the same size in the source's place: nothing of the old one reaches the output
#[rstest]
fn same_size(t: T) {
    let job = t.job();
    let first = t.dir.join("fx/a.mkv");
    let second = t.dir.join("fx/b.mkv");
    mkdirs(&t.dir.join("fx"));
    let raw = |pattern: &str, file: &PathBuf| {
        t.ffmpeg()
            .args("-hide_banner -loglevel error -y -f lavfi -i")
            .arg(pattern)
            .args("-frames:v 96 -c:v rawvideo -pix_fmt yuv420p")
            .arg(file)
            .output();
    };
    raw("testsrc2=s=320x180:r=24", &first);
    raw("testsrc2=s=320x180:r=24,negate", &second);
    if size(&first) == 0 || size(&first) != size(&second) {
        t.fail("same size: the fixtures differ in size");
    }
    copy(&first, &job.input.join("p/test.mkv"));
    write_profile(&job, 40);
    killed_after(&t, &job, "chunk 1/");
    copy(&second, &job.input.join("p/test.mkv"));
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    t.assert_log_contains("temp dir belongs to a different source");
    t.assert_log_not_contains("resuming:");
    t.assert_frames_match(&job.result(), &second);
}
