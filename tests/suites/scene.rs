//! Tests for scene.rs: chunk splitting, speed, downscale, scenes.json reuse.

use std::path::Path;

use avet_tests::number;
use avet_tests::{Job, T, copy, read, write};
use regex::Regex;
use rstest::rstest;

use crate::t;

fn setup(t: &T, fixture: &str, name: &str, profile: &str) -> Job {
    let job = t.job();
    copy(&t.fixture(fixture), &job.input.join("p").join(name));
    job.write_profile(profile);
    job
}

fn chunk_count(job: &Job) -> usize {
    read(&job.state("scenes.json"))
        .lines()
        .filter(|line| line.contains("\"index\""))
        .count()
}

fn start_frames(scenes: &Path) -> Vec<String> {
    let start = Regex::new(r#".*"start_frame": *([0-9]*).*"#).unwrap();
    read(scenes)
        .lines()
        .filter_map(|line| start.captures(line))
        .map(|found| found[1].to_string())
        .collect()
}

fn spaced(values: &[String]) -> String {
    values.iter().map(|value| format!("{value} ")).collect()
}

// extra_split_sec=5 on 60s source: produces more chunks than default
#[rstest]
fn extra_split(t: T) {
    let job = setup(
        &t,
        "sdr_long.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n[scene_detection]\nextra_split_sec = 5\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    let chunk_count = chunk_count(&job);
    if chunk_count <= 6 {
        t.fail(format!(
            "extra_split: expected >6 chunks, got {chunk_count}"
        ));
    }
}

// speed=fast: still detects and covers the whole source
#[rstest]
fn fast_speed(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n[scene_detection]\nspeed = \"fast\"\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_file_nonempty(&job.result());
    t.assert_video_height(&job.result(), 360);
    t.assert_scenes_cover(&job.state("scenes.json"));
    t.assert_video_frames(&job.result(), 240);
}

// downscale_height: affects detection only, output resolution unchanged
// Detection runs on a 180p copy; the chunk boundaries still have to be frame numbers
// in the source, so the scene list must cover the source's own frame count.
#[rstest]
fn downscale(t: T) {
    let job = setup(
        &t,
        "sdr_720p.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n[scene_detection]\ndownscale_height = 180\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("scene detection on 320x180");
    t.assert_video_height(&job.result(), 720);
    t.assert_scenes_cover(&job.state("scenes.json"));
    t.assert_video_frames(&job.result(), 240);
}

// the image's software Vulkan device decodes no video, so scene detection falls back to the CPU
#[rstest]
fn gpu_fallback(t: T) {
    let job = setup(
        &t,
        "gop_vp9.webm",
        "test.webm",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nkeep_temp = true\n",
    );
    t.avet(&job.input, &job.output)
        .software_gpu()
        .must_run(&job.result(), 120);
    t.assert_log_contains("scene detection decodes on llvmpipe");
    t.assert_log_contains("could not decode the source, scene detection decodes on the CPU");
    t.assert_scenes_cover(&job.state("scenes.json"));
    t.assert_video_frames(&job.result(), 240);
}

// pre-created scenes.json is reused, detection skipped
#[rstest]
fn scenes_reuse(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n",
    );
    write(
        &job.state("scenes.json"),
        "[{\"index\":0,\"start_frame\":0,\"end_frame\":239}]\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("reusing scenes.json");
    t.assert_log_not_contains("scene detection");
}

// a scene list short of the source is extended, a longer one clamped
#[rstest]
fn short_list(t: T) {
    // pattern.mkv, not a flat color: the 40 frames the extension adds have to be the real
    // tail, and every frame of a constant fixture matches every other.
    let job = setup(
        &t,
        "pattern.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf = 40\n",
    );
    write(
        &job.state("scenes.json"),
        "[{\"index\":0,\"start_frame\":0,\"end_frame\":199}]\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_contains("extending the last chunk");
    t.assert_video_frames(&job.result(), 240);
    t.assert_frames_match(&job.result(), &t.fixture("pattern.mkv"));
}

#[rstest]
fn long_list(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    write(
        &job.state("scenes.json"),
        "[{\"index\":0,\"start_frame\":0,\"end_frame\":299}]\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 120);
    t.assert_log_contains("clamping scene");
    t.assert_video_frames(&job.result(), 240);
}

// a gap in the scene list is refused, not encoded around
// The frame count the output is checked against is summed from this same list.
#[rstest]
fn gap(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    write(
        &job.state("scenes.json"),
        "[{\"index\":0,\"start_frame\":0,\"end_frame\":99},{\"index\":1,\"start_frame\":120,\"end_frame\":239}]\n",
    );
    t.avet(&job.input, &job.output).run_timed(90, "job failed");
    t.assert_file_not_exists(&job.result());
    t.assert_log_contains("gap or an overlap");
    t.assert_file_exists(&job.state(".failed"));
}

// an empty scenes.json is a leftover, not an empty scene list
// Parsing it fails on every retry, and the fingerprint still matches, so nothing clears it.
#[rstest]
fn empty_scenes(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n",
    );
    write(&job.state("scenes.json"), "");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("scene detection");
    t.assert_video_frames(&job.result(), 240);
}

// min_scene_len reaches the detector: no chunk shorter than it, and cuts still made
// pattern.mkv flashes white every 48 frames; 60 frames apart, every other flash is a cut.
#[rstest]
fn min_scene_len(t: T) {
    let job = setup(
        &t,
        "pattern.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n[scene_detection]\nmin_scene_len   = 60\nextra_split     = 0\nextra_split_sec = 0\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    let chunks = t.log_capture(r"\] ([0-9]*) chunks$");
    if chunks.parse::<u64>().unwrap_or(0) < 2 {
        t.fail(format!(
            "min_scene_len: expected cuts, got '{chunks}' chunk(s)"
        ));
    }
    t.assert_scenes_cover(&job.state("scenes.json"));
    t.assert_min_chunk_frames(&job.state("scenes.json"), 60);
    t.assert_video_frames(&job.result(), 240);
    t.assert_keyframes_at_chunks(&job.result(), &job.state("scenes.json"));
}

// a stream copy cut mid-GOP: the frames before the first picture stay out without a warning, every chunk starts on its scene change
#[rstest]
fn cut_mid_gop(t: T) {
    let full = t.dir.join("full.mkv");
    let cut = t.dir.join("cut.mkv");
    t.ff()
        .args("-f lavfi -i smptebars=size=320x180:rate=25")
        .args("-f lavfi -i rgbtestsrc=size=320x180:rate=25")
        .args("-f lavfi -i testsrc2=size=320x180:rate=25")
        .args("-f lavfi -i yuvtestsrc=size=320x180:rate=25")
        .args("-filter_complex [0]trim=end_frame=75[a];[1]trim=end_frame=75[b];[2]trim=end_frame=75[c];[3]trim=end_frame=75[d];[a][b][c][d]concat=n=4,format=yuv420p")
        .args("-c:v libx264 -preset veryfast -g 50 -bf 3 -sc_threshold 0")
        .arg(&full)
        .output();
    t.ff()
        .arg("-i")
        .arg(&full)
        .args("-ss 3.2 -c copy -copyinkf")
        .arg(&cut)
        .output();
    let job = t.job();
    copy(&cut, &job.source("test.mkv"));
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nkeep_temp = true\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 120);
    t.assert_log_contains("do not decode on their own");
    t.assert_log_not_contains("WARN [test] ffmpeg scene detection");
    let lead = start_frames(&job.state("scenes.json"))
        .first()
        .cloned()
        .unwrap_or_default();
    let lead_frames = lead.parse::<i64>().unwrap_or(0);
    if lead_frames <= 0 {
        t.fail(format!(
            "cut mid-GOP: the first chunk starts at '{lead}', not after the leading frames"
        ));
    }
    let frame_field = Regex::new(r#""(start|end)_frame""#).unwrap();
    let digits = Regex::new("[0-9]+").unwrap();
    let rebased: String = read(&job.state("scenes.json"))
        .lines()
        .map(|line| {
            if !frame_field.is_match(line) {
                return format!("{line}\n");
            }
            let frame = number(line.split_whitespace().nth(1).unwrap_or_default()) as i64;
            format!(
                "{}\n",
                digits.replace(line, (frame - lead_frames).to_string())
            )
        })
        .collect();
    let rebased_scenes = t.dir.join("rebased.json");
    write(&rebased_scenes, rebased);
    t.assert_scenes_cover(&rebased_scenes);
    let shown = t
        .ffprobe()
        .args("-v error -select_streams v:0 -count_frames -show_entries stream=nb_read_frames -of default=nw=1:nk=1")
        .arg(&cut)
        .stdout()
        .lines()
        .next()
        .unwrap_or_default()
        .replace(',', "");
    t.assert_video_frames(
        &job.result(),
        shown
            .parse()
            .expect("cut mid-GOP: the cut has no frame count"),
    );
    let pts_time = Regex::new(r".*pts_time:([0-9]*).*").unwrap();
    let shown_changes: Vec<String> = t
        .ffmpeg()
        .args("-hide_banner -i")
        .arg(job.result())
        .arg("-vf")
        .arg(r"setpts=N/TB,select=gt(scene\,0.3),showinfo")
        .args("-f null -")
        .both()
        .lines()
        .filter_map(|line| pts_time.captures(line))
        .map(|found| found[1].to_string())
        .collect();
    let changes = spaced(&shown_changes);
    let starts = spaced(&start_frames(&rebased_scenes));
    if changes.is_empty() || format!("0 {changes}") != starts {
        t.fail(format!(
            "cut mid-GOP: scene changes at frames '{changes}', chunks start at '{starts}'"
        ));
    }
}

// AV1 film grain strong enough to hide the cut between two flat grays: the scene detection decodes without it
#[rstest]
fn cut_under_film_grain(t: T) {
    let job = t.job();
    let table = t.dir.join("grain.tbl");
    let ivf = t.dir.join("grain.ivf");
    write(
        &table,
        "filmgrn1\nE 0 999999999999 1 1000 1\n\tp 0 6 0 8 0 1 128 192 256 128 192 256\n\tsY 2 0 255 255 255\n\tsCb 0\n\tsCr 0\n\tcY\n\tcCb 0\n\tcCr 0\n",
    );
    t.tool("sh")
        .arg("-c")
        .arg(format!(
            "ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i color=c=0x646464:size=320x180:rate=24:d=2 -f lavfi -i color=c=0x747474:size=320x180:rate=24:d=2 -filter_complex [0][1]concat=n=2,format=yuv420p -f yuv4mpegpipe - | SvtAv1EncApp --input - --preset 8 --crf 10 --fgs-table {} -b {}",
            table.display(),
            ivf.display()
        ))
        .output();
    t.ff()
        .arg("-i")
        .arg(&ivf)
        .args("-c copy")
        .arg(job.source("test.mkv"))
        .output();
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nkeep_temp = true\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("film grain: the source's own is carried over");
    let starts = spaced(&start_frames(&job.state("scenes.json")));
    if starts != "0 48 " {
        t.fail(format!(
            "film grain: chunks start at '{starts}', the cut is at frame 48"
        ));
    }
}

// extra_split_sec = 0 disables the extra splitting
#[rstest]
fn no_extra_split(t: T) {
    let job = setup(
        &t,
        "sdr_long.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n[scene_detection]\nextra_split_sec = 0\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    let chunk_count = chunk_count(&job);
    if !(1..=3).contains(&chunk_count) {
        t.fail(format!(
            "extra_split_sec=0: expected 1 to 3 chunks, got {chunk_count}"
        ));
    }
    t.assert_scenes_cover(&job.state("scenes.json"));
    t.assert_video_frames(&job.result(), 1440);
}

// extra_split in frames overrides extra_split_sec when set
#[rstest]
fn extra_split_frames(t: T) {
    let job = setup(
        &t,
        "sdr_long.mkv",
        "test.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[avet]\nkeep_temp = true\n[scene_detection]\nextra_split     = 120\nextra_split_sec = 999\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    let chunk_count = chunk_count(&job);
    if chunk_count <= 6 {
        t.fail(format!(
            "extra_split frames: expected >6 chunks, got {chunk_count}"
        ));
    }
    // The remainder of a split scene used to land in the last part, over the limit.
    t.assert_max_chunk_frames(&job.state("scenes.json"), 120);
}
