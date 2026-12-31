//! Tests for job.rs: full encode pipeline, lifecycle, scaling, resume, failure handling.

use std::path::{Path, PathBuf};

use avet_tests::{Job, T, chmod, copy, mkdirs, read, size, write};
use rstest::rstest;

use crate::t;

fn symlink(target: &str, link: &Path) {
    std::os::unix::fs::symlink(target, link)
        .unwrap_or_else(|error| panic!("link {}: {error}", link.display()));
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn text(path: &Path) -> String {
    read(path).trim_end_matches('\n').to_string()
}

fn taken(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

// baseline: output created, source in processed/, temp dir removed
#[rstest]
fn baseline(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_file_nonempty(&output.join("test.mkv"));
    t.assert_file_exists(&input.join("processed/test.mkv"));
    t.assert_file_not_exists(&input.join("p/test.mkv"));
    t.assert_dir_not_exists(&output.join(".avet_test"));
    t.assert_log_contains("% of the source) in ");
}

// keep_temp=true: temp dir preserved
#[rstest]
fn keep_temp(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_dir_exists(&output.join(".avet_test"));
}

// scale: 720p down to 360p, and a smaller source is not scaled up
#[rstest]
fn scale_down(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_720p.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nscale = 360\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_video_height(&output.join("test.mkv"), 360);
    t.assert_log_contains("auto-scale");
    t.assert_log_contains("workers:");
}

#[rstest]
fn scale_noop(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nscale = 720\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_video_height(&output.join("test.mkv"), 360);
}

// FFVship and avet read each other's index files
#[rstest]
fn resume_index(t: T) {
    let video = t.dir.join("test.mkv");
    copy(&t.fixture("sdr_simple.mkv"), &video);
    let ffvship = |index: &Path| {
        t.tool("FFVship")
            .arg("-s")
            .arg(&video)
            .arg("-e")
            .arg(&video)
            .args("-m CVVDP --start 0 --end 1 --gpu-id 0 --cache-index --verbose --source-index")
            .arg(index)
            .stdout()
    };
    let encode = |job: &Job| {
        copy(&video, &job.input.join("p/test.mkv"));
        write(
            &job.profile(),
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n",
        );
        t.avet(&job.input, &job.output).must_run(&job.result(), 120);
        job.output.join(".avet_test/frame-index.ffindex")
    };

    let job = t.job_in("reused");
    let index = job.output.join(".avet_test/frame-index.ffindex");
    mkdirs(&job.output.join(".avet_test"));
    ffvship(&index);
    if !index.is_file() {
        t.fail("resume: FFVship wrote no index");
    }
    encode(&job);
    t.assert_log_contains("reusing existing index");

    let index = encode(&t.job_in("fresh"));
    let said = ffvship(&index);
    if !said.contains("Successfully read index from") {
        t.fail(format!("FFVship does not read avet's index: {said}"));
    }
}

// multi-file: two videos in same profile, both encoded and moved
#[rstest]
fn multi_file(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/alpha.mkv"));
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/beta.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("beta.mkv"), 240);
    t.assert_file_nonempty(&output.join("alpha.mkv"));
    t.assert_file_nonempty(&output.join("beta.mkv"));
    t.assert_file_exists(&input.join("processed/alpha.mkv"));
    t.assert_file_exists(&input.join("processed/beta.mkv"));
}

// multiple profiles: two profile dirs, independent configs
#[rstest]
fn multi_profile(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("movies"));
    mkdirs(&input.join("series"));
    mkdirs(&output);
    copy(
        &t.fixture("sdr_simple.mkv"),
        &input.join("movies/alpha.mkv"),
    );
    copy(&t.fixture("sdr_720p.mkv"), &input.join("series/beta.mkv"));
    write(
        &input.join("movies/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    write(
        &input.join("series/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nscale = 360\n",
    );
    if !t.avet(&input, &output).run(&output.join("beta.mkv"), 240) {
        t.fail("multi-profile: no beta output");
    }
    t.assert_file_nonempty(&output.join("alpha.mkv"));
    t.assert_file_nonempty(&output.join("beta.mkv"));
    t.assert_video_height(&output.join("beta.mkv"), 360);
    t.assert_file_exists(&input.join("processed/alpha.mkv"));
    t.assert_file_exists(&input.join("processed/beta.mkv"));
}

// .failed workflow: write marker, block retry, recover after fix
#[rstest]
fn failed_marker(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("dv5.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&input, &output).run_timed(60, "job failed");
    t.assert_file_not_exists(&output.join("test.mkv"));
    t.assert_file_exists(&output.join(".avet_test/.failed"));
    t.assert_log_contains("has an IPT base layer");

    t.avet(&input, &output)
        .rust_log("debug")
        .run_timed(15, "no jobs");
    t.assert_log_contains("permanently failed");
    t.assert_log_not_contains("indexing");

    let _ = std::fs::remove_file(output.join(".avet_test/.failed"));
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_file_nonempty(&output.join("test.mkv"));
    t.assert_file_exists(&input.join("processed/test.mkv"));
}

// a folder in a profile comes out as the same folder
#[rstest]
fn folder(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p/Show/Season 1"));
    mkdirs(&input.join("p/Show/Season 2"));
    mkdirs(&input.join("p/Show/Specials"));
    mkdirs(&output);
    copy(
        &t.fixture("sdr_simple.mkv"),
        &input.join("p/Show/Season 1/Episode 01.mkv"),
    );
    copy(
        &t.fixture("sdr_simple.mkv"),
        &input.join("p/Show/Season 2/Episode 01.mkv"),
    );
    copy(
        &t.fixture("sdr_simple.mkv"),
        &input.join("p/Show/Specials/Special.mkv"),
    );
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("Show/Specials/Special.mkv"), 360);
    t.assert_file_nonempty(&output.join("Show/Season 1/Episode 01.mkv"));
    t.assert_file_nonempty(&output.join("Show/Season 2/Episode 01.mkv"));
    t.assert_file_exists(&input.join("processed/Show/Season 1/Episode 01.mkv"));
    t.assert_file_exists(&input.join("processed/Show/Season 2/Episode 01.mkv"));
    t.assert_file_exists(&input.join("processed/Show/Specials/Special.mkv"));
    t.assert_dir_not_exists(&input.join("p/Show"));
    t.assert_dir_exists(&input.join("p"));
    t.assert_dir_not_exists(&output.join("Show/Season 1/.avet_Episode 01"));
    t.assert_file_not_exists(&output.join("Episode 01.mkv"));
    t.assert_log_not_contains("share this name");
}

// done.json resume: second run skips already-encoded chunks
#[rstest]
fn done_resume(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n",
    );
    if !t.avet(&input, &output).run(&output.join("test.mkv"), 120) {
        t.fail("done resume: first encode failed");
    }
    copy(&input.join("processed/test.mkv"), &input.join("p/test.mkv"));
    std::fs::remove_file(output.join("test.mkv")).expect("done resume: remove the first output");
    if !t
        .avet(&input, &output)
        .rust_log("debug")
        .run(&output.join("test.mkv"), 90)
    {
        t.fail("done resume: second encode failed");
    }
    t.assert_log_contains("already done");
    t.assert_file_nonempty(&output.join("test.mkv"));
}

// and a chunk is known again by the size it has with its film grain
#[rstest]
fn done_resume_film_grain(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    t.ff()
        .args("-f lavfi -i color=gray:size=320x180:rate=24,noise=alls=12:allf=t+u -frames:v 24 -c:v ffv1")
        .arg(input.join("p/test.mkv"))
        .output();
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nfilm_grain = true\nkeep_temp = true\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    copy(&input.join("processed/test.mkv"), &input.join("p/test.mkv"));
    std::fs::remove_file(output.join("test.mkv"))
        .expect("done resume film grain: remove the first output");
    t.avet(&input, &output)
        .rust_log("debug")
        .must_run(&output.join("test.mkv"), 90);
    t.assert_log_contains("chunk 00001 already done");
}

// edge cases: a single picture, a name at the 255-byte limit, a file without video, an output larger than its source
#[rstest]
fn one_frame(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("one_frame.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_video_frames(&output.join("test.mkv"), 1);
    t.assert_frames_match(&output.join("test.mkv"), &t.fixture("one_frame.mkv"));
    t.assert_audio_samples_identical(&output.join("test.mkv"), &t.fixture("one_frame.mkv"), 0);
}

#[rstest]
fn long_name(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    let long = "x".repeat(250);
    copy(
        &t.fixture("sdr_simple.mkv"),
        &input.join(format!("p/{long}.mkv")),
    );
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join(format!("{long}.mkv")), 120);
    t.assert_file_exists(&input.join(format!("processed/{long}.mkv")));
}

#[rstest]
fn audio_only(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("audio_only.mkv"), &input.join("p/test.mkv"));
    write(&input.join("p/encode.toml"), "encoder = \"svt-av1\"\n");
    t.avet(&input, &output).run_timed(60, "job failed");
    t.assert_file_not_exists(&output.join("test.mkv"));
    if !read(&output.join(".avet_test/.failed")).contains("no video track") {
        t.fail("audio only: .failed does not name the missing video");
    }
}

#[rstest]
fn larger(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "[avet]\nvideo = \"copy\"\n[audio]\nmode = \"encode\"\ncodec = \"pcm_s24le\"\n",
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_log_contains("the output is larger than the source");
    t.assert_audio_codec(&output.join("test.mkv"), 0, "pcm_s24le");
}

// an empty output file is a leftover, not a finished encode
#[rstest]
fn empty_output(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    write(&output.join("test.mkv"), "");
    t.avet(&input, &output).run_timed(180, "[test] done");
    t.assert_log_contains("ignoring empty output file");
    t.assert_video_frames(&output.join("test.mkv"), 240);
    t.assert_file_exists(&input.join("processed/test.mkv"));
}

#[rstest]
fn failed_archiving(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    write(&input.join("processed"), "");
    let script = t.dir.join("done.sh");
    write(
        &script,
        "#!/bin/sh\necho \"$AVET_STATUS|$AVET_SOURCE|$AVET_OUTPUT\" >>/output/said\n",
    );
    chmod(&script, 0o755);
    let avet = || {
        t.avet(&input, &output)
            .docker_arg("-v")
            .docker_arg(format!("{}:/done.sh:ro,z", script.display()))
            .docker_args("-e DONE_COMMAND=/done.sh")
    };
    avet().must_run(&output.join("test.mkv"), 120);
    t.assert_log_contains("archiving the source failed");
    t.assert_file_not_exists(&output.join("said"));
    t.assert_file_exists(&input.join("p/test.mkv"));
    t.assert_file_exists(&output.join(".avet_test/delivered"));
    t.assert_file_not_exists(&output.join(".avet_test/done.json"));
    let _ = std::fs::remove_file(input.join("processed"));
    avet().run_timed(30, "DONE_COMMAND finished");
    t.assert_log_contains("already encoded - archiving the source");
    if read(&output.join("said")) != "done|/input/processed/test.mkv|/output/test.mkv\n" {
        t.fail("the command did not run once for the archived source");
    }
    t.assert_file_exists(&input.join("processed/test.mkv"));
    t.assert_file_not_exists(&input.join("p/test.mkv"));
    t.assert_dir_not_exists(&output.join(".avet_test"));
}

#[rstest]
fn archive_mount(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    let processed = t.dir.join("processed");
    mkdirs(&input.join("p"));
    mkdirs(&input.join("processed"));
    mkdirs(&output);
    mkdirs(&processed);
    let long = "x".repeat(250);
    copy(
        &t.fixture("sdr_simple.mkv"),
        &input.join(format!("p/{long}.mkv")),
    );
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    chmod(&input.join("p"), 0o555);
    t.avet(&input, &output)
        .processed(&processed)
        .must_run(&output.join(format!("{long}.mkv")), 120);
    chmod(&input.join("p"), 0o755);
    t.assert_log_contains("remove the original after copying it");
    t.assert_file_exists(&input.join(format!("p/{long}.mkv")));
    t.assert_file_not_exists(&processed.join(format!("{long}.mkv")));
    let avet = t
        .avet(&input, &output)
        .processed(&processed)
        .rust_log("debug")
        .start(2);
    if !avet.wait_for_log("no jobs", 30) {
        t.fail("archive mount: the source was not archived");
    }
    avet.kill();
    t.assert_same_bytes(
        &processed.join(format!("{long}.mkv")),
        &t.fixture("sdr_simple.mkv"),
    );
    t.assert_file_not_exists(&input.join(format!("p/{long}.mkv")));
    if entries(&output)
        .iter()
        .any(|name| name.starts_with(".avet_"))
    {
        t.fail("archive mount: the temp dir was left behind");
    }
}

// avet takes a tool next to its own binary first, so a script there stands in for mkvmerge
fn with_mkvmerge(t: &T, number: u32, script: &str) -> (PathBuf, PathBuf) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    let mkvmerge = t.dir.join("mkvmerge");
    write(&mkvmerge, format!("#!/bin/sh\n{script}"));
    chmod(&mkvmerge, 0o755);
    let avet = t
        .avet(&input, &output)
        .docker_arg("-v")
        .docker_arg(format!(
            "{}:/usr/local/bin/mkvmerge:ro,z",
            mkvmerge.display()
        ))
        .start(999999);
    if !avet.wait_for_log("job failed", 180) {
        t.fail(format!("stand-in mkvmerge {number}: the job did not fail"));
    }
    avet.kill();
    (input, output)
}

// a mux that lost frames is not delivered
#[rstest]
fn lost_frames(t: T) {
    let (input, output) = with_mkvmerge(
        &t,
        700,
        r#"out=""; prev=""
for arg; do [ "$prev" = "-o" ] && out=$arg; prev=$arg; done
/usr/bin/mkvmerge "$@"; rc=$?
case "$out" in
    */muxed.mkv) ffmpeg -nostdin -v error -y -i "$out" -map 0 -c copy -frames:v 200 "$out.cut.mkv" && mv "$out.cut.mkv" "$out" ;;
esac
exit $rc
"#,
    );
    t.assert_log_contains("output holds 200 video frames");
    t.assert_file_not_exists(&output.join("test.mkv"));
    t.assert_file_exists(&input.join("p/test.mkv"));
    t.assert_file_exists(&output.join(".avet_test/.failed"));
}

// a source that changes while its output is muxed is not delivered, and is tried again
#[rstest]
fn source_changed(t: T) {
    let (input, output) = with_mkvmerge(
        &t,
        701,
        r#"case " $* " in *"/muxed.mkv "*) printf x >> /input/p/test.mkv ;; esac
exec /usr/bin/mkvmerge "$@"
"#,
    );
    t.assert_log_contains("changed during the encode");
    t.assert_log_contains("job failed - retrying");
    t.assert_file_not_exists(&output.join("test.mkv"));
    t.assert_file_exists(&input.join("p/test.mkv"));
    t.assert_file_not_exists(&output.join(".avet_test/.failed"));
}

// a file that appears under the output's name during the job is not overwritten
#[rstest]
fn output_appears(t: T) {
    let (input, output) = with_mkvmerge(
        &t,
        702,
        r#"[ ! -f /output/.avet_test/video.ivf ] || [ -e /output/test.mkv ] || printf 'not avet' > /output/test.mkv
exec /usr/bin/mkvmerge "$@"
"#,
    );
    write(&t.dir.join("expected"), "not avet");
    t.assert_log_contains("output already exists");
    t.assert_log_not_contains("muxing to");
    t.assert_same_bytes(&output.join("test.mkv"), &t.dir.join("expected"));
    t.assert_file_exists(&input.join("p/test.mkv"));
}

// chunks that join to fewer frames than the list accounts for stop the job
#[rstest]
fn short_join(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nkeep_temp = true\n",
    );
    if !t.avet(&input, &output).run(&output.join("test.mkv"), 120) {
        t.fail("short join: first encode failed");
    }
    std::fs::rename(input.join("processed/test.mkv"), input.join("p/test.mkv"))
        .expect("short join: move the source back");
    std::fs::remove_file(output.join("test.mkv")).expect("short join: remove the first output");
    // done.json holds a chunk's size: the first IVF frame swallowing the second leaves it at that size.
    let chunks = output.join(".avet_test/chunks");
    let chunk = entries(&chunks)
        .into_iter()
        .find(|name| name.ends_with(".ivf"))
        .map(|name| chunks.join(name))
        .expect("short join: no chunk");
    let mut bytes = std::fs::read(&chunk).expect("short join: read the chunk");
    let field = |bytes: &[u8], at: usize| {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    };
    let first = field(&bytes, 32);
    let second = field(&bytes, 44 + first as usize);
    let size = first + 12 + second;
    bytes[32..36].copy_from_slice(&size.to_le_bytes());
    std::fs::write(&chunk, bytes).expect("short join: write the chunk");
    t.avet(&input, &output).run_timed(120, "job failed");
    t.assert_log_contains("the joined chunks hold 239 frames");
    t.assert_file_not_exists(&output.join("test.mkv"));
    t.assert_file_exists(&input.join("p/test.mkv"));
}

// an option the encoder refuses stops the profile with a scaled video as well
#[rstest]
fn refused_option(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\nfilm-grain = 99\n[avet]\nscale = 90\n",
    );
    t.avet(&input, &output).run_timed(60, "has an error");
    t.assert_log_contains("refuses [encoder_params]");
    t.assert_dir_not_exists(&output.join(".avet_test"));
    t.assert_file_not_exists(&output.join("test.mkv"));
}

// a source whose name is taken in processed/ is archived under a number, and the log says so
#[rstest]
fn archive_name_taken(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&input.join("processed"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(&input.join("processed/test.mkv"), "earlier\n");
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_same_bytes(
        &input.join("processed/test.2.mkv"),
        &t.fixture("sdr_simple.mkv"),
    );
    t.assert_log_contains("[test] archived as /input/processed/test.2.mkv, the name was taken");
}

// a source named outside ASCII
#[rstest]
fn non_ascii(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    let name = "Die Brücke 進撃";
    copy(
        &t.fixture("sdr_simple.mkv"),
        &input.join(format!("p/{name}.mkv")),
    );
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    t.avet(&input, &output)
        .must_run(&output.join(format!("{name}.mkv")), 120);
    t.assert_file_exists(&input.join(format!("processed/{name}.mkv")));
}

// the output is in place and another video of the same size takes the source's place before the archiving
#[rstest]
fn same_size(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    let first = t.dir.join("fx/a.mkv");
    let second = t.dir.join("fx/b.mkv");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    mkdirs(&t.dir.join("fx"));
    let raw = |pattern: &str, file: &Path| {
        t.ffmpeg()
            .args("-hide_banner -loglevel error -y -f lavfi -i")
            .arg(pattern)
            .args("-frames:v 24 -c:v rawvideo -pix_fmt yuv420p")
            .arg(file)
            .output();
    };
    raw("testsrc2=s=320x180:r=24", &first);
    raw("testsrc2=s=320x180:r=24,negate", &second);
    if size(&first) == 0 || size(&first) != size(&second) {
        t.fail("same size: the fixtures differ in size");
    }
    copy(&first, &input.join("p/test.mkv"));
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    write(&input.join("processed"), "");
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_file_exists(&output.join(".avet_test/delivered"));
    copy(&second, &input.join("p/test.mkv"));
    let _ = std::fs::remove_file(input.join("processed"));
    t.avet(&input, &output)
        .rust_log("debug")
        .run_timed(20, "no jobs");
    t.assert_log_contains("skip: output exists");
    t.assert_log_not_contains("already encoded");
    t.assert_same_bytes(&input.join("p/test.mkv"), &second);
    t.assert_file_not_exists(&input.join("processed/test.mkv"));
}

// an unreadable source with a finished output stays in input until it can be read, then it is archived
#[rstest]
fn unreadable_source(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    write(&input.join("processed"), "");
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_file_exists(&output.join(".avet_test/delivered"));
    let _ = std::fs::remove_file(input.join("processed"));
    chmod(&input.join("p/test.mkv"), 0o000);
    t.avet(&input, &output)
        .rust_log("debug")
        .run_timed(20, "no jobs");
    chmod(&input.join("p/test.mkv"), 0o644);
    t.assert_log_contains("skip: output exists");
    t.assert_log_not_contains("already encoded");
    t.assert_same_bytes(&input.join("p/test.mkv"), &t.fixture("sdr_simple.mkv"));
    t.assert_file_not_exists(&input.join("processed/test.mkv"));
    t.assert_file_exists(&output.join(".avet_test/delivered"));
    t.avet(&input, &output).run_timed(30, "already encoded");
    t.assert_file_exists(&input.join("processed/test.mkv"));
    t.assert_file_not_exists(&input.join("p/test.mkv"));
    t.assert_dir_not_exists(&output.join(".avet_test"));
}

// links at the work files are gone when the job starts, and their target stays as it was
#[rstest]
fn work_file_links(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output.join(".avet_test/chunks"));
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    write(&output.join("library.mkv"), "only copy\n");
    for name in ["tracks.mkv", "video.ivf", "source.mkv", "chunks/00001.ivf"] {
        symlink("/output/library.mkv", &output.join(".avet_test").join(name));
    }
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 180);
    if text(&output.join("library.mkv")) != "only copy" {
        t.fail("work file links: a target was written through");
    }
    t.assert_log_contains("was a symbolic link");
    t.assert_video_frames(&output.join("test.mkv"), 240);
}

// an output that appears during the mux stays, and its source is not archived
#[rstest]
fn output_during_mux(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    let wrap = t.dir.join("wrap");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    mkdirs(&wrap);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    write(
        &wrap.join("mkvmerge"),
        r#"#!/bin/sh
case " $* " in *muxed.mkv*)
    [ -e /wrap/fired ] || { : > /wrap/fired; printf 'someone else\n' > /output/test.mkv; } ;;
esac
exec "$(PATH=/usr/local/bin:/usr/bin:/bin command -v mkvmerge)" "$@"
"#,
    );
    chmod(&wrap.join("mkvmerge"), 0o755);
    let avet = t
        .avet(&input, &output)
        .docker_arg("-v")
        .docker_arg(format!("{}:/wrap:z", wrap.display()))
        .docker_args("--entrypoint sh")
        .arg("-c")
        .arg("cp /usr/local/bin/avet /wrap/avet && exec /wrap/avet")
        .start(999999);
    if !avet.wait_for_log("[test] job failed", 45) {
        t.fail("output during mux: the job did not fail");
    }
    avet.kill();
    t.assert_file_exists(&wrap.join("fired"));
    t.assert_log_contains("output already exists");
    if text(&output.join("test.mkv")) != "someone else" {
        t.fail("output during mux: the file already there was replaced");
    }
    t.assert_same_bytes(&input.join("p/test.mkv"), &t.fixture("sdr_simple.mkv"));
    t.assert_file_not_exists(&input.join("processed/test.mkv"));
    t.assert_file_not_exists(&output.join(".avet_test/delivered"));
    t.assert_file_exists(&output.join(".avet_test/.failed"));
}

// a symlink at the archive's scratch name is replaced, not written through
#[rstest]
fn part_link(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    let processed = t.dir.join("processed");
    mkdirs(&input.join("p"));
    mkdirs(&input.join("processed"));
    mkdirs(&output);
    mkdirs(&processed);
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    write(&output.join("other.mkv"), "finished encode\n");
    symlink("/output/other.mkv", &processed.join("test.mkv.part"));
    t.avet(&input, &output)
        .processed(&processed)
        .must_run(&output.join("test.mkv"), 120);
    if text(&output.join("other.mkv")) != "finished encode" {
        t.fail("part link: the link's target was overwritten");
    }
    t.assert_same_bytes(&processed.join("test.mkv"), &t.fixture("sdr_simple.mkv"));
    if taken(&processed.join("test.mkv.part")) {
        t.fail("part link: the scratch name was left behind");
    }
}

// a temp dir that is a symlink is replaced, and the end of the job leaves its target alone
#[rstest]
fn temp_link(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output.join("Finished/Season 1"));
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    write(&output.join("Finished/movie.mkv"), "kept\n");
    write(&output.join("Finished/Season 1/episode.mkv"), "kept\n");
    symlink("/output/Finished", &output.join(".avet_test"));
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    t.assert_log_contains("was a symbolic link");
    let kept = format!(
        "{}{}",
        read(&output.join("Finished/movie.mkv")),
        read(&output.join("Finished/Season 1/episode.mkv"))
    );
    if kept.trim_end_matches('\n') != "kept\nkept" {
        t.fail("temp link: the link's target was emptied");
    }
    if entries(&output.join("Finished")).len() != 2 {
        t.fail("temp link: avet wrote into the link's target");
    }
    if taken(&output.join(".avet_test")) {
        t.fail("temp link: the temp dir was left behind");
    }
}

// a failure marker lands in a real temp dir, not in the target of a link
#[rstest]
fn failed_link(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output.join("Finished"));
    copy(&t.fixture("audio_only.mkv"), &input.join("p/test.mkv"));
    write(&input.join("p/encode.toml"), "encoder = \"svt-av1\"\n");
    write(&output.join("Finished/movie.mkv"), "kept\n");
    symlink("/output/Finished", &output.join(".avet_test"));
    t.avet(&input, &output).run_timed(60, "job failed");
    if output.join(".avet_test").is_symlink() {
        t.fail("failed link: the link is still there");
    }
    t.assert_file_exists(&output.join(".avet_test/.failed"));
    t.assert_file_not_exists(&output.join("Finished/.failed"));
    if entries(&output.join("Finished")) != ["movie.mkv"] {
        t.fail("failed link: avet wrote into the link's target");
    }
}

// a symlink at a state file's scratch name is replaced, not written through
#[rstest]
fn state_link(t: T) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output.join(".avet_test"));
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(&input.join("p/encode.toml"), "[avet]\nvideo = \"copy\"\n");
    write(&input.join("precious.txt"), "only copy\n");
    symlink(
        "/input/precious.txt",
        &output.join(".avet_test/source.path.tmp"),
    );
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    if text(&input.join("precious.txt")) != "only copy" {
        t.fail("state link: the link's target was overwritten");
    }
}

// a name left at the mux path, by a stopped publish or as a link, does not get written through
#[rstest]
#[case::hard("hard")]
#[case::symbolic("symbolic")]
fn mux_path_link(t: T, #[case] how: &str) {
    let input = t.dir.join("in");
    let output = t.dir.join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output.join(".avet_test"));
    copy(&t.fixture("sdr_simple.mkv"), &input.join("p/test.mkv"));
    write(
        &input.join("p/encode.toml"),
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    write(&output.join("library.mkv"), "only copy");
    if how == "hard" {
        std::fs::hard_link(
            output.join("library.mkv"),
            output.join(".avet_test/muxed.mkv"),
        )
        .expect("hard link at the mux path");
    } else {
        symlink("/output/library.mkv", &output.join(".avet_test/muxed.mkv"));
    }
    t.avet(&input, &output)
        .must_run(&output.join("test.mkv"), 120);
    if text(&output.join("library.mkv")) != "only copy" {
        t.fail(format!(
            "{how} link at the mux path: its target was overwritten"
        ));
    }
    if output.join("test.mkv").is_symlink() {
        t.fail(format!("{how} link at the mux path: the output is a link"));
    }
}
