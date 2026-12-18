//! Timestamps and sync: variable and fractional frame rates, stream offsets, start times.

use std::path::{Path, PathBuf};

use avet_tests::{Job, T, copy, number, read, write};
use regex::Regex;
use rstest::rstest;

use crate::t;

fn write_scenes(job: &Job, text: String) {
    write(&job.state("scenes.json"), text);
}

fn extension(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or_default()
}

fn stem(name: &str) -> &str {
    name.split('.').next().unwrap_or_default()
}

fn encode(t: &T, name: &str, fixture: &str) -> (Job, PathBuf) {
    let job = t.job_in(name);
    let source = t.fixture(fixture);
    copy(
        &source,
        &job.source(&format!("test.{}", extension(fixture))),
    );
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 8\ncrf    = 40\n[scene_detection]\nextra_split = 60\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    (job, source)
}

fn mode_profile(mode: &str) -> &'static str {
    match mode {
        "copy" => "[avet]\nvideo = \"copy\"\n",
        "encode" => "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
        _ => "",
    }
}

fn cat(parts: &[&Path], to: &Path) {
    let mut joined = Vec::new();
    for part in parts {
        joined.extend(
            std::fs::read(part).unwrap_or_else(|error| panic!("read {}: {error}", part.display())),
        );
    }
    write(to, joined);
}

fn last_frame_ms(t: &T, file: &Path) -> String {
    t.frame_times(file).last().map_or(String::new(), |ms| {
        format!("{ms:.3}")
            .split('.')
            .next()
            .unwrap_or_default()
            .to_string()
    })
}

fn within_50_ms(span: &str, want: &str) -> bool {
    let ms = |text: &str| text.parse::<i64>().unwrap_or(0);
    (-50..=50).contains(&(ms(span) - ms(want)))
}

// two TS parts whose timestamps overlap by two frames decode in file order
#[rstest]
fn overlapping_ts(t: T) {
    let source = t.fixture("ts_overlap.ts");
    let job = t.job();
    copy(&source, &job.source("test.ts"));
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 10\ncrf = 20\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 240);
    t.assert_log_contains("decoding it from the start");
    t.assert_frames_match_with(&job.result(), &source, "null", 20.0);
}

// target quality measures such a source against a reference, as FFVship seeks on its own
#[rstest]
fn overlapping_ts_target_quality(t: T) {
    let source = t.fixture("ts_overlap.ts");
    let job = t.job();
    copy(&source, &job.source("test.ts"));
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 10\ncrf = 15\n[target_quality]\njod = 8.0\nmin_crf = 10\nmax_crf = 20\nmax_probes = 2\nprobe_preset = 12\n",
    );
    t.avet(&job.input, &job.output)
        .software_gpu()
        .must_run(&job.result(), 600);
    t.assert_log_contains("decoding it from the start");
    t.assert_frames_match_with(&job.result(), &source, "null", 20.0);
}

// variable frame rate: every frame keeps its own timestamp
#[rstest]
fn vfr(t: T) {
    let (job, source) = encode(&t, "vfr", "pattern_vfr.mkv");
    t.assert_log_contains("variable frame rate");
    t.assert_frames_match(&job.result(), &source);
    t.assert_frame_times_match(&job.result(), &source);
}

// 23.976 fps without drift
#[rstest]
fn ntsc(t: T) {
    let (job, source) = encode(&t, "ntsc", "pattern_ntsc.mkv");
    t.assert_frames_match(&job.result(), &source);
    t.assert_frame_times_match(&job.result(), &source);
    t.assert_av_sync(&job.result(), &source, 0);
}

// soft telecine: the film frames at 23.976 fps, in even steps and in sync
#[rstest]
fn soft_telecine(t: T) {
    let (job, source) = encode(&t, "soft_telecine", "pattern_soft_telecine.mkv");
    t.assert_log_contains("soft telecine: the film frames are encoded at 23.976 fps");
    t.assert_frames_match(&job.result(), &source);
    t.assert_frame_times_match(&job.result(), &t.fixture("pattern_ntsc.mkv"));
    t.assert_stream_value(&job.result(), "v:0", "stream=r_frame_rate", "24000/1001");
    t.assert_av_sync(&job.result(), &t.fixture("pattern_ntsc.mkv"), 0);
}

// video that starts after the audio, and audio that starts after the video
#[rstest]
#[case::video_delay("video_delay")]
#[case::audio_delay("audio_delay")]
fn delay(t: T, #[case] name: &str) {
    let (job, source) = encode(&t, name, &format!("pattern_{name}.mkv"));
    t.assert_frames_match(&job.result(), &source);
    t.assert_av_sync(&job.result(), &source, 0);
    t.assert_av_sync(&job.result(), &source, 1);
    for spec in ["s:0", "s:1", "s:2"] {
        t.assert_stream_times_match(&job.result(), spec, &source, spec);
    }
    t.assert_chapters_match(&job.result(), &source);
}

// every stream five seconds into the file
#[rstest]
fn global_offset(t: T) {
    let (job, source) = encode(&t, "global_offset", "pattern_global_offset.mkv");
    t.assert_frames_match(&job.result(), &source);
    t.assert_av_sync(&job.result(), &source, 0);
    t.assert_av_sync(&job.result(), &source, 1);
    for spec in ["s:0", "s:1", "s:2"] {
        t.assert_stream_times_match(&job.result(), spec, &source, spec);
    }
    t.assert_chapters_match(&job.result(), &source);
    t.assert_stream_value(&job.result(), "v:0", "stream=start_time", "0.000000");
    t.assert_log_not_contains(" WARN ");
}

// the same with a subtitle only mkvmerge reads, video passed through and encoded
#[rstest]
#[case::copy("copy")]
#[case::encode("encode")]
fn offset(t: T, #[case] mode: &str) {
    let source = t.fixture("pattern_offset_vtt.mkv");
    let job = t.job();
    copy(&source, &job.source("test.mkv"));
    job.write_profile(mode_profile(mode));
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_av_sync(&job.result(), &source, 0);
    let track = Regex::new(r"^Track ID ([0-9]*): subtitles \(WebVTT\).*").unwrap();
    let vtt = t
        .mkvmerge()
        .arg("-i")
        .arg(job.result())
        .stdout()
        .lines()
        .filter_map(|line| track.captures(line))
        .map(|found| found[1].to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let extracted = t.dir.join("eng.vtt");
    if !vtt.is_empty() {
        t.tool("mkvextract")
            .arg(job.result())
            .arg("tracks")
            .arg(format!("{vtt}:{}", extracted.display()))
            .output();
    }
    let cue = Regex::new(r"(?m)^00:00:01.000 --> 00:00:02.500").unwrap();
    if !cue.is_match(&read(&extracted)) {
        t.fail(format!(
            "offset {mode}: the WebVTT cue is not 1 s after the first frame: {}",
            read(&extracted).trim_end_matches('\n')
        ));
    }
}

// MPEG-TS: a start time far from zero, audio 321 ms ahead of the video or 500 ms behind it
#[rstest]
#[case::pattern_offset("pattern_offset.m2ts")]
#[case::pattern_late_audio("pattern_late_audio.ts")]
fn ts(t: T, #[case] fixture: &str) {
    let (job, source) = encode(&t, &format!("ts_{}", stem(fixture)), fixture);
    t.assert_frames_match(&job.result(), &source);
    t.assert_av_sync(&job.result(), &source, 0);
    t.assert_audio_codec(&job.result(), 0, "aac");

    let job = t.job_in(&format!("ts_copy_{}", stem(fixture)));
    copy(
        &source,
        &job.source(&format!("test.{}", extension(fixture))),
    );
    job.write_profile("[avet]\nvideo = \"copy\"\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_av_sync(&job.result(), &source, 0);
}

// cut at an open-GOP key frame: the frames before the first picture shown are not encoded
#[rstest]
fn open_gop(t: T) {
    let job = t.job_in("200");
    let base = t.dir.join("200/base.mkv");
    t.ff()
        .args("-f lavfi -i")
        .arg(r"testsrc2=size=320x180:rate=24,drawbox=w=iw:h=ih:color=white:t=fill:enable=eq(mod(n\,48)\,12)")
        .args("-f lavfi -i")
        .arg(r"aevalsrc=0.5*sin(2*PI*1000*t)*lt(mod(t-0.5\,2)\,0.05)*gte(t\,0.5):c=stereo:s=48000:d=10")
        .args("-frames:v 240 -map 0:v -map 1:a -c:v libx265 -crf 8")
        .args("-x265-params log-level=error:keyint=12:min-keyint=12:bframes=4:open-gop=1:scenecut=0")
        .args("-c:a flac")
        .arg(&base)
        .output();
    t.ff()
        .args("-ss 2.2 -i")
        .arg(&base)
        .args("-t 6 -map 0:v:0 -map 0:a:0 -c copy")
        .arg(job.source("test.mkv"))
        .output();
    let open_gop = t.dir.join("200/source.mkv");
    copy(&job.source("test.mkv"), &open_gop);
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n[avet]\nkeep_temp = true\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_contains("do not decode on their own");
    let shown = t
        .ffprobe()
        .args("-v error -select_streams v:0 -count_frames -show_entries stream=nb_read_frames -of default=nw=1:nk=1")
        .arg(&open_gop)
        .stdout()
        .replace('\n', "");
    let all = t.packet_count(&open_gop);
    if !matches!((shown.parse::<i64>(), all.parse::<i64>()), (Ok(shown), Ok(all)) if shown < all) {
        t.fail("open GOP cut: the source has no leading frames");
    }
    let shown: i64 = shown.parse().unwrap_or(0);
    let all: i64 = all.parse().unwrap_or(0);
    t.assert_video_frames(&job.result(), shown as u64);
    t.assert_av_sync(&job.result(), &open_gop, 0);

    // a scene list from before leading frames were left out still resumes with them
    let job = t.job_in("201");
    copy(&open_gop, &job.source("test.mkv"));
    write_scenes(
        &job,
        format!(
            "[{{\"index\":0,\"start_frame\":0,\"end_frame\":{}}}]\n",
            all - 1
        ),
    );
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_log_contains("reusing scenes.json");
    t.assert_video_frames(&job.result(), all as u64);

    // a scene list that starts after the leading frames is picked up again
    let job = t.job_in("205");
    copy(&open_gop, &job.source("test.mkv"));
    write_scenes(
        &job,
        format!(
            "[{{\"index\":0,\"start_frame\":{},\"end_frame\":{}}}]\n",
            all - shown,
            all - 1
        ),
    );
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_log_contains("reusing scenes.json");
    t.assert_video_frames(&job.result(), shown as u64);
    t.assert_av_sync(&job.result(), &open_gop, 0);

    // a scene list that starts anywhere else is refused
    let job = t.job_in("206");
    copy(&open_gop, &job.source("test.mkv"));
    write_scenes(
        &job,
        format!(
            "[{{\"index\":0,\"start_frame\":{},\"end_frame\":{}}}]\n",
            all - shown + 1,
            all - 1
        ),
    );
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output).run_timed(90, "job failed");
    t.assert_file_not_exists(&job.result());
    t.assert_log_contains("gap or an overlap");
}

// a recording joined mid-GOP: the picture starts where its first decodable frame plays, not at the first packet
#[rstest]
fn mid_gop(t: T) {
    let job = t.job();
    let full = t.dir.join("full.ts");
    let source = t.dir.join("source.ts");
    t.ff()
        .args("-f lavfi -i")
        .arg(r"testsrc2=size=320x180:rate=24,drawbox=w=iw:h=ih:color=white:t=fill:enable=eq(mod(n\,96)\,12)")
        .args("-f lavfi -i")
        .arg(r"aevalsrc=0.5*sin(2*PI*1000*t)*lt(mod(t-0.5\,4)\,0.05)*gte(t\,0.5):c=stereo:s=48000:d=12")
        .args("-frames:v 288 -map 0:v -map 1:a -c:v libx264 -preset veryfast -crf 12 -g 48 -bf 3")
        .args("-sc_threshold 0 -c:a mp2 -f mpegts")
        .arg(&full)
        .output();
    let pos: usize = t
        .ffprobe()
        .args("-v error -select_streams v:0 -show_entries packet=pos -of csv=p=0")
        .arg(&full)
        .stdout()
        .lines()
        .nth(59)
        .unwrap_or_default()
        .replace(',', "")
        .parse()
        .expect("mid-GOP recording: no position of packet 60");
    let recording =
        std::fs::read(&full).unwrap_or_else(|error| panic!("read {}: {error}", full.display()));
    write(
        &job.source("test.ts"),
        recording.get(pos / 188 * 188..).unwrap_or_default(),
    );
    copy(&job.source("test.ts"), &source);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_contains("do not decode on their own");
    t.assert_av_sync(&job.result(), &source, 0);
}

// one repeated timestamp in a variable frame rate keeps every other frame's time
#[rstest]
fn repeated_timestamp(t: T) {
    let job = t.job();
    let cfr = t.dir.join("cfr.mkv");
    let timestamps = t.dir.join("tc.txt");
    let source = t.dir.join("source.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 240 -c:v libx264")
        .args("-preset ultrafast -qp 18 -pix_fmt yuv420p")
        .arg(&cfr)
        .output();
    let mut times = [0.0; 240];
    let mut time = 0.0;
    for (frame, slot) in times.iter_mut().enumerate() {
        *slot = time;
        time += if !(100..200).contains(&frame) {
            1000.0 / 24.0
        } else {
            100.0
        };
    }
    times[151] = times[150];
    let mut listing = "# timestamp format v2\n".to_string();
    for time in times {
        listing.push_str(&format!("{time:.3}\n"));
    }
    write(&timestamps, listing);
    t.mkvmerge()
        .args("-q -o")
        .arg(job.source("test.mkv"))
        .arg("--timestamps")
        .arg(format!("0:{}", timestamps.display()))
        .arg(&cfr)
        .output();
    copy(&job.source("test.mkv"), &source);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 40\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_log_contains("variable frame rate");
    t.assert_log_not_contains("not increasing");
    t.assert_video_frames(&job.result(), 240);
    t.assert_frame_times_match(&job.result(), &source);
}

// one dropped frame in 23.976 fps keeps the source's frame rate in the track header
#[rstest]
fn dropped_frame_rate(t: T) {
    let job = t.job();
    let source = t.dir.join("source.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24000/1001 -frames:v 240 -vf")
        .arg(r"select='not(eq(n\,230))'")
        .args("-fps_mode passthrough -c:v libx264 -preset ultrafast -qp 18 -pix_fmt yuv420p")
        .arg(job.source("test.mkv"))
        .output();
    copy(&job.source("test.mkv"), &source);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 40\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_log_contains("variable frame rate");
    t.assert_frame_times_match(&job.result(), &source);
    t.assert_stream_value(&job.result(), "v:0", "stream=r_frame_rate", "24000/1001");
}

// AVI with B-frames: the size limit reads the Matroska copy, whose packets all have times
#[rstest]
fn avi_size_limit(t: T) {
    let job = t.job();
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 48 -pix_fmt yuv420p -c:v mpeg4")
        .args("-q:v 24 -bf 2 -g 24")
        .arg(job.source("test.avi"))
        .output();
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 20\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 2\nmax_encoded_percent = 50\n",
    );
    t.avet(&job.input, &job.output)
        .software_gpu()
        .must_run(&job.result(), 600);
    t.assert_log_contains("working from a Matroska copy");
    t.assert_log_not_contains("size cap disabled");
}

// MP4 cut between key frames: the size limit leaves out the packets the edit list hides
#[rstest]
fn mp4_size_limit(t: T) {
    let job = t.job();
    let base = t.dir.join("base.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 120 -c:v libx264")
        .args("-preset veryfast -crf 42 -g 48 -bf 2 -pix_fmt yuv420p")
        .arg(&base)
        .output();
    t.ff()
        .args("-ss 1.2 -i")
        .arg(&base)
        .args("-t 3 -map 0:v:0 -c copy")
        .arg(job.source("test.mp4"))
        .output();
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 20\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 2\nmax_encoded_percent = 50\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .software_gpu()
        .must_run(&job.result(), 600);
    t.assert_log_not_contains("size cap disabled");
}

// MPEG-2 in TS cut with -ss -c copy keeps its length and stays with the sound
#[rstest]
fn cut_mpeg2(t: T) {
    let job = t.job_in("208");
    let base = t.dir.join("208/base.mkv");
    let cut_ts = t.dir.join("208/source.ts");
    t.ff()
        .arg("-i")
        .arg(t.fixture("long.mkv"))
        .args("-t 12 -map 0:v -map 0:a -c:v mpeg2video -q:v 3 -g 12 -bf 2 -flags -cgop -c:a mp2")
        .args("-b:a 192k")
        .arg(&base)
        .output();
    t.ff()
        .args("-ss 2.2 -i")
        .arg(&base)
        .args("-t 7 -map 0:v:0 -map 0:a:0 -c copy")
        .arg(job.source("test.ts"))
        .output();
    copy(&job.source("test.ts"), &cut_ts);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_contains("do not fit the packets");
    let span = last_frame_ms(&t, &job.result());
    let want = last_frame_ms(&t, &cut_ts);
    if !within_50_ms(&span, &want) {
        t.fail(format!(
            "cut TS: the video runs {span} ms, the source {want}"
        ));
    }
    t.assert_av_sync(&job.result(), &cut_ts, 0);

    // MPEG-2 in Matroska cut the same way: leading frames with the first picture's time stay out
    let job = t.job_in("209");
    let cut_mkv = t.dir.join("209/source.mkv");
    t.ff()
        .args("-ss 2.2 -i")
        .arg(&base)
        .args("-t 7 -map 0:v:0 -map 0:a:0 -c copy")
        .arg(job.source("test.mkv"))
        .output();
    let shown = t
        .ffprobe()
        .args("-v error -select_streams v:0 -count_frames -show_entries stream=nb_read_frames -of csv=p=0")
        .arg(job.source("test.mkv"))
        .stdout()
        .replace(',', "");
    copy(&job.source("test.mkv"), &cut_mkv);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_contains("do not decode on their own");
    t.assert_video_frames(&job.result(), shown.parse().unwrap_or(0));
    t.assert_av_sync(&job.result(), &cut_mkv, 0);

    // a cut TS with a gap in its timestamps keeps its length
    let job = t.job_in("210");
    let first = t.dir.join("210/a.ts");
    let second = t.dir.join("210/b.ts");
    let gap_ts = t.dir.join("210/source.ts");
    t.ff()
        .args("-ss 2.2 -i")
        .arg(&base)
        .args("-t 3 -map 0:v:0 -map 0:a:0 -c copy")
        .arg(&first)
        .output();
    t.ff()
        .args("-ss 6 -i")
        .arg(&base)
        .args("-t 3 -map 0:v:0 -map 0:a:0 -c copy -output_ts_offset 5")
        .arg(&second)
        .output();
    cat(&[&first, &second], &job.source("test.ts"));
    copy(&job.source("test.ts"), &gap_ts);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_contains("do not fit the packets");
    let span = last_frame_ms(&t, &job.result());
    let want = last_frame_ms(&t, &gap_ts);
    if !within_50_ms(&span, &want) {
        t.fail(format!(
            "cut TS with a gap: the video runs {span} ms, the source {want}"
        ));
    }

    // a job begun on the source's frame numbers does not resume on the Matroska copy's
    let job = t.job_in("212");
    copy(&cut_ts, &job.source("test.ts"));
    write_scenes(
        &job,
        format!(
            "[{{\"index\":0,\"start_frame\":0,\"end_frame\":{}}}]\n",
            t.packet_count(&cut_ts).parse::<i64>().unwrap_or(0) - 1
        ),
    );
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_contains("do not fit the packets");
    t.assert_log_not_contains("reusing scenes.json");
    t.assert_av_sync(&job.result(), &cut_ts, 0);
}

// a cut TS with B-frames in a small part of it keeps its length
#[rstest]
fn cut_ts_few_b_frames(t: T) {
    let job = t.job();
    let first = t.dir.join("a.m2v");
    let second = t.dir.join("b.m2v");
    let all = t.dir.join("all.m2v");
    let base = t.dir.join("base.mkv");
    let source = t.dir.join("source.ts");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 96 -c:v mpeg2video -q:v 3")
        .args("-g 12 -bf 2 -flags -cgop -f mpeg2video")
        .arg(&first)
        .output();
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24,trim=start_frame=96,setpts=PTS-STARTPTS")
        .args("-frames:v 500 -c:v mpeg2video -q:v 3 -g 12 -bf 0 -f mpeg2video")
        .arg(&second)
        .output();
    cat(&[&first, &second], &all);
    t.ff()
        .args("-fflags +genpts -framerate 24 -f mpegvideo -i")
        .arg(&all)
        .args("-c copy")
        .arg(&base)
        .output();
    t.ff()
        .args("-ss 2.2 -i")
        .arg(&base)
        .args("-t 20 -map 0:v:0 -c copy")
        .arg(job.source("test.ts"))
        .output();
    copy(&job.source("test.ts"), &source);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 35\n");
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 180);
    t.assert_log_contains("do not fit the packets");
    let span = last_frame_ms(&t, &job.result());
    let want = last_frame_ms(&t, &source);
    if !within_50_ms(&span, &want) {
        t.fail(format!(
            "cut TS with few B-frames: the video runs {span} ms, the source {want}"
        ));
    }
}

// MP4 whose streams all start late: the chapters move with the picture
#[rstest]
#[case::copy("copy")]
#[case::encode("encode")]
fn late_mp4(t: T, #[case] mode: &str) {
    let source = t.fixture("late_start.mp4");
    let job = t.job();
    copy(&source, &job.source("test.mp4"));
    job.write_profile(mode_profile(mode));
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    let second = t
        .chapter_list(&job.result())
        .get(1)
        .map(|chapter| chapter.0);
    if !(1.998..=2.002).contains(&second.unwrap_or(99.0)) {
        t.fail(format!(
            "late MP4 {mode}: the second chapter starts {} s after the picture",
            second.map_or(String::new(), |start| format!("{start:.3}"))
        ));
    }
}

// two recordings joined with cat, the second restarting its timestamps
#[rstest]
fn joined_ts(t: T) {
    const X: &str = "-c:v libx264 -preset veryfast -qp 16 -pix_fmt yuv420p -g 48 -bf 2 -muxdelay 0";
    let job = t.job();
    let first = t.dir.join("a.ts");
    let second = t.dir.join("b.ts");
    let source = t.dir.join("source.ts");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 240")
        .args(X)
        .arg(&first)
        .output();
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24,hue=h=120 -frames:v 240")
        .args(X)
        .arg(&second)
        .output();
    cat(&[&first, &second], &job.source("test.ts"));
    copy(&job.source("test.ts"), &source);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 30\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 240);
    t.assert_log_contains("do not fit the packets");
    t.assert_frames_match_with(&job.result(), &source, "null", 20.0);
}

// Xvid with packed B-frames; the image's ffmpeg has no libxvid, so the clip is an asset:
// -f lavfi -i testsrc=size=128x72:rate=24 -frames:v 72 -c:v libxvid -q:v 12 -g 24 -bf 1
#[rstest]
fn packed_xvid(t: T) {
    let job = t.job();
    let source = t.dir.join("source.avi");
    copy(&t.asset("xvid_packed.avi"), &job.source("test.avi"));
    copy(&job.source("test.avi"), &source);
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 10\ncrf = 20\n[scene_detection]\nextra_split = 25\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("decoding it from the start");
    t.assert_frames_match_with(&job.result(), &source, "null", 24.0);
}

// a TS that opens on leading B-frames is not decoded linearly, which would shift its pictures
#[rstest]
fn leading_b_frames(t: T) {
    let job = t.job();
    let open = t.dir.join("open.ts");
    let first = t.dir.join("a.ts");
    let second = t.dir.join("b.ts");
    let source = t.dir.join("source.ts");
    let shown = t.dir.join("shown.mkv");
    let start = t.dir.join("start.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 300 -c:v libx264")
        .args("-preset veryfast -qp 14 -pix_fmt yuv420p")
        .args("-x264-params open-gop=1:keyint=48:min-keyint=48:scenecut=0:bframes=3:b-pyramid=0")
        .args("-f mpegts -muxdelay 0")
        .arg(&open)
        .output();
    t.ff()
        .args("-ss 2.2 -i")
        .arg(&open)
        .args("-c copy -muxdelay 0 -f mpegts")
        .arg(&first)
        .output();
    let last = t
        .ffprobe()
        .args("-v error -select_streams v:0 -show_entries packet=pts_time -of default=nw=1:nk=1")
        .arg(&first)
        .stdout()
        .lines()
        .map(number)
        .max_by(f64::total_cmp)
        .unwrap_or(0.0);
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24,hue=h=90 -frames:v 120 -c:v libx264")
        .args("-preset veryfast -qp 14 -pix_fmt yuv420p -g 48 -bf 2 -sc_threshold 0 -muxdelay 0")
        .args("-output_ts_offset")
        .arg(format!("{:.4}", last + 0.0005))
        .arg(&second)
        .output();
    cat(&[&first, &second], &job.source("test.ts"));
    copy(&job.source("test.ts"), &source);
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 10\ncrf = 12\n[scene_detection]\nextra_split = 48\n",
    );
    t.avet(&job.input, &job.output)
        .scene_repair()
        .must_run(&job.result(), 240);
    t.assert_log_not_contains("decoding it from the start");
    t.ff()
        .arg("-i")
        .arg(&source)
        .args("-map 0:v:0 -fps_mode passthrough -frames:v 200 -c:v ffv1")
        .arg(&shown)
        .output();
    t.ff()
        .arg("-i")
        .arg(job.result())
        .args("-map 0:v:0 -frames:v 200 -c copy")
        .arg(&start)
        .output();
    t.assert_frames_match_with(&start, &shown, "null", 30.0);
}
