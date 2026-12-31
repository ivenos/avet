//! What a user sees of a running avet: the log at its default level and `status`.

use std::io::Write;

use avet_tests::{Job, LABEL, T, chmod, copy, docker, image, sleep, write};
use rstest::rstest;

use crate::t;

fn setup(t: &T, name: &str, profile: &str) -> Job {
    let job = t.job_in(name);
    job.write_profile(profile);
    job
}

// a file queued by the rescan during a job and gone when the job ends leaves the queue once avet is idle
#[rstest]
fn gone_from_queue(t: T) {
    let job = setup(
        &t,
        "gone",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 2\ncrf = 40\n[scene_detection]\nextra_split = 24\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/first.mkv"));
    let avet = t.avet(&job.input, &job.output).cpus("0.25").start(6);
    if !avet.wait_for_log("[first] starting", 120) {
        t.fail("gone: the job did not start");
    }
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/late.mkv"));
    let mut waited = 0;
    loop {
        let frame = avet.exec().arg("status").both();
        if frame
            .find("─ next ─")
            .is_some_and(|next| frame[next..].contains("│ late.mkv "))
        {
            break;
        }
        if waited >= 60 || avet.logs().contains("[first] done:") {
            t.fail("gone: late.mkv was not queued while the job ran");
            break;
        }
        sleep(1.0);
        waited += 1;
    }
    if !avet.wait_for_log("[first] done:", 600) {
        t.fail("gone: the job did not finish");
    }
    let _ = std::fs::remove_file(job.input.join("p/late.mkv"));
    sleep(10.0);
    let frame = avet.exec().arg("status").both();
    if !frame.contains("waiting for files") {
        t.fail(format!("gone: avet is not idle: {frame}"));
    }
    if frame.contains("late.mkv") || frame.contains("queued") {
        t.fail(format!("gone: a file that is gone stays queued: {frame}"));
    }
    avet.kill();
    t.assert_log_not_contains("[late] starting");
}

// status lists what waits for the user with its reason, also after a restart, until it is fixed
#[rstest]
fn needs_attention(t: T) {
    let profile = "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n";
    let job = setup(&t, "attention", profile);
    copy(
        &t.fixture("audio_only.mkv"),
        &job.input.join("p/broken.mkv"),
    );
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/fine.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("bare/a.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("q/b.mkv"));
    let refused = job.input.join("q/encode.toml");
    write(&refused, profile.replace("preset", "prest"));
    let start = || t.avet(&job.input, &job.output).start(2);
    let expect = |avet: &avet_tests::Daemon, parts: &[&str], absent: &[&str]| {
        let mut waited = 0;
        loop {
            let frame = avet.exec().arg("status").both();
            let missing: Vec<_> = parts.iter().filter(|p| !frame.contains(**p)).collect();
            let extra: Vec<_> = absent.iter().filter(|p| frame.contains(**p)).collect();
            if missing.is_empty() && extra.is_empty() {
                return;
            }
            if waited >= 90 {
                t.fail(format!(
                    "attention: missing {missing:?}, unexpected {extra:?} in: {frame}"
                ));
                return;
            }
            sleep(1.0);
            waited += 1;
        }
    };
    let all = [
        "watching /input · 3 need attention",
        "─ needs attention ─",
        "│ ✗ q/encode.toml ",
        "refuses [encoder_params]: Unprocessed tokens: --prest",
        "│ ✗ p/broken.mkv ",
        "│ ▲ bare ",
        "it holds videos but no encode.toml",
        "delete .avet_<name>/.failed to retry",
        "waiting for files",
    ];
    let avet = start();
    expect(&avet, &all, &["▲ fine", "✗ fine"]);
    expect(&avet, &["│ ✓ fine.mkv "], &[]);
    avet.kill();

    let avet = start();
    expect(&avet, &all, &["─ done ─"]);
    write(&refused, profile);
    write(&job.input.join("bare/encode.toml"), profile);
    let _ = std::fs::remove_file(job.input.join("p/broken.mkv"));
    expect(
        &avet,
        &["│ ✓ a.mkv ", "│ ✓ b.mkv ", "waiting for files"],
        &["attention"],
    );
    chmod(&job.input, 0o000);
    expect(&avet, &["│ ▲ /input ", "Permission denied"], &[]);
    chmod(&job.input, 0o755);
    expect(&avet, &["waiting for files"], &["attention"]);
    avet.kill();
}

// at the default level the log holds what avet found and decided, not its steps and probes
#[rstest]
fn short_log(t: T) {
    let job = setup(
        &t,
        "short",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 3\n",
    );
    copy(&t.fixture("sdr_ffv1.mkv"), &job.input.join("p/test.mkv"));
    t.avet(&job.input, &job.output)
        .rust_log("info")
        .software_gpu()
        .must_run(&job.output.join("test.mkv"), 600);
    t.assert_log_contains(" INFO avet started ");
    t.assert_log_contains(" INFO [test] starting /input/p/test.mkv");
    t.assert_log_contains(" INFO [test] 1 chunk");
    t.assert_log_contains(" INFO [test] workers: ");
    t.assert_log_contains(" INFO [test] encoder args: ");
    t.assert_log_contains(" INFO [test] target quality: JOD 9 floor");
    t.assert_log_contains(" INFO [test] encoding: 1 chunk, ");
    t.assert_log_contains(" INFO [test] chunk 00001 target crf ");
    t.assert_log_contains(" INFO [test] done: ");
    t.assert_log_not_contains("] indexing");
    t.assert_log_not_contains("] scene detection");
    t.assert_log_not_contains("probe 1/");
    t.assert_log_not_contains("] chunk 1/1 - ");
    t.assert_log_not_contains("] merging chunks");
    t.assert_log_not_contains("] processing audio");
    t.assert_log_not_contains("] muxing to");
    t.assert_log_not_contains("] validating output");
    t.assert_log_not_contains("job(s) queued");
    t.assert_log_not_contains("DEBUG");
}

// status prints one frame of the job at work and of the file behind it, and fails where no avet runs
#[rstest]
fn status(t: T) {
    let job = setup(
        &t,
        "status",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 4\ncrf = 40\n[scene_detection]\nextra_split = 24\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/first.mkv"));
    copy(
        &t.fixture("sdr_simple.mkv"),
        &job.input.join("p/second.mkv"),
    );
    let avet = t.avet(&job.input, &job.output).cpus("0.5").start(2);
    if !avet.wait_for_log("[first] encoding:", 240) {
        t.fail("status: the job did not get to the encode");
    }
    let mut frame = String::new();
    let mut rc = 0;
    let mut waited = 0;
    while waited < 30 {
        let status = avet.exec().arg("status").merged();
        frame = status.text();
        rc = status.code;
        if frame.contains("worker 1   chunk") {
            break;
        }
        sleep(1.0);
        waited += 1;
    }
    if rc != 0 {
        t.fail(format!("status: exited with {rc} beside a running avet"));
    }
    for part in [
        "▶▶ avet",
        "watching /input · 1 queued",
        "│ first.mkv ",
        "AV1 ",
        "● encode",
        "worker 1   chunk",
        "─ next ─",
        "│ second.mkv ",
    ] {
        if !frame.contains(part) {
            t.fail(format!("status: the frame does not show: {part}"));
        }
    }
    if frame.contains('\x1b') {
        t.fail("status: the frame for a pipe holds escape codes");
    }

    let elsewhere = docker()
        .args("exec -e OUTPUT_DIR=/tmp")
        .arg(avet.container())
        .arg("status")
        .merged();
    if elsewhere.code == 0 {
        t.fail("status: exited with 0 for a folder no avet works on");
    }
    if !elsewhere.text().contains("no avet is running for /tmp") {
        t.fail(format!(
            "status: a folder no avet works on is answered with: {}",
            elsewhere.text()
        ));
    }
    let other_temp = docker()
        .args("exec -e TMPDIR=/tmp/other")
        .arg(avet.container())
        .arg("status")
        .merged();
    if other_temp.code == 0
        || !other_temp
            .text()
            .contains("its state is not in /tmp/other/avet-")
    {
        t.fail(format!(
            "status: with another temp folder beside a running avet the answer is: {}",
            other_temp.text()
        ));
    }
    let dumb = docker()
        .args("exec -t -e TERM=dumb")
        .arg(avet.container())
        .args("timeout 10 status")
        .merged();
    if dumb.code != 0 || dumb.text().contains('\x1b') || !dumb.text().contains("▶▶ avet") {
        t.fail(format!(
            "status: in a terminal with TERM=dumb the answer is: {:?}",
            dumb.text()
        ));
    }
    avet.kill();

    let alone = docker()
        .args("run --rm --label")
        .arg(LABEL)
        .arg(image())
        .arg("status")
        .merged();
    if alone.code == 0 {
        t.fail("status: exited with 0 without a running avet");
    }
    if !alone.text().contains("no avet is running for /output") {
        t.fail(format!(
            "status: without a running avet the answer is: {}",
            alone.text()
        ));
    }
}

// a file still being copied in when its job begins shows the size it has once the copy is done, not the one it began with
#[rstest]
fn grown_size(t: T) {
    let job = setup(
        &t,
        "grown",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 4\ncrf = 40\n[scene_detection]\nextra_split = 24\n",
    );
    let source = std::fs::read(t.fixture("pattern.mkv")).expect("read pattern.mkv");
    let file = job.input.join("p/grown.mkv");
    let append = |data: &[u8]| {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .and_then(|mut f| f.write_all(data))
            .expect("append to grown.mkv");
    };
    let mut written = source.len() / 10;
    write(&file, &source[..written]);
    let avet = t
        .avet(&job.input, &job.output)
        .stable_interval_ms("1000")
        .cpus("0.5")
        .start(2);
    while written < source.len() && !avet.logs().contains("[grown] file is still being written") {
        let next = (written + 100_000).min(source.len());
        append(&source[written..next]);
        written = next;
        sleep(0.3);
    }
    append(&source[written..]);
    if !avet.wait_for_log("[grown] encoding:", 240) {
        t.fail("grown: the job did not get to the encode");
    }
    let frame = avet.exec().arg("status").both();
    let size = format!("· {:.1} MB", source.len() as f64 / 1e6);
    if !frame.contains(&size) {
        t.fail(format!("grown: the frame does not show {size}: {frame}"));
    }
    avet.kill();
}

// target quality probes leave the job's progress alone: while its only chunk is probed, the job stays at 0 %
#[rstest]
fn probes_no_progress(t: T) {
    let job = setup(
        &t,
        "probes",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 9.0\nmax_probes = 3\n",
    );
    copy(&t.fixture("sdr_ffv1.mkv"), &job.input.join("p/test.mkv"));
    let avet = t.avet(&job.input, &job.output).software_gpu().start(2);
    let mut seen = false;
    let mut waited = 0;
    while waited < 600 {
        let frame = avet.exec().arg("status").both();
        if avet.logs().contains("] chunk 00001 target crf ") {
            break;
        }
        if frame.contains("probing") || frame.contains("measuring") {
            seen = true;
            if !frame.contains(" 0 %") {
                t.fail(format!(
                    "probes: the job moves on while its chunk is probed: {frame}"
                ));
                break;
            }
        }
        sleep(0.5);
        waited += 1;
    }
    if !seen {
        t.fail("probes: no frame showed a probe");
    }
    avet.kill();
}
