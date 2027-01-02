//! The scan loop itself: files that arrive later, a job that fails beside a good one, a copy still running, a signaled stop, a crash and a killed encoder.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use avet_tests::{
    Avet, Container, Daemon, Job, T, chmod, copy, docker, image, mkdirs, read, sleep, write,
};
use regex::Regex;
use rstest::rstest;

use crate::t;

const PROFILE: &str = "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n";

fn setup(t: &T, name: &str, profile: &str) -> Job {
    let job = t.job_in(name);
    job.write_profile(profile);
    job
}

// "no jobs" and the chunk lines are the only sign the loop came round again.
fn avet_for<'a>(t: &'a T, job: &Job) -> Avet<'a> {
    t.avet(&job.input, &job.output).rust_log("debug")
}

fn copy_in(from: &Path, to: &Path) {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let hidden = to.with_file_name(format!(".{name}"));
    copy(from, &hidden);
    rename(&hidden, to);
}

fn rename(from: &Path, to: &Path) {
    std::fs::rename(from, to)
        .unwrap_or_else(|error| panic!("rename {} to {}: {error}", from.display(), to.display()));
}

fn bytes(file: &Path) -> Vec<u8> {
    std::fs::read(file).unwrap_or_else(|error| panic!("read {}: {error}", file.display()))
}

fn random(length: usize) -> Vec<u8> {
    let mut data = vec![0; length];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut data))
        .unwrap_or_else(|error| panic!("/dev/urandom: {error}"));
    data
}

fn append(file: &Path, data: &[u8]) {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut file| file.write_all(data))
        .unwrap_or_else(|error| panic!("append to {}: {error}", file.display()));
}

fn write_at(file: &Path, offset: u64, data: &[u8]) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .and_then(|mut file| {
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(data)
        })
        .unwrap_or_else(|error| panic!("write into {}: {error}", file.display()));
}

fn write_sparse(file: &Path, data: &[u8]) {
    use std::os::unix::fs::FileExt;
    let out = std::fs::File::create(file)
        .unwrap_or_else(|error| panic!("create {}: {error}", file.display()));
    out.set_len(data.len() as u64)
        .unwrap_or_else(|error| panic!("size {}: {error}", file.display()));
    for (i, page) in data.chunks(4096).enumerate() {
        if page.iter().any(|&b| b != 0) {
            out.write_all_at(page, i as u64 * 4096)
                .unwrap_or_else(|error| panic!("write into {}: {error}", file.display()));
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

// a file dropped in after the first scan is encoded on a later one
#[rstest]
fn rescan(t: T) {
    let job = setup(&t, "rescan", PROFILE);
    let avet = avet_for(&t, &job).start(2);
    if !avet.wait_for_log("no jobs", 30) {
        t.fail("rescan: avet never reported an idle scan");
    }
    copy_in(&t.fixture("sdr_simple.mkv"), &job.input.join("p/first.mkv"));
    if !avet.wait_for_file(&job.output.join("first.mkv"), 180) {
        t.fail("rescan: the file added after the first scan was never encoded");
    }
    copy_in(
        &t.fixture("sdr_simple.mkv"),
        &job.input.join("p/second.mkv"),
    );
    if !avet.wait_for_file(&job.output.join("second.mkv"), 180) {
        t.fail("rescan: the second file was never encoded");
    }
    if !avet.wait_for_log("[second] done", 60) {
        t.fail("rescan: second never finished");
    }
    avet.kill();
    t.assert_video_codec(&job.output.join("first.mkv"), "av1");
    t.assert_video_codec(&job.output.join("second.mkv"), "av1");
    t.assert_file_exists(&job.input.join("processed/first.mkv"));
    t.assert_file_exists(&job.input.join("processed/second.mkv"));
}

// a job that fails does not take the rest of the scan with it
#[rstest]
fn failing(t: T) {
    let job = setup(&t, "failing", PROFILE);
    copy(&t.fixture("audio_only.mkv"), &job.input.join("p/alpha.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/beta.mkv"));
    let avet = avet_for(&t, &job).start(2);
    if !avet.wait_for_file(&job.output.join("beta.mkv"), 240) {
        t.fail("failing job: the file queued behind it was never encoded");
    }
    if !avet.wait_for_log("[beta] done", 60) {
        t.fail("failing job: beta never finished");
    }
    avet.kill();
    t.assert_log_contains("job failed");
    t.assert_file_not_exists(&job.output.join("alpha.mkv"));
    t.assert_file_exists(&job.output.join(".avet_alpha/.failed"));
    t.assert_file_exists(&job.input.join("processed/beta.mkv"));
    t.assert_file_exists(&job.input.join("p/alpha.mkv"));
}

/// Writes each request to `received` in DIR. The address is the one for NOTIFY_URL.
fn receiver(t: &T, dir: &Path) -> (Container, String) {
    write(
        &dir.join("receiver.pl"),
        r#"use IO::Socket::INET;
my $server = IO::Socket::INET->new(LocalPort => 8000, Listen => 5, ReuseAddr => 1) or die "listen: $!";
open(my $out, '>>', $ARGV[0]) or die "open: $!";
$out->autoflush(1);
STDOUT->autoflush(1);
print "ready\n";
while (my $client = $server->accept) {
    my ($head, $line, $length) = (scalar <$client>, '', 0);
    while (defined($line = <$client>) && $line ne "\r\n") {
        $length = $1 if $line =~ /^content-length:\s*(\d+)/i;
    }
    read($client, my $body, $length);
    print $out "$head$body\n";
    print $client "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    close $client;
}
"#,
    );
    let receiver = Container::start(|run| {
        run.arg("--user")
            .arg(t.user())
            .arg("-v")
            .arg(format!("{}:/n:z", dir.display()))
            .args("--entrypoint perl")
            .arg(image())
            .args("/n/receiver.pl /n/received")
    });
    let ready = || receiver.log().contains("ready");
    for _ in 0..1200 {
        if ready() || !receiver.running() {
            break;
        }
        sleep(0.05);
    }
    if !ready() {
        t.fail("could not start the receiver of the messages");
    }
    let ip = docker()
        .args("inspect -f")
        .arg("{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}")
        .arg(receiver.name())
        .stdout();
    (receiver, format!("NOTIFY_URL=http://{ip}:8000/notify/avet"))
}

// NOTIFY_URL gets a message for a file that gets .failed and one for a file that is done
#[rstest]
fn notify(t: T) {
    let job = setup(&t, "notify", PROFILE);
    let dir = t.dir.join("notify");
    copy(
        &t.fixture("audio_only.mkv"),
        &job.input.join("p/extra/alpha.mkv"),
    );
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/beta.mkv"));
    let (receiver, url) = receiver(&t, &dir);
    let avet = avet_for(&t, &job).docker_arg("-e").docker_arg(url).start(2);
    if !avet.wait_for_log("[beta] done", 240) {
        t.fail("notify: beta never finished");
    }
    let mut waited = 0;
    while !(read(&dir.join("received")).contains("is done")
        && read(&dir.join("received")).contains("alpha.mkv failed"))
        && waited < 15
    {
        sleep(1.0);
        waited += 1;
    }
    avet.kill();
    receiver.remove();
    let received = read(&dir.join("received"))
        .trim_end_matches('\n')
        .to_string();
    if !received
        .lines()
        .any(|line| line.starts_with("POST /notify/avet "))
    {
        t.fail(format!(
            "notify: no POST to the path of NOTIFY_URL: {received}"
        ));
    }
    let json = Regex::new("[ \n]+")
        .unwrap()
        .replace_all(&received, " ")
        .into_owned();
    let failure = Regex::new(
        r#"\{ ?"title": ?"avet: extra/alpha\.mkv failed", ?"body": ?"[^"]+", ?"type": ?"failure", ?"format": ?"text" ?\}"#,
    )
    .unwrap();
    if !failure.is_match(&json) {
        t.fail(format!("notify: no failure message for alpha: {received}"));
    }
    let success = Regex::new(
        r#"\{ ?"title": ?"avet: beta\.mkv is done", ?"body": ?"[^"]* to [^"]* in [^"]*", ?"type": ?"success", ?"format": ?"text" ?\}"#,
    )
    .unwrap();
    if !success.is_match(&json) {
        t.fail(format!("notify: no success message for beta: {received}"));
    }
}

// notify = ["queue"] sends one message for all videos, once none is left, and one for the rest at the end
#[rstest]
fn notify_queue(t: T) {
    let job = setup(
        &t,
        "queue",
        &format!("{PROFILE}[avet]\nnotify = [\"queue\"]\n"),
    );
    let dir = t.dir.join("messages");
    copy(&t.fixture("audio_only.mkv"), &job.input.join("p/a.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/b.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/c.mkv"));
    write(
        &job.input.join("q/encode.toml"),
        "encoder = \"svt-av1\"\n[avet]\nnotify = [\"queue\"]\n[target_quality]\njod = 9.5\n",
    );
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("q/d.mkv"));
    let received = dir.join("received");
    let (receiver, url) = receiver(&t, &dir);
    let avet = avet_for(&t, &job).docker_arg("-e").docker_arg(url).start(2);
    if !avet.wait_for_file(&received, 240) {
        t.fail("queue message: avet never got through the queue");
    }
    sleep(1.0);
    copy_in(&t.fixture("sdr_long.mkv"), &job.input.join("p/e.mkv"));
    if !avet.wait_for_log("[e] starting", 60) {
        t.fail("queue message: the video that came later never started");
    }
    avet.stop(120);
    receiver.remove();
    let received = read(&received);
    if received.matches("POST ").count() != 2
        || !received.contains("avet: 2 videos done, 2 failed")
        || !received.contains("Failed:\\na.mkv: ")
        || !received.contains("Failed for now:\\nd.mkv: ")
        || !received.contains("Done:\\nb.mkv\\nc.mkv")
        || !received.contains("avet: 1 video done")
    {
        t.fail(format!(
            "queue message: not one for the first four and one for the last: {received}"
        ));
    }
}

// a setting the encoder refuses stops the profile before any work, with one message and no .failed, and its fix starts all videos
#[rstest]
fn refused_setting(t: T) {
    let job = setup(&t, "refused", &PROFILE.replace("preset", "prest"));
    let dir = t.dir.join("messages");
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/a.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/b.mkv"));
    write(&job.input.join("q/encode.toml"), PROFILE);
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("q/c.mkv"));
    let (receiver, url) = receiver(&t, &dir);
    let avet = avet_for(&t, &job).docker_arg("-e").docker_arg(url).start(1);
    if !avet.wait_for_log("retrying in 4s", 60) {
        t.fail("refused setting: the profile was not tried again");
    }
    if !avet.wait_for_file(&job.output.join("c.mkv"), 120) {
        t.fail("refused setting: the other profile did not go on");
    }
    t.assert_log_contains("SvtAv1EncApp refuses [encoder_params]: Unprocessed tokens: --prest");
    t.assert_log_not_contains("[a] starting");
    t.assert_log_not_contains("[b]");
    t.assert_dir_not_exists(&job.output.join(".avet_a"));
    write(&job.input.join("p/encode.toml"), PROFILE);
    for name in ["a.mkv", "b.mkv"] {
        if !avet.wait_for_file(&job.output.join(name), 120) {
            t.fail(format!(
                "refused setting: {name} was not encoded after the fix"
            ));
        }
    }
    avet.kill();
    receiver.remove();
    let received = read(&dir.join("received"));
    if received.matches("the profile p has an error").count() != 1 {
        t.fail(format!("refused setting: not one message: {received}"));
    }
}

// a wrong setting shows before the videos of other profiles are done, and one saved during an encode while it runs
#[rstest]
fn refused_before_its_turn(t: T) {
    let slow = "encoder = \"svt-av1\"\n[encoder_params]\npreset = 2\ncrf = 40\n";
    let job = setup(&t, "early", slow);
    let wrong = PROFILE.replace("preset", "prest");
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/a.mkv"));
    write(&job.input.join("q/encode.toml"), &wrong);
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("q/b.mkv"));
    let avet = avet_for(&t, &job)
        .cpus("0.5")
        .docker_args("-e NOTIFY_URL=http://127.0.0.1:9/")
        .start(2);
    if !avet.wait_for_log("[a] encoding:", 120) {
        t.fail("early: the first video never got to its encode");
    }
    copy_in(&t.fixture("sdr_simple.mkv"), &job.input.join("p/a.mp4"));
    write(&job.input.join("r/encode.toml"), &wrong);
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("r/c.mkv"));
    if !avet.wait_for_log("the profile r has an error - retrying", 60) {
        t.fail("early: the new profile was not checked");
    }
    sleep(2.0);
    let frame = avet.exec().arg("status").both();
    for part in [
        "● encode",
        "worker 1 ",
        "✗ q/encode.toml ",
        "✗ r/encode.toml ",
        "▲ p/a.mp4 ",
    ] {
        if !frame.contains(part) {
            t.fail(format!("early: the frame does not show {part}: {frame}"));
        }
    }
    for part in ["▲ could not", "▲ the profile", "│ b.mkv ", "│ c.mkv "] {
        if frame.contains(part) {
            t.fail(format!("early: the frame shows {part}: {frame}"));
        }
    }
    if !avet.wait_for_log("[a] done", 240) {
        t.fail("early: the first video did not finish");
    }
    avet.kill();
    let logs = t.logs();
    let at = |text: &str| logs.find(text).unwrap_or(usize::MAX);
    if at("the profile q has an error") > at("[a] starting")
        || at("the profile r has an error") > at("[a] done")
    {
        t.fail("early: an error waited for the first video");
    }
}

// a video that arrives during an encode runs next if its folder sorts first
#[rstest]
fn next_in_order(t: T) {
    let job = setup(&t, "order", PROFILE);
    copy(&t.fixture("sdr_long.mkv"), &job.input.join("p/a.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/b.mkv"));
    let avet = avet_for(&t, &job).start(600);
    if !avet.wait_for_log("[a] starting", 60) {
        t.fail("order: the first video never started");
    }
    copy_in(
        &t.fixture("sdr_simple.mkv"),
        &job.input.join("0-next/c.mkv"),
    );
    write(&job.input.join("0-next/encode.toml"), PROFILE);
    if !avet.wait_for_log("[b] done", 240) {
        t.fail("order: the last video never finished");
    }
    avet.kill();
    let logs = t.logs();
    let at = |text: &str| logs.find(text).unwrap_or(usize::MAX);
    if !(at("[a] done") < at("[c] starting") && at("[c] done") < at("[b] starting")) {
        t.fail("order: the new video did not run between the two others");
    }
}

// a video still being copied is left for the ones that are ready
#[rstest]
fn growing_beside_others(t: T) {
    let job = setup(&t, "beside", PROFILE);
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/b.mkv"));
    let growing = job.input.join("p/a.mkv");
    let done = t.dir.join("beside.done");
    append(&growing, &random(30000));
    let avet = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut n = 0;
            while !done.is_file() && n < 1200 {
                append(&growing, &random(3000));
                n += 1;
                sleep(0.05);
            }
        });
        let avet = avet_for(&t, &job).start(2);
        if !avet.wait_for_log("[b] done", 60) {
            t.fail("growing beside: the finished file waited for the growing one");
        }
        write(&done, "");
        avet
    });
    avet.kill();
    t.assert_log_contains("[a] still being written");
}

// a video deleted before its turn is no failure
#[rstest]
fn gone_before_start(t: T) {
    let job = setup(&t, "gone", PROFILE);
    let video = job.input.join("p/a.mkv");
    copy(&t.fixture("sdr_simple.mkv"), &video);
    let avet = avet_for(&t, &job).stable_interval_ms("3000").start(1);
    if !avet.wait_for_log("1 job(s) queued", 60) {
        t.fail("gone: the video was not queued");
    }
    sleep(1.0);
    let _ = std::fs::remove_file(&video);
    if !avet.wait_for_log("[a] not starting, the file is gone", 30) {
        t.fail("gone: avet did not leave the video out");
    }
    sleep(3.0);
    avet.kill();
    t.assert_log_not_contains("job failed");
}

// --once ends when nothing is left to encode, with 1 if a video failed, waits for a GPU or its profile is refused
#[rstest]
#[case::all_done(PROFILE, "sdr_simple.mkv", 0)]
#[case::one_failed(PROFILE, "audio_only.mkv", 1)]
#[case::refused("encoder = \"nope\"\n", "sdr_simple.mkv", 1)]
#[case::no_gpu(
    "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\n",
    "sdr_simple.mkv",
    1
)]
fn once(t: T, #[case] profile: &str, #[case] second: &str, #[case] expected: i32) {
    let job = setup(&t, "once", PROFILE);
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/a.mkv"));
    write(&job.input.join("q/encode.toml"), profile);
    copy(&t.fixture(second), &job.input.join("q/b.mkv"));
    for run in ["first", "second"] {
        let rc = avet_for(&t, &job).arg("--once").start(1).ended(180);
        if rc != expected {
            t.fail(format!(
                "once: the {run} avet exited with {rc}, expected {expected}"
            ));
        }
    }
    t.assert_file_exists(&job.output.join("a.mkv"));
    t.assert_file_exists(&job.input.join("processed/a.mkv"));
}

// DONE_COMMAND runs once per video with its result and paths, and a failure of its own changes nothing
#[rstest]
fn done_command(t: T) {
    let job = setup(&t, "command", PROFILE);
    copy(&t.fixture("audio_only.mkv"), &job.input.join("p/a.mkv"));
    copy(
        &t.fixture("sdr_simple.mkv"),
        &job.input.join("p/S 1/b b.mkv"),
    );
    let script = t.dir.join("done.sh");
    write(
        &script,
        r#"#!/bin/sh
[ "$AVET_STATUS" = failed ] || [ -s "$AVET_OUTPUT" ] || exit 7
[ -s "$AVET_SOURCE" ] || exit 8
echo "$AVET_STATUS|$AVET_SOURCE|$AVET_OUTPUT|$AVET_PROFILE|${AVET_REASON:+reason}" >>/output/said
echo "hello from the script"
sleep 300 &
exit 3
"#,
    );
    chmod(&script, 0o755);
    let rc = avet_for(&t, &job)
        .docker_arg("-v")
        .docker_arg(format!("{}:/done.sh:ro,z", script.display()))
        .docker_args("-e DONE_COMMAND=/done.sh")
        .arg("--once")
        .start(2)
        .ended(120);
    if rc != 1 {
        t.fail(format!("done command: avet exited with {rc}, expected 1"));
    }
    let said = read(&job.output.join("said"));
    let expected = "failed|/input/p/a.mkv||p|reason\ndone|/input/processed/S 1/b b.mkv|/output/S 1/b b.mkv|p|\n";
    if said.trim_end() != expected.trim_end() {
        t.fail(format!("done command: it got {said}"));
    }
    t.assert_log_contains("[b b] DONE_COMMAND failed (exit status: 3):\nhello from the script");
}

// a copy still running is waited out, and the whole file is encoded
#[rstest]
fn growing(t: T) {
    let job = setup(
        &t,
        "growing",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 40\n",
    );
    let source = t.fixture("pattern.mkv");
    let file = job.input.join("p/test.mkv");
    let done = t.dir.join("growing.done");
    let avet = avet_for(&t, &job).stable_interval_ms("").start(2);
    if !avet.wait_for_log("no jobs", 30) {
        t.fail("growing: avet never reported an idle scan");
    }
    // Keeps growing until avet has said it noticed, so a descheduled container cannot miss
    // the whole window and encode a file that was never growing for it.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut n = 0;
            while !done.is_file() && n < 90 {
                append(&file, &random(30000));
                n += 1;
                sleep(1.0);
            }
            let pattern = bytes(&source);
            let part = pattern.len() / 5 + 1;
            let hidden = job.input.join("p/.test.mkv");
            write(&hidden, &pattern[..part]);
            rename(&hidden, &file);
            // Each pause is longer than one 3 s interval of avet and shorter than two.
            for k in 1..=4 {
                sleep(4.0);
                append(&file, &pattern[k * part..pattern.len().min((k + 1) * part)]);
            }
        });
        if !avet.wait_for_log("still being written", 90) {
            t.fail("growing: avet did not wait for the copy");
        }
        write(&done, "");
    });
    if !avet.wait_for_file(&job.output.join("test.mkv"), 180) {
        t.fail("growing: never encoded after the copy finished");
    }
    avet.kill();
    t.assert_log_not_contains("job failed");
    // A fragment would encode and mux just as happily, only shorter.
    t.assert_video_frames(&job.output.join("test.mkv"), 240);
    t.assert_frames_match(&job.output.join("test.mkv"), &source);
}

// a copy that stalls halfway waits until it is whole: an MKV cut short, and a TS whose copier set the full size first
#[rstest]
fn stalled(t: T) {
    let job = setup(
        &t,
        "stalled",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 40\n",
    );
    let mkv = bytes(&t.fixture("pattern.mkv"));
    let ts = bytes(&t.fixture("gop_h264.ts"));
    let cut = job.input.join("p/cut.mkv");
    let sized = job.input.join("p/sized.ts");
    write(&cut, &mkv[..mkv.len() / 2]);
    write(&sized, &ts[..ts.len() / 2]);
    append(&sized, &vec![0; ts.len() - ts.len() / 2]);
    let avet = avet_for(&t, &job).start(1);
    if !avet.wait_for_log("[cut] /input/p/cut.mkv ends before its container says", 60) {
        t.fail("stalled: avet did not see that the MKV is cut short");
    }
    if !avet.wait_for_log("[sized] /input/p/sized.ts ends in zeros", 60) {
        t.fail("stalled: avet did not see the zeros at the end of the TS");
    }
    sleep(3.0);
    t.assert_dir_not_exists(&job.output.join(".avet_cut"));
    t.assert_dir_not_exists(&job.output.join(".avet_sized"));
    append(&cut, &mkv[mkv.len() / 2..]);
    write_at(&sized, 0, &ts);
    if !avet.wait_for_log("[cut] done", 180) {
        t.fail("stalled: the MKV was never encoded once whole");
    }
    if !avet.wait_for_log("[sized] done", 180) {
        t.fail("stalled: the TS was never encoded once whole");
    }
    avet.kill();
    t.assert_log_not_contains("job failed");
    t.assert_video_frames(&job.output.join("cut.mkv"), 240);
    t.assert_frames_match(&job.output.join("cut.mkv"), &t.fixture("pattern.mkv"));
    t.assert_video_frames(&job.output.join("sized.mkv"), 240);
    t.assert_frames_match(&job.output.join("sized.mkv"), &t.fixture("gop_h264.ts"));
}

// files that hold still while they look unfinished: an AVI ffmpeg wrote to a pipe is whole, a MOV that ends in PCM silence
// and a sparse copy whose gaps are PCM silence are taken after the wait, an MKV cut short fails until it grows and again
// when a new copy stalls, and an MKV whose second half is zeros or that has a gap where its clusters should be fails
#[rstest]
fn stalled_verdicts(t: T) {
    let job = setup(
        &t,
        "verdicts",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    let piped = t
        .ffmpeg()
        .args("-nostdin -hide_banner -loglevel error")
        .args("-f lavfi -i testsrc2=size=320x240:rate=24:duration=2 -c:v mpeg4 -q:v 3")
        .args("-f avi pipe:1")
        .bytes();
    write(&job.input.join("p/piped.avi"), piped);
    t.ffmpeg()
        .args("-nostdin -hide_banner -loglevel error")
        .args("-f lavfi -i testsrc2=size=320x180:rate=24:duration=2")
        .args("-f lavfi -i sine=frequency=440:duration=2,apad=whole_dur=4,aformat=channel_layouts=stereo")
        .args("-c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a pcm_s16le")
        .args("-movflags +faststart")
        .arg(job.input.join("p/silence.mov"))
        .output();
    let quiet = t.dir.join("quiet.mkv");
    t.ffmpeg()
        .args("-nostdin -hide_banner -loglevel error")
        .args("-f lavfi -i testsrc2=size=320x180:rate=24:duration=4")
        .args("-f lavfi -i anullsrc=r=48000:cl=stereo:nb_samples=4800 -t 4")
        .args("-c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a pcm_s16le")
        .arg(&quiet)
        .output();
    write_sparse(&job.input.join("p/sparse.mkv"), &bytes(&quiet));
    let mkv = bytes(&t.fixture("pattern.mkv"));
    let cut = job.input.join("p/cut.mkv");
    let gap = job.input.join("p/gap.mkv");
    write(&cut, &mkv[..mkv.len() / 2]);
    write(&gap, &mkv[..65536]);
    write_at(&gap, 4 * 65536, &mkv[4 * 65536..]);
    let sized = job.input.join("p/sized.mkv");
    write(&sized, &mkv[..mkv.len() / 2]);
    append(&sized, &vec![0; mkv.len() - mkv.len() / 2]);
    let noisy = t.dir.join("noisy.mkv");
    t.ffmpeg()
        .args("-nostdin -hide_banner -loglevel error")
        .args("-f lavfi -i testsrc2=size=640x360:rate=24:duration=2,noise=alls=80:allf=t")
        .args("-c:v libx264 -preset ultrafast -crf 8 -pix_fmt yuv420p")
        .arg(&noisy)
        .output();
    let noise = bytes(&noisy);
    let download = job.input.join("p/download.mkv");
    write(&download, &noise[..2 << 20]);
    write_at(&download, 3 << 20, &noise[3 << 20..]);
    let avet = avet_for(&t, &job).stalled_copy_ms("5000").start(1);
    if !avet.wait_for_log("[piped] done", 120) {
        t.fail("verdicts: the AVI from a pipe was not encoded");
    }
    if !avet.wait_for_log(
        "[silence] /input/p/silence.mov has ended in zeros for 5s without changing - taken as finished",
        120,
    ) {
        t.fail("verdicts: the MOV that ends in silence was not taken");
    }
    if !avet.wait_for_log("[silence] done", 120) {
        t.fail("verdicts: the MOV that ends in silence was not encoded");
    }
    if !avet.wait_for_log(
        "[sparse] /input/p/sparse.mkv has had gaps for 5s without changing, all where its container allows zeros",
        120,
    ) {
        t.fail("verdicts: the sparse copy whose gaps are silence was not taken");
    }
    if !avet.wait_for_log("[sparse] done", 120) {
        t.fail("verdicts: the sparse copy whose gaps are silence was not encoded");
    }
    if !avet.wait_for_log("[cut] job failed - the source stays", 120) {
        t.fail("verdicts: the MKV cut short did not fail");
    }
    let marker = read(&job.output.join(".avet_cut/.failed"));
    if !marker.contains("ends before its container says and hasn't changed for 5s") {
        t.fail(format!(
            "verdicts: the marker of the MKV cut short holds '{}'",
            marker.trim_end_matches('\n')
        ));
    }
    if !avet.wait_for_log("[sized] job failed - the source stays", 120) {
        t.fail("verdicts: the MKV whose second half is zeros did not fail");
    }
    let marker = read(&job.output.join(".avet_sized/.failed"));
    if !marker.contains("ends in zeros where its data should be and hasn't changed for 5s") {
        t.fail(format!(
            "verdicts: the marker of the MKV whose second half is zeros holds '{}'",
            marker.trim_end_matches('\n')
        ));
    }
    if !avet.wait_for_log("[gap] job failed - the source stays", 120) {
        t.fail("verdicts: the MKV with a gap where its clusters should be did not fail");
    }
    let marker = read(&job.output.join(".avet_gap/.failed"));
    if !marker.contains(
        "has gaps no data was written to where its data should be and hasn't changed for 5s",
    ) {
        t.fail(format!(
            "verdicts: the marker of the MKV with a gap holds '{}'",
            marker.trim_end_matches('\n')
        ));
    }
    if !avet.wait_for_log("[download] job failed - the source stays", 120) {
        t.fail("verdicts: the MKV with a gap past its first megabyte did not fail");
    }
    write(&cut, &mkv[..mkv.len() * 3 / 5]);
    if !avet.wait_for_log_count("[cut] job failed - the source stays", 2, 120) {
        t.fail("verdicts: the MKV copied again and cut short again did not fail");
    }
    append(&cut, &mkv[mkv.len() * 3 / 5..]);
    if !avet.wait_for_log("[cut] done", 180) {
        t.fail("verdicts: the MKV was not encoded once whole");
    }
    write_at(&download, 2 << 20, &noise[2 << 20..3 << 20]);
    if !avet.wait_for_log("[download] done", 180) {
        t.fail("verdicts: the MKV was not encoded once its gap was filled");
    }
    avet.kill();
    t.assert_log_contains(
        "[gap] /input/p/gap.mkv has gaps no data was written to - waiting for the copy to finish",
    );
    t.assert_video_frames(&job.output.join("piped.mkv"), 48);
    t.assert_video_frames(&job.output.join("silence.mkv"), 48);
    t.assert_video_frames(&job.output.join("sparse.mkv"), 96);
    t.assert_video_frames(&job.output.join("cut.mkv"), 240);
    t.assert_video_frames(&job.output.join("download.mkv"), 48);
}

// a download that keeps growing is no stalled one, however long it has gaps
#[rstest]
fn growing_gaps(t: T) {
    const PIECE: usize = 1 << 20;
    let job = setup(&t, "growing", PROFILE);
    let whole = bytes(&t.fixture("pattern.mkv"));
    let file = job.input.join("p/test.mkv");
    let last = whole.len() - PIECE;
    write(&file, &whole[..PIECE]);
    write_at(&file, last as u64, &whole[last..]);
    let avet = avet_for(&t, &job).stalled_copy_ms("4000").start(1);
    if !avet.wait_for_log("has gaps no data was written to - waiting", 60) {
        t.fail("growing: the gap was not noticed");
    }
    for at in (PIECE..last).step_by(PIECE) {
        write_at(&file, at as u64, &whole[at..last.min(at + PIECE)]);
        sleep(1.5);
    }
    if !avet.wait_for_log("[test] done", 180) {
        t.fail("growing: the finished download was not encoded");
    }
    avet.kill();
    t.assert_log_not_contains("job failed");
}

// a signal while a copy is still running starts no encode
#[rstest]
fn waiting(t: T) {
    let job = setup(&t, "waiting", PROFILE);
    let file = job.input.join("p/test.mkv");
    let done = t.dir.join("waiting.done");
    let avet = avet_for(&t, &job).stable_interval_ms("").start(2);
    if !avet.wait_for_log("no jobs", 30) {
        t.fail("waiting: avet never reported an idle scan");
    }
    let rc = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut n = 0;
            while !done.is_file() && n < 90 {
                append(&file, &random(30000));
                n += 1;
                sleep(1.0);
            }
        });
        if !avet.wait_for_log("still being written", 90) {
            t.fail("waiting: avet did not wait for the copy");
        }
        let rc = avet.stop(20);
        write(&done, "");
        rc
    });
    if rc != 0 {
        t.fail(format!(
            "waiting: avet exited with {rc} while the copy still grew, expected 0"
        ));
    }
    t.assert_log_contains("not starting, avet is stopping");
    t.assert_dir_not_exists(&job.output.join(".avet_test"));
}

// SIGTERM mid-encode: the job is finished, then the loop ends
#[rstest]
fn sigterm(t: T) {
    let job = setup(
        &t,
        "sigterm",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 4\ncrf = 40\n[scene_detection]\nextra_split = 24\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
    let avet = avet_for(&t, &job).cpus("0.5").start(2);
    if !avet.wait_for_log("chunk 1/", 240) {
        t.fail("sigterm: no chunk was encoded before the signal");
    }
    let rc = avet.stop(300);
    if rc != 0 {
        t.fail(format!("sigterm: avet exited with {rc}, expected 0"));
    }
    let logs = t.logs();
    let line_of = |text: &str| {
        logs.lines()
            .position(|line| line.contains(text))
            .map(|line| line + 1)
    };
    let signal_line = line_of("signal received");
    let merge_line = line_of("merging chunks");
    if signal_line.unwrap_or(999999) >= merge_line.unwrap_or(0) {
        t.fail("sigterm: the signal came after the last chunk, not mid-encode");
    }
    t.assert_log_contains("stopping after test");
    // A marker here would lock out a file nothing is wrong with.
    t.assert_log_not_contains("job failed");
    t.assert_dir_not_exists(&job.output.join(".avet_test"));
    t.assert_frames_match(&job.output.join("test.mkv"), &t.fixture("pattern.mkv"));
    t.assert_decodes_cleanly(&job.output.join("test.mkv"));
    if t.log_capture(r"\] chunk 1/[0-9]* - .* MB - ([0-9hms]*) left$")
        .is_empty()
    {
        t.fail("sigterm: the first chunk line tells no time left");
    }
}

// avet dying three times in a row without a finished chunk locks the file out; a hangup it was told about is no such death
#[rstest]
fn crashes(t: T) {
    let job = setup(
        &t,
        "crashes",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 4\ncrf = 40\n[scene_detection]\nextra_split = 24\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
    // what the OOM killer or an abort in a decoder leaves: no signal avet could act on
    let crash = || {
        let avet = avet_for(&t, &job).cpus("0.5").start(2);
        if !avet.wait_for_log("] encoding:", 240) {
            t.fail("crashes: the job did not get to the encode");
        }
        avet.kill();
    };
    crash();
    crash();
    let avet = avet_for(&t, &job).cpus("0.5").start(2);
    if !avet.wait_for_log("] encoding:", 240) {
        t.fail("crashes: the job did not get to the encode before the stop");
    }
    avet.signal("HUP");
    if !avet.wait_for_log("signal received", 30) {
        t.fail("crashes: the hangup was not logged");
    }
    avet.kill();
    // Had the stop counted, this start would be refused before the encode.
    crash();
    t.assert_file_not_exists(&job.output.join(".avet_test/.failed"));
    avet_for(&t, &job).run_timed(60, "job failed");
    t.assert_log_contains("stopped 3 times in a row");
    t.assert_file_exists(&job.output.join(".avet_test/.failed"));
    t.assert_file_not_exists(&job.output.join("test.mkv"));
    t.assert_file_exists(&job.input.join("p/test.mkv"));
}

// four crashes, each after another finished chunk: the job goes on to the end
#[rstest]
fn crashes_with_progress(t: T) {
    let job = setup(
        &t,
        "progress",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 40\n[scene_detection]\nextra_split = 24\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
    for _ in 0..4 {
        let avet = avet_for(&t, &job).cpus("0.5").start(2);
        if !avet.wait_for_log(" fps - ", 240) {
            t.fail("crashes with progress: no chunk was finished");
        }
        avet.kill();
        t.assert_file_not_exists(&job.output.join("test.mkv"));
    }
    avet_for(&t, &job).must_run(&job.output.join("test.mkv"), 240);
    t.assert_log_not_contains("job failed");
    t.assert_frames_match(&job.output.join("test.mkv"), &t.fixture("pattern.mkv"));
}

// an encoder killed three times in a row, as the out-of-memory killer does, locks the file out as well
#[rstest]
fn killed(t: T) {
    let job = setup(
        &t,
        "killed",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 2\ncrf = 40\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
    let avet = avet_for(&t, &job).cpus("0.5").start(1);
    let mut kills = 0;
    let mut waited = 0;
    while !job.output.join(".avet_test/.failed").is_file() && waited < 960 {
        if avet.exec().args("pkill -KILL -f SvtAv1EncApp").ok() {
            kills += 1;
        }
        sleep(0.25);
        waited += 1;
    }
    avet.kill();
    if kills < 3 {
        t.fail(format!("killed: only {kills} kills reached an encoder"));
    }
    t.assert_log_contains("stopped 3 times in a row");
    t.assert_file_exists(&job.output.join(".avet_test/.failed"));
    t.assert_file_not_exists(&job.output.join("test.mkv"));
    t.assert_file_exists(&job.input.join("p/test.mkv"));
}

// a second signal stops it there and then
#[rstest]
fn twice(t: T) {
    let job = setup(
        &t,
        "twice",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 4\ncrf = 40\n[scene_detection]\nextra_split = 24\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
    let avet = avet_for(&t, &job).cpus("0.5").start(2);
    if !avet.wait_for_log("chunk 1/", 240) {
        t.fail("twice: no chunk was encoded before the signal");
    }
    avet.signal("TERM");
    if !avet.wait_for_log("signal received", 30) {
        t.fail("twice: the first signal was not logged");
    }
    let rc = avet.stop(60);
    if rc != 130 {
        t.fail(format!(
            "twice: expected exit 130 after the second signal, got {rc}"
        ));
    }
    t.assert_log_contains("second signal");
    t.assert_file_not_exists(&job.output.join("test.mkv"));
}

// a second signal also ends a tool that writes nothing while it works, when no container ends with avet
#[rstest]
fn orphans(t: T) {
    let job = setup(
        &t,
        "orphans",
        "[avet]\nvideo = \"copy\"\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"96k\"\n",
    );
    t.ffmpeg()
        .args("-nostdin -y -hide_banner -loglevel error -f lavfi -i color=size=64x64:rate=1")
        .args("-f lavfi -i sine=frequency=440:sample_rate=48000 -t 1200 -c:v libx264 -c:a flac")
        .arg(job.input.join("p/test.mkv"))
        .output();
    let avet = avet_for(&t, &job)
        .cpus("0.25")
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg("avet; echo \"avet exited with $?\"; exec sleep infinity")
        .start(2);
    let mut waited = 0;
    while !avet
        .exec()
        .args("pgrep -f")
        .arg(r"ffmpeg .*tracks\.mkv")
        .ok()
        && waited < 120
    {
        sleep(1.0);
        waited += 1;
    }
    if waited >= 120 {
        t.fail("orphans: the audio was never extracted");
    }
    avet.exec().args("pkill -TERM -x avet").output();
    if !avet.wait_for_log("signal received", 30) {
        t.fail("orphans: the first signal was not logged");
    }
    avet.exec().args("pkill -TERM -x avet").output();
    if !avet.wait_for_log("avet exited with 130", 30) {
        t.fail("orphans: avet did not exit with 130 after the second signal");
    }
    sleep(1.0);
    let processes = avet.exec().args("ps -eo stat=,comm=").stdout();
    let left = processes.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let state = fields.next().unwrap_or_default();
        !state.starts_with('Z') && fields.next() == Some("ffmpeg")
    });
    if left {
        t.fail("orphans: ffmpeg kept running after avet stopped");
    }
    avet.kill();
}

// a second avet on the same folders waits, takes over once the first stops, and stops on a signal
#[rstest]
fn twin(t: T) {
    let job = setup(&t, "twin", PROFILE);
    let first = avet_for(&t, &job).start(2);
    if !first.wait_for_log("no jobs", 30) {
        t.fail("twin: the first avet never reported an idle scan");
    }
    let second = avet_for(&t, &job).start(2);
    if !second.wait_for_log("another avet works on /output", 30) {
        t.fail("twin: the second avet did not wait");
    }
    t.assert_log_not_contains("no jobs");
    first.kill();
    if !second.wait_for_log("no jobs", 30) {
        t.fail("twin: the second avet did not take over");
    }
    let rc = second.stop(20);
    if rc != 0 {
        t.fail(format!("twin: the second avet exited with {rc}"));
    }
}

// a second avet on the same input with an output folder of its own waits as well
#[rstest]
fn twin_input(t: T) {
    let job = setup(&t, "twin_input", PROFILE);
    let first = avet_for(&t, &job).start(2);
    if !first.wait_for_log("no jobs", 30) {
        t.fail("twin input: the first avet never reported an idle scan");
    }
    let other = Job {
        input: job.input.clone(),
        output: t.dir.join("twin_input/out.2"),
    };
    mkdirs(&other.output);
    let second = avet_for(&t, &other).start(2);
    if !second.wait_for_log("another avet works on /input", 30) {
        t.fail("twin input: the second avet did not wait");
    }
    t.assert_log_not_contains("no jobs");
    second.kill();
    first.kill();
}

// with TERM=dumb the log carries no color codes, also on a terminal
#[rstest]
fn plain_log(t: T) {
    let job = setup(&t, "plain_log", PROFILE);
    let avet = avet_for(&t, &job).docker_args("-t -e TERM=dumb").start(2);
    if !avet.wait_for_log("no jobs", 30) {
        t.fail("plain log: avet never reported an idle scan");
    }
    avet.stop(20);
    if t.logs_raw().contains('\x1b') {
        t.fail("plain log: the log has color codes with TERM=dumb");
    }
}

// a failure that clears on its own waits twice as long each time, not just for the next scan
#[rstest]
fn backoff(t: T) {
    let job = setup(&t, "backoff", "encoder = \"nope\"\n");
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/test.mkv"));
    let started = now();
    let avet = avet_for(&t, &job).start(1);
    if !avet.wait_for_log("retrying in 16s", 60) {
        t.fail("backoff: no fifth attempt within 60 s");
    }
    let elapsed = now() - started;
    avet.kill();
    if elapsed < 12 {
        t.fail(format!(
            "backoff: five attempts within {elapsed}s at a 1 s poll"
        ));
    }
    t.assert_log_not_contains("clears on its own");
}

// an encoder that cannot be started is retried like any failure that clears on its own, never locked out
#[rstest]
fn unstartable(t: T) {
    let job = setup(&t, "unstartable", PROFILE);
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/test.mkv"));
    let encoder = t.dir.join("SvtAv1EncApp");
    write(&encoder, "not a program\n");
    chmod(&encoder, 0o644);
    let avet = avet_for(&t, &job)
        .docker_arg("-v")
        .docker_arg(format!(
            "{}:/usr/local/bin/SvtAv1EncApp:ro,z",
            encoder.display()
        ))
        .start(1);
    if !avet.wait_for_log("retrying in 16s", 120) {
        t.fail("unstartable: no fifth attempt within 120 s");
    }
    avet.kill();
    t.assert_log_contains("start encoder");
    t.assert_log_not_contains("stopped 3 times in a row");
    t.assert_file_not_exists(&job.output.join(".avet_test/.failed"));
}

// a full output disk is waited out, whether the tracks or a chunk run out of space
#[rstest]
#[case::tracks("0", "ffmpeg track extraction failed")]
#[case::chunk("0:v", "is the disk full?")]
fn full(t: T, #[case] streams: &str, #[case] message: &str) {
    let job = setup(
        &t,
        "full",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 5\n",
    );
    let avet = avet_for(&t, &job)
        .docker_args("--tmpfs /full:size=8m,mode=1777 -e OUTPUT_DIR=/full")
        .start(5);
    if !avet.wait_for_log("no jobs", 30) {
        t.fail("full: avet never reported an idle scan");
    }
    avet.exec()
        .args("sh -c")
        .arg(r#"dd if=/dev/zero of=/full/filler bs=1024 count=$(( $(df -k /full | awk "NR == 2 { print \$4 }") - 64 )) 2>/dev/null"#)
        .output();
    let source = t.dir.join("source.mkv");
    t.ff()
        .arg("-i")
        .arg(t.fixture("pattern.mkv"))
        .arg("-map")
        .arg(streams)
        .args("-c copy")
        .arg(&source)
        .output();
    copy_in(&source, &job.input.join("p/test.mkv"));
    if !avet.wait_for_log(message, 120) {
        t.fail(format!("full: the log never said {message}"));
    }
    avet.exec().args("rm /full/filler").output();
    if !avet.wait_for_log("[test] done", 120) {
        t.fail("full: the job did not finish once there was space");
    }
    write(
        &job.output.join("test.mkv"),
        avet.exec().args("cat /full/test.mkv").bytes(),
    );
    avet.kill();
    t.assert_log_not_contains("could not write failure marker");
    t.assert_log_not_contains("source kept");
    t.assert_video_frames(&job.output.join("test.mkv"), 240);
    t.assert_file_exists(&job.input.join("processed/test.mkv"));
}

// a mux cut short by a full disk gives back what it wrote and what the next attempt writes again
#[rstest]
fn full_mux(t: T) {
    let job = setup(&t, "full_mux", PROFILE);
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/test.mkv"));
    let mkvmerge = t.dir.join("mkvmerge");
    write(
        &mkvmerge,
        r#"#!/bin/sh
out=""
for arg; do
    [ "$out" = next ] && out=$arg
    [ "$arg" = -o ] && out=next
done
case "$out" in
*/muxed.mkv)
    head -c 100000 /dev/zero >"$out"
    echo "Error: No space left to write to '$out'." | tee /dev/stderr
    exit 2
    ;;
esac
exec /usr/bin/mkvmerge "$@"
"#,
    );
    chmod(&mkvmerge, 0o755);
    let avet = avet_for(&t, &job)
        .docker_arg("-v")
        .docker_arg(format!(
            "{}:/usr/local/bin/mkvmerge:ro,z",
            mkvmerge.display()
        ))
        .start(60);
    if !avet.wait_for_log("[test] job failed - retrying", 120) {
        t.fail("full_mux: the mux did not fail as one that clears on its own");
    }
    avet.kill();
    t.assert_file_not_exists(&job.output.join(".avet_test/muxed.mkv"));
    t.assert_file_not_exists(&job.output.join(".avet_test/tracks.mkv"));
    t.assert_file_not_exists(&job.output.join(".avet_test/video.ivf"));
    let chunks = std::fs::read_dir(job.output.join(".avet_test/chunks"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                .count()
        })
        .unwrap_or(0);
    if chunks == 0 {
        t.fail("full_mux: the chunks a resume needs are gone");
    }
}

// started with nohup, a hangup leaves avet running
#[rstest]
fn nohup(t: T) {
    let job = setup(&t, "nohup", PROFILE);
    let avet = avet_for(&t, &job)
        .docker_args("--entrypoint nohup")
        .arg("avet")
        .start(2);
    if !avet.wait_for_log("no jobs", 30) {
        t.fail("nohup: avet never reported an idle scan");
    }
    avet.signal("HUP");
    sleep(5.0);
    if !avet.running() {
        t.fail("nohup: a hangup stopped avet");
    }
    let rc = avet.stop(20);
    if rc != 0 {
        t.fail(format!("nohup: avet did not stop on SIGTERM (rc {rc})"));
    }
}

// until avet exits on its own, at most 10 s
fn start_once(avet: Avet<'_>) -> i32 {
    let avet = avet.start(2);
    let mut waited = 0;
    while avet.running() && waited < 10 {
        sleep(1.0);
        waited += 1;
    }
    avet.stop(20)
}

// avet refuses at the start what would run it on the wrong folders
#[rstest]
fn refused(t: T) {
    let job = setup(&t, "nested", PROFILE);
    let rc = start_once(avet_for(&t, &job).docker_args("-e OUTPUT_DIR=/input/p/out"));
    if rc == 0 || rc == 124 {
        t.fail(format!("nested: avet started anyway (rc {rc})"));
    }
    t.assert_log_contains("is inside the input folder");
    if job.input.join("p/out").exists() {
        t.fail("nested: the refused output folder was created");
    }
    let rc = start_once(avet_for(&t, &job).arg("--help-me"));
    if rc == 0 || rc == 124 {
        t.fail(format!("argument: avet started anyway (rc {rc})"));
    }
    t.assert_log_contains("unknown argument --help-me");
    let rc = start_once(avet_for(&t, &job).args("--version --version"));
    if rc == 0 || rc == 124 {
        t.fail(format!("two arguments: avet took them (rc {rc})"));
    }
    let rc = start_once(avet_for(&t, &job).arg("--help"));
    if rc != 0 {
        t.fail(format!("--help: exited with {rc}"));
    }
    t.assert_log_contains("usage: avet [--once] [--input FOLDER] [--output FOLDER]");
    let job = setup(&t, "readonly", PROFILE);
    chmod(&job.input, 0o555);
    let rc = start_once(avet_for(&t, &job));
    chmod(&job.input, 0o755);
    if rc == 0 || rc == 124 {
        t.fail(format!("read-only input: avet started anyway (rc {rc})"));
    }
    t.assert_log_contains("the input folder /input has to be writable");
    let job = setup(&t, "readonly-output", PROFILE);
    chmod(&job.output, 0o555);
    let rc = start_once(avet_for(&t, &job));
    chmod(&job.output, 0o755);
    if rc == 0 || rc == 124 {
        t.fail(format!("read-only output: avet started anyway (rc {rc})"));
    }
    t.assert_log_contains("the output folder /output has to be writable");
}

// The image sets both variables, and a relative folder has to stay the same one from any working directory.
#[rstest]
fn folder_options(t: T) {
    let job = setup(&t, "options", PROFILE);
    avet_for(&t, &job)
        .docker_args("-w /input")
        .args("--input p --output ../output/av1")
        .run_timed(30, "avet started");
    t.assert_log_contains("input=/input/p output=/input/../output/av1");
}

// SIGTERM while idle: the poll sleep ends with it, it is not slept out
#[rstest]
fn idle(t: T) {
    let job = setup(&t, "idle", PROFILE);
    let avet = avet_for(&t, &job).start(120);
    if !avet.wait_for_log("no jobs", 30) {
        t.fail("idle: avet never reported an idle scan");
    }
    let rc = avet.stop(20);
    if rc != 0 {
        t.fail(format!(
            "idle: avet did not stop within 20s of SIGTERM (rc {rc})"
        ));
    }
    t.assert_log_contains("signal received");
}

// a broken file named like a full disk is failed, not waited out
#[rstest]
fn full_name(t: T) {
    let job = setup(&t, "500", "[avet]\nvideo = \"copy\"\n");
    write(
        &job.input.join("p/No space left on device.mkv"),
        random(4096),
    );
    let avet = avet_for(&t, &job).start(1);
    if !avet.wait_for_file(
        &job.output.join(".avet_No space left on device/.failed"),
        60,
    ) {
        t.fail("disk full name: the broken file got no .failed");
    }
    avet.kill();
    t.assert_log_not_contains("retrying");
}

// ffmpeg answers SIGTERM with exit code 255: retried, and three in a row lock the file out
fn stopped_ffmpeg<'a>(t: &'a T, name: &str, times: u32) -> (Job, Daemon<'a>) {
    let job = setup(
        t,
        name,
        "[avet]\nvideo = \"copy\"\n[audio]\nmode = \"encode\"\ncodec = \"flac\"\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
    let wrap = t.dir.join(name).join("wrap");
    write(&wrap.join("left"), format!("{times}\n"));
    write(
        &wrap.join("ffmpeg"),
        r#"#!/bin/sh
left=$(cat /wrap/left)
case " $* " in *tracks.mkv*)
    if [ "$left" -gt 0 ]; then
        echo $((left - 1)) > /wrap/left
        /usr/local/bin/ffmpeg -stream_loop -1 "$@" &
        p=$!
        sleep 0.5
        kill -TERM $p
        wait $p
        exit $?
    fi ;;
esac
exec /usr/local/bin/ffmpeg "$@"
"#,
    );
    chmod(&wrap.join("ffmpeg"), 0o755);
    let avet = avet_for(t, &job)
        .docker_arg("-v")
        .docker_arg(format!("{}:/wrap:z", wrap.display()))
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg("cp /usr/local/bin/avet /wrap/avet && exec /wrap/avet")
        .start(1);
    (job, avet)
}

#[rstest]
fn ffmpeg_stopped_once(t: T) {
    let (job, avet) = stopped_ffmpeg(&t, "501", 1);
    if !avet.wait_for_log("[test] done", 120) {
        t.fail("ffmpeg stopped once: the job was not retried to the end");
    }
    avet.kill();
    t.assert_log_contains("job failed - retrying");
    t.assert_file_not_exists(&job.output.join(".avet_test/.failed"));
    t.assert_file_exists(&job.output.join("test.mkv"));
}

#[rstest]
fn ffmpeg_stopped_always(t: T) {
    let (job, avet) = stopped_ffmpeg(&t, "502", 99);
    if !avet.wait_for_file(&job.output.join(".avet_test/.failed"), 120) {
        t.fail("ffmpeg stopped every time: no .failed");
    }
    avet.kill();
    t.assert_log_contains("stopped 3 times in a row");
    t.assert_file_not_exists(&job.output.join("test.mkv"));
}

// a share that is away for a moment: the job is retried, whether that hits the copy check, the scene detection or the tracks beside it, whose failure keeps the scenes
#[rstest]
#[case::copy_check("-frames:a 1", 1)]
#[case::scenes("yuv4mpegpipe", 2)]
#[case::tracks("/tracks.mkv", 1)]
fn unreachable_once(t: T, #[case] call: &str, #[case] detections: usize) {
    let job = setup(
        &t,
        "share",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 11\ncrf = 50\n",
    );
    copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
    let wrap = t.dir.join("wrap");
    write(
        &wrap.join("ffmpeg"),
        format!(
            r#"#!/bin/sh
case " $* " in *"{call}"*)
    if mkdir /wrap/hit 2>/dev/null; then
        echo "Error opening input: Host is down" >&2
        exit 146
    fi ;;
esac
exec /usr/local/bin/ffmpeg "$@"
"#
        ),
    );
    chmod(&wrap.join("ffmpeg"), 0o755);
    let avet = avet_for(&t, &job)
        .docker_arg("-v")
        .docker_arg(format!("{}:/wrap:z", wrap.display()))
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg("cp /usr/local/bin/avet /wrap/avet && exec /wrap/avet")
        .start(1);
    if !avet.wait_for_log("[test] done", 120) {
        t.fail("the job was not retried to the end");
    }
    avet.kill();
    t.assert_log_contains("job failed - retrying");
    let detected = t.logs().matches("DEBUG [test] scene detection\n").count();
    if detected != detections {
        t.fail(format!(
            "the scenes were detected {detected} times, not {detections}"
        ));
    }
    let out = job.output.join("test.mkv");
    t.assert_packets_identical(&out, "a:0", &t.fixture("pattern.mkv"), "a:0");
}

// a copy that ends early is tried twice, and again twice once .failed is gone
#[rstest]
fn short_copy(t: T) {
    let job = setup(&t, "short", "[avet]\nvideo = \"copy\"\n");
    copy(&t.fixture("gop_h264.mp4"), &job.input.join("p/test.mp4"));
    let wrap = t.dir.join("wrap");
    write(
        &wrap.join("mkvmerge"),
        r#"#!/bin/sh
case " $* " in *"/muxed.mkv --"*) set -- --split parts:-00:00:05 "$@" ;; esac
exec /usr/bin/mkvmerge "$@"
"#,
    );
    chmod(&wrap.join("mkvmerge"), 0o755);
    let avet = avet_for(&t, &job)
        .docker_arg("-v")
        .docker_arg(format!("{}:/wrap:z", wrap.display()))
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg("cp /usr/local/bin/avet /wrap/avet && exec /wrap/avet")
        .start(1);
    let failed = job.output.join(".avet_test/.failed");
    for round in 1..=2 {
        if !avet.wait_for_file(&failed, 60) {
            t.fail(format!("short copy: no .failed in round {round}"));
            break;
        }
        if !read(&failed).contains("twice in a row") {
            t.fail(format!("short copy: .failed has {}", read(&failed)));
        }
        if round == 1 {
            std::fs::remove_file(&failed).expect("remove .failed");
        }
    }
    if !avet.wait_for_log_count("job failed - retrying", 2, 10) {
        t.fail("short copy: no second try after .failed was removed");
    }
    avet.kill();
    t.assert_file_not_exists(&job.output.join("test.mkv"));
}

// a line break in a file name stays on its log line
#[rstest]
fn line_break(t: T) {
    let job = setup(&t, "503", "[avet]\nvideo = \"copy\"\n");
    copy(
        &t.fixture("sdr_simple.mkv"),
        &job.input
            .join("p/film\n2026-01-01T00:00:00.000000Z ERROR forged.mkv"),
    );
    let avet = avet_for(&t, &job).start(1);
    if !avet.wait_for_log("done", 60) {
        t.fail("line break: the job did not finish");
    }
    avet.kill();
    if Regex::new("(?m)^2026-01-01T00:00:00.000000Z ERROR forged")
        .unwrap()
        .is_match(&t.logs_raw())
    {
        t.fail("line break: the file name forged a log line");
    }
    t.assert_log_contains("[film\\n2026-01-01T00:00:00.000000Z ERROR forged] starting");
}

// ffmpeg stopped before the scene detector's first byte is retried as well
#[rstest]
fn ffmpeg_first_byte(t: T) {
    let job = setup(
        &t,
        "504",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/test.mkv"));
    let wrap = t.dir.join("504/wrap");
    write(
        &wrap.join("ffmpeg"),
        r#"#!/bin/sh
case " $* " in *"yuv4mpegpipe pipe:1"*)
    if [ ! -e /wrap/fired ]; then
        touch /wrap/fired
        exit 255
    fi ;;
esac
exec /usr/local/bin/ffmpeg "$@"
"#,
    );
    chmod(&wrap.join("ffmpeg"), 0o755);
    let avet = avet_for(&t, &job)
        .docker_arg("-v")
        .docker_arg(format!("{}:/wrap:z", wrap.display()))
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg("cp /usr/local/bin/avet /wrap/avet && exec /wrap/avet")
        .start(1);
    if !avet.wait_for_log("[test] done", 120) {
        t.fail("ffmpeg stopped before its first byte: the job was not retried to the end");
    }
    avet.kill();
    t.assert_log_contains("job failed - retrying");
    t.assert_file_not_exists(&job.output.join(".avet_test/.failed"));
    t.assert_file_exists(&job.output.join("test.mkv"));
}

// cropdetect stopped from outside each time reaches the limit of three killed runs
#[rstest]
fn cropdetect_stopped(t: T) {
    let job = setup(
        &t,
        "505",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\ncrop = true\n",
    );
    copy(&t.fixture("sdr_simple.mkv"), &job.input.join("p/test.mkv"));
    let wrap = t.dir.join("505/wrap");
    write(
        &wrap.join("ffmpeg"),
        r#"#!/bin/sh
case " $* " in *cropdetect*) exit 255 ;; esac
exec /usr/local/bin/ffmpeg "$@"
"#,
    );
    chmod(&wrap.join("ffmpeg"), 0o755);
    let avet = avet_for(&t, &job)
        .docker_arg("-v")
        .docker_arg(format!("{}:/wrap:z", wrap.display()))
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg("cp /usr/local/bin/avet /wrap/avet && exec /wrap/avet")
        .start(1);
    if !avet.wait_for_file(&job.output.join(".avet_test/.failed"), 60) {
        t.fail("cropdetect stopped each time: no .failed after three runs");
    }
    avet.kill();
    t.assert_file_exists(&job.input.join("p/test.mkv"));
}

// the work folder of a file deleted from its profile goes at the next start, the one of a file still there stays
#[rstest]
fn source_gone(t: T) {
    let job = setup(&t, "source_gone", PROFILE);
    copy(&t.fixture("audio_only.mkv"), &job.input.join("p/gone.mkv"));
    copy(&t.fixture("audio_only.mkv"), &job.input.join("p/kept.mkv"));
    let gone = job.output.join(".avet_gone");
    let kept = job.output.join(".avet_kept");
    let avet = avet_for(&t, &job).start(2);
    if !avet.wait_for_file(&gone.join(".failed"), 120)
        || !avet.wait_for_file(&kept.join(".failed"), 120)
    {
        t.fail("source gone: the two broken files did not fail");
    }
    avet.kill();
    std::fs::remove_file(job.input.join("p/gone.mkv"))
        .unwrap_or_else(|error| panic!("remove gone.mkv: {error}"));
    avet_for(&t, &job).run_timed(60, "no jobs");
    t.assert_dir_not_exists(&gone);
    t.assert_dir_exists(&kept);
    t.assert_log_contains("its source /input/p/gone.mkv is gone");
}
