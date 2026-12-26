//! Timestamps and sync: variable and fractional frame rates, stream offsets, start times.

use std::path::{Path, PathBuf};

use avet_tests::{Job, T, copy, read, write};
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

// cut at a key frame whose leading frames decode on their own
#[rstest]
#[case::mkv("mkv", "-map 0")]
#[case::ts("ts", "-map 0")]
#[case::ts_late_sound("ts", "-map 0:v -map 1:a")]
#[case::mkvmerge("mkv", "")]
fn decodable_leading_frames(t: T, #[case] container: &str, #[case] tracks: &str) {
    let by_mkvmerge = tracks.is_empty();
    let job = t.job();
    let base = t.dir.join("base.mkv");
    t.ff()
        .args("-f lavfi -i")
        .arg(r"testsrc2=size=320x180:rate=24,drawbox=w=iw:h=ih:color=white:t=fill:enable=eq(mod(n\,48)\,12)")
        .args("-f lavfi -i")
        .arg(r"aevalsrc=0.5*sin(2*PI*1000*t)*lt(mod(t-0.5\,2)\,0.05)*gte(t\,0.5):c=stereo:s=48000:d=10")
        .args("-frames:v 240 -c:v libx265 -crf 8 -x265-params")
        .arg("log-level=error:keyint=24:min-keyint=24:bframes=4:open-gop=0:radl=3:scenecut=0")
        .args("-c:a ac3")
        .arg(&base)
        .output();
    let source = t.dir.join(format!("source.{container}"));
    if by_mkvmerge {
        let (cues, chapters) = (t.dir.join("cues.srt"), t.dir.join("chapters.txt"));
        let webvtt = t.dir.join("cues.vtt");
        write(&webvtt, "WEBVTT\n\n00:00:05.000 --> 00:00:06.000\nHello\n");
        write(
            &cues,
            "1\n00:00:05,000 --> 00:00:06,000\nHello\n\n2\n00:00:07,000 --> 00:00:08,000\nBye\n",
        );
        write(
            &chapters,
            "CHAPTER01=00:00:03.500\nCHAPTER01NAME=One\nCHAPTER02=00:00:06.000\nCHAPTER02NAME=Two\n",
        );
        t.mkvmerge()
            .arg("-o")
            .arg(&source)
            .args("--split parts:00:00:03.500-00:00:10 --chapters")
            .arg(&chapters)
            .arg(&base)
            .arg(&cues)
            .arg(&webvtt)
            .stdout();
    } else {
        t.ff()
            .args("-ss 3.3 -i")
            .arg(&base)
            .args("-ss 4.4 -itsoffset 1.1 -i")
            .arg(&base)
            .args(tracks)
            .args("-c copy")
            .arg(&source)
            .output();
    }
    copy(&source, &job.source(&format!("test.{container}")));
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 20\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_log_not_contains("do not decode on their own");
    t.assert_frames_match(&job.result(), &source);
    t.assert_av_sync(&job.result(), &source, 0);
    if by_mkvmerge {
        t.assert_subtitle_events_match(&job.result(), "s:0", &source, "s:0");
        for entries in [
            "-show_entries chapter=start_time",
            "-select_streams s:1 -show_entries packet=pts_time",
        ] {
            let times = |file: &Path| {
                t.ffprobe()
                    .args("-v error -of csv=p=0")
                    .args(entries)
                    .arg(file)
                    .stdout()
            };
            let (got, expected) = (times(&job.result()), times(&source));
            if got != expected || expected.is_empty() {
                t.fail(format!("{entries}: expected {expected}, got {got}"));
            }
        }
    }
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
#[case::mkv("mkv")]
#[case::mp4("mp4")]
fn dropped_frame_rate(t: T, #[case] container: &str) {
    let job = t.job();
    let name = format!("test.{container}");
    let source = t.dir.join(format!("source.{container}"));
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24000/1001 -frames:v 240 -vf")
        .arg(r"select='not(eq(n\,230))'")
        .args("-fps_mode passthrough -c:v libx264 -preset ultrafast -qp 18 -pix_fmt yuv420p")
        .arg(job.source(&name))
        .output();
    copy(&job.source(&name), &source);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 40\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_log_contains("variable frame rate");
    t.assert_frame_times_match(&job.result(), &source);
    t.assert_stream_value(&job.result(), "v:0", "stream=r_frame_rate", "24000/1001");
}

// dropped frames copied into AVI: the file states 1000 fps, its frames play at 25
#[rstest]
fn avi_dropped_frames(t: T) {
    let job = t.job();
    let base = t.dir.join("base.mkv");
    let dropped = t.dir.join("dropped.mkv");
    let source = t.dir.join("source.avi");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=25 -frames:v 240 -pix_fmt yuv420p")
        .args("-c:v mpeg4 -q:v 3 -g 12 -bf 0")
        .arg(&base)
        .output();
    t.ff()
        .arg("-i")
        .arg(&base)
        .args("-c copy -bsf:v")
        .arg(r"noise=drop=between(n\,105\,107)")
        .arg(&dropped)
        .output();
    t.ff()
        .arg("-i")
        .arg(&dropped)
        .args("-c copy")
        .arg(job.source("test.avi"))
        .output();
    copy(&job.source("test.avi"), &source);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 40\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_log_contains("variable frame rate");
    t.assert_frame_times_match(&job.result(), &source);
    t.assert_stream_value(&job.result(), "v:0", "stream=r_frame_rate", "25/1");
}

// just below 25 fps, with one tick per frame as its time base
#[rstest]
fn avi_rate_near_a_common_one(t: T) {
    let job = t.job();
    let source = t.dir.join("source.avi");
    t.ff()
        .args("-f lavfi -i testsrc2=size=128x96:rate=2499/100 -frames:v 4000 -pix_fmt yuv420p")
        .args("-c:v mpeg4 -q:v 5 -bf 0")
        .arg(job.source("test.avi"))
        .output();
    copy(&job.source("test.avi"), &source);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 55\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_frame_times_match(&job.result(), &source);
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

// MPEG-TS: a gap in the picture that B-frames are decoded across is not taken for joined clips
#[rstest]
fn ts_gap(t: T) {
    let source = t.dir.join("gap.ts");
    t.ff()
        .arg("-i")
        .arg(t.fixture("pattern.mkv"))
        .args("-vf select=lt(n\\,101)+gt(n\\,160) -fps_mode vfr -map 0:v -map 0:a:0 -c:v libx264")
        .args("-preset ultrafast -bf 2 -b_strategy 0 -sc_threshold 0 -c:a ac3")
        .arg(&source)
        .output();
    for mode in ["copy", "encode"] {
        let job = t.job_in(mode);
        copy(&source, &job.source("test.ts"));
        job.write_profile(mode_profile(mode));
        t.avet(&job.input, &job.output).must_run(&job.result(), 120);
        t.assert_frame_times_match(&job.result(), &source);
        t.assert_stream_times_match(&job.result(), "a:0", &source, "a:0");
    }
}

// clips joined byte by byte are refused, and encoded once ffmpeg has made one timeline of them
#[rstest]
fn joined_clips(t: T) {
    let whole = t.fixture("gop_h264.ts");
    let joined = t.dir.join("joined.ts");
    cat(&[&whole, &whole], &joined);

    for mode in ["copy", "encode"] {
        let job = t.job_in(mode);
        copy(&joined, &job.source("test.ts"));
        job.write_profile(mode_profile(mode));
        t.avet(&job.input, &job.output).run_timed(60, "job failed");
        t.assert_log_contains("jump back, as in clips joined without a remux");
        t.assert_file_exists(&job.state(".failed"));
        t.assert_file_not_exists(&job.result());
    }

    let remuxed = t.dir.join("remuxed.mkv");
    t.ff()
        .arg("-i")
        .arg(&joined)
        .args("-map 0:V -map 0:a? -map 0:s? -c copy")
        .arg(&remuxed)
        .output();
    let job = t.job_in("remuxed");
    copy(&remuxed, &job.source("test.mkv"));
    job.write_profile(mode_profile("encode"));
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_frame_times_match(&job.result(), &remuxed);
    t.assert_av_sync(&job.result(), &remuxed, 0);
}

// without sound there is nothing to drift from: every frame of both clips is encoded
#[rstest]
fn joined_clips_without_sound(t: T) {
    let clip = t.dir.join("clip.ts");
    t.ff()
        .arg("-i")
        .arg(t.fixture("gop_h264.ts"))
        .args("-map 0:v -c copy")
        .arg(&clip)
        .output();
    let job = t.job();
    let joined = t.dir.join("joined.ts");
    cat(&[&clip, &clip], &joined);
    copy(&joined, &job.source("test.ts"));
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 6\ncrf = 20\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_frames_match(&job.result(), &joined);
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
    t.assert_frames_match_with(&job.result(), &source, "null", 24.0);
}

// an MP4 without a table of key frames, where every packet counts as one
#[rstest]
#[case::hevc("-c:v libx265 -crf 8 -x265-params log-level=error:keyint=48:bframes=4")]
#[case::mpeg2("-c:v mpeg2video -q:v 2 -g 48 -bf 2")]
#[case::mpeg4("-c:v mpeg4 -q:v 2 -g 250")]
fn mp4_without_key_frame_table(t: T, #[case] codec: &str) {
    let job = t.job();
    let source = job.source("test.mp4");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 96")
        .args(codec)
        .arg(&source)
        .output();
    let original = t.dir.join("source.mp4");
    copy(&source, &original);
    let mut mp4 = std::fs::read(&source).expect("read the source");
    let Some(table) = mp4.windows(4).rposition(|w| w == b"stss") else {
        return t.fail("the source has no table of key frames to remove");
    };
    mp4[table..table + 4].copy_from_slice(b"free");
    write(&source, mp4);
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 12\n[scene_detection]\nextra_split = 24\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_frames_match(&job.result(), &original);
}

// an AVI that lost its end and with it its index, copied into a new one by ffmpeg, which marks every packet as a key frame
#[rstest]
#[case::divx3("-c:v msmpeg4 -vtag DIV3")]
#[case::wmv1("-c:v wmv1")]
#[case::wmv2("-c:v wmv2")]
fn repaired_avi(t: T, #[case] codec: &str) {
    let job = t.job();
    let (whole, cut) = (t.dir.join("whole.avi"), t.dir.join("cut.avi"));
    let source = job.source("test.avi");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24 -frames:v 96")
        .args(codec)
        .args("-q:v 2 -g 250")
        .arg(&whole)
        .output();
    let mut avi = std::fs::read(&whole).expect("read the source");
    avi.truncate(avi.len() * 9 / 10);
    write(&cut, avi);
    t.ff()
        .arg("-i")
        .arg(&cut)
        .args("-c copy")
        .arg(&source)
        .output();
    let original = t.dir.join("source.avi");
    copy(&source, &original);
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 12\n[scene_detection]\nextra_split = 24\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 180);
    t.assert_frames_match(&job.result(), &original);
}
