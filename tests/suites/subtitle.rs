//! Tests for subtitle.rs: track selection, strip mode, language whitelist.

use std::path::{Path, PathBuf};

use avet_tests::{Job, T, number};
use rstest::rstest;

use crate::t;

fn extension(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or_default()
}

fn run_subs(t: &T, name: &str, fixture: &str, subtitle_lines: &str) -> (Job, PathBuf) {
    run_subs_with(t, name, fixture, subtitle_lines, false)
}

fn run_subs_with(
    t: &T,
    name: &str,
    fixture: &str,
    subtitle_lines: &str,
    scene_repair: bool,
) -> (Job, PathBuf) {
    let job = t.job_in(name);
    let source = t.fixture(fixture);
    avet_tests::copy(
        &source,
        &job.source(&format!("test.{}", extension(fixture))),
    );
    job.write_profile(&format!(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n{subtitle_lines}"
    ));
    let mut avet = t.avet(&job.input, &job.output);
    if scene_repair {
        avet = avet.scene_repair();
    }
    if !avet.run(&job.result(), 120) {
        t.fail(format!("{name}: no output"));
    }
    (job, source)
}

fn assert_captions(t: &T, file: &Path) {
    assert_captions_at(t, file, 28.0);
}

fn assert_captions_at(t: &T, file: &Path, shown_frame: f64) {
    let off = |a: f64, b: f64| (a - b).abs();
    t.assert_subtitle_track_count(file, 1);
    t.assert_stream_value(file, "s", "stream=codec_name", "subrip");
    t.assert_bcp47_languages(file, "und und und");
    t.assert_stream_value(
        file,
        "s",
        "stream_disposition=default,hearing_impaired",
        "0 1",
    );
    let events = t.subtitle_events(file, "s:0");
    let shown = match events.as_slice() {
        [event] => {
            off(event.0, shown_frame * 1001.0 / 30000.0) <= 0.002
                && off(number(&event.1), 62.0 * 1001.0 / 30.0) <= 2.0
                && event.2 == "show"
        }
        _ => false,
    };
    if !shown {
        let listed: Vec<String> = events
            .iter()
            .map(|event| format!("{:.3} {} {}", event.0, event.1, event.2))
            .collect();
        t.fail(format!(
            "captions: {} has the events [{}]",
            file.display(),
            listed.join(" ")
        ));
    }
    let text = t.subtitle_text(file, "s:0").join("\n");
    if text != "HELLO" {
        t.fail(format!(
            "captions: {} has the text [{text}]",
            file.display()
        ));
    }
}

// copy: all subtitle tracks preserved
#[rstest]
fn copy(t: T) {
    let job = t.job();
    avet_tests::copy(&t.fixture("sdr_subtitles.mkv"), &job.source("test.mkv"));
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[subtitles]\nmode = \"copy\"\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 2);
}

// strip: no subtitle tracks in output
#[rstest]
fn strip(t: T) {
    let job = t.job();
    avet_tests::copy(&t.fixture("sdr_subtitles.mkv"), &job.source("test.mkv"));
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[subtitles]\nmode = \"strip\"\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 0);
}

// leave_out drops the track flagged as commentary
#[rstest]
fn leave_out(t: T) {
    let job = t.job();
    t.mkvmerge()
        .args("-q -o")
        .arg(job.source("test.mkv"))
        .args("--commentary-flag 3:yes")
        .arg(t.fixture("sdr_subtitles.mkv"))
        .output();
    job.write_profile("[avet]\nvideo = \"copy\"\n[subtitles]\nleave_out = [\"commentary\"]\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("[test] subtitle track 1 (ger) left out as commentary");
    t.assert_subtitle_track_count(&job.result(), 1);
    t.assert_subtitle_language(&job.result(), 0, "eng");
}

// language_whitelist: only matching track kept
#[rstest]
fn whitelist(t: T) {
    let job = t.job();
    avet_tests::copy(&t.fixture("sdr_subtitles.mkv"), &job.source("test.mkv"));
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[subtitles]\nlanguage_whitelist = [\"deu\"]\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 1);
    t.assert_log_contains("[test] subtitle track 0 (eng) left out by the language whitelist");
    // Counting alone would pass with the English track kept. mkvmerge writes the
    // bibliographic form, so "deu" comes back out as "ger".
    t.assert_subtitle_language(&job.result(), 0, "ger");
}

// whitelist written in the other ISO 639-2 spelling still matches
// The everyday case: feeding an avet output back into the profile that produced it.
#[rstest]
fn iso_alias(t: T) {
    let job = t.job();
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("sdr_subtitles.mkv"))
        .args("-map 0 -c copy -metadata:s:s:1 language=ger")
        .arg(job.source("test.mkv"))
        .ok()
    {
        t.fail("could not build ger-tagged fixture");
    }
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[subtitles]\nlanguage_whitelist = [\"deu\"]\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 1);
    t.assert_subtitle_language(&job.result(), 0, "ger");
}

// a subtitle ffmpeg tagged with a two-letter language is filtered by the ISO 639-2 code mkvmerge reads
#[rstest]
fn two_letter(t: T) {
    let job = t.job();
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("sdr_subtitles.mkv"))
        .args("-map 0 -c copy -metadata:s:s:0 language=en -metadata:s:s:1 language=de")
        .arg(job.source("test.mkv"))
        .ok()
    {
        t.fail("could not build the two-letter fixture");
    }
    job.write_profile("[avet]\nvideo = \"copy\"\n[subtitles]\nlanguage_whitelist = [\"deu\"]\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 1);
    t.assert_subtitle_language(&job.result(), 0, "ger");
}

// source without subtitles + copy: 0 tracks, no error
#[rstest]
fn no_subs(t: T) {
    let job = t.job();
    avet_tests::copy(&t.fixture("sdr_simple.mkv"), &job.source("test.mkv"));
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[subtitles]\nmode = \"copy\"\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 0);
}

// whitelist with no matching language: 0 subtitle tracks
#[rstest]
fn whitelist_no_match(t: T) {
    let job = t.job();
    avet_tests::copy(&t.fixture("sdr_subtitles.mkv"), &job.source("test.mkv"));
    job.write_profile(
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n[subtitles]\nlanguage_whitelist = [\"fra\"]\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 0);
    t.assert_log_contains(
        "[test] the language whitelist [\"fra\"] matched none of the subtitle tracks (eng, ",
    );
}

// default (no [subtitles] section): all subtitle tracks preserved
#[rstest]
fn default(t: T) {
    let job = t.job();
    avet_tests::copy(&t.fixture("sdr_subtitles.mkv"), &job.source("test.mkv"));
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 2);
}

// the flags of the video and of a WebVTT track, which mkvmerge takes from the source
#[rstest]
fn webvtt_flags(t: T) {
    let job = t.job();
    let (cues, source) = (t.dir.join("cues.vtt"), job.source("test.mkv"));
    avet_tests::write(&cues, "WEBVTT\n\n00:00:00.500 --> 00:00:01.500\nHello\n");
    let flags = "--default-track-flag 0:no --original-flag 0:yes --visual-impaired-flag 0:yes";
    t.mkvmerge()
        .arg("-o")
        .arg(&source)
        .arg("--no-subtitles")
        .args(flags)
        .arg(t.fixture("pattern.mkv"))
        .args(flags)
        .arg(&cues)
        .stdout();
    let kept = t.dir.join("source.mkv");
    avet_tests::copy(&source, &kept);
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf    = 50\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_track_flags_match(&job.result(), &kept, "v");
    t.assert_track_flags_match(&job.result(), &kept, "s");
}

// M2TS without sound: subtitles that start after the 7 s ffprobe reads by default are kept in place
#[rstest]
#[case::one("-map 0:v -map 1:s:0", 1)]
#[case::first("-map 0:v -map 1:s:0 -map 2:s:0", 2)]
fn m2ts_late(t: T, #[case] tracks: &str, #[case] count: usize) {
    let job = t.job();
    let source = job.source("test.m2ts");
    t.ff()
        .args("-f lavfi -i testsrc2=s=320x180:r=24:d=20 -itsoffset 12 -i")
        .arg(t.fixture("subs_bitmap.mkv"))
        .args("-itsoffset 3 -i")
        .arg(t.fixture("subs_bitmap.mkv"))
        .args(tracks)
        .args("-c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:s copy -mpegts_m2ts_mode 1")
        .arg(&source)
        .output();
    let kept = t.dir.join("source.m2ts");
    avet_tests::copy(&source, &kept);
    job.write_profile("[avet]\nvideo = \"copy\"\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), count);
    for spec in ["s:0", "s:1"].iter().take(count) {
        t.assert_subtitle_events_match(&job.result(), spec, &kept, spec);
    }
}

// bitmap and timed text from every container: the same tracks, shown at the same time
#[rstest]
fn bitmap(t: T) {
    let (job, source) = run_subs(&t, "bitmap", "subs_bitmap.mkv", "");
    t.assert_subtitle_track_count(&job.result(), 3);
    t.assert_tracks_match(&job.result(), &source, "s");
    for index in 0..3 {
        let spec = format!("s:{index}");
        t.assert_subtitle_events_match(&job.result(), &spec, &source, &spec);
    }
}

#[rstest]
#[case::subs_bitmap_m2ts("subs_bitmap.m2ts")]
#[case::subs_text_mp4("subs_text.mp4")]
fn container(t: T, #[case] fixture: &str) {
    let (job, source) = run_subs(&t, fixture, fixture, "");
    t.assert_subtitle_track_count(&job.result(), 2);
    if fixture != "subs_text.mp4" {
        t.assert_tracks_match(&job.result(), &source, "s");
    }
    for index in 0..2 {
        let spec = format!("s:{index}");
        t.assert_subtitle_events_match(&job.result(), &spec, &source, &spec);
    }
    if fixture == "subs_text.mp4" {
        t.assert_subtitle_language(&job.result(), 0, "eng");
        t.assert_subtitle_language(&job.result(), 1, "ger");
        t.assert_stream_value(&job.result(), "s", "stream=codec_name", "subrip subrip");
    }
}

// a TTML track Matroska cannot hold goes, and the whitelist still picks the right track
#[rstest]
fn ttml(t: T) {
    let (job, source) = run_subs(
        &t,
        "ttml",
        "subs_ttml.mp4",
        "[subtitles]\nlanguage_whitelist = [\"eng\"]\n",
    );
    t.assert_log_contains("(ttml) cannot be stored in Matroska - skipped");
    t.assert_subtitle_track_count(&job.result(), 1);
    t.assert_subtitle_language(&job.result(), 0, "eng");
    t.assert_subtitle_events_match(&job.result(), "s:0", &source, "s:1");
}

#[rstest]
fn ttml_ger(t: T) {
    let (job, _) = run_subs(
        &t,
        "ttml_ger",
        "subs_ttml.mp4",
        "[subtitles]\nlanguage_whitelist = [\"deu\"]\n",
    );
    t.assert_subtitle_track_count(&job.result(), 0);
    t.assert_log_contains("cannot be stored in Matroska");
    t.assert_log_not_contains("matched none");
}

// MP4: a text cue whose start the edit list of a cut hides doesn't move the sound
#[rstest]
#[case::copy("[avet]\nvideo = \"copy\"\n")]
#[case::encode("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n")]
fn cut_mov_text(t: T, #[case] profile: &str) {
    let job = t.job();
    let (cues, whole) = (t.dir.join("cues.srt"), t.dir.join("whole.mp4"));
    avet_tests::write(
        &cues,
        "1\n00:00:01,000 --> 00:00:04,000\nOver the cut\n\n2\n00:00:05,000 --> 00:00:06,000\nBehind it\n",
    );
    t.ff()
        .arg("-i")
        .arg(t.fixture("gop_h264.mp4"))
        .arg("-i")
        .arg(&cues)
        .args("-map 0:v -map 0:a:0 -map 1 -c copy -c:s mov_text")
        .arg(&whole)
        .output();
    let source = job.source("test.mp4");
    t.ff()
        .args("-ss 2.3 -i")
        .arg(&whole)
        .args("-map 0 -c copy")
        .arg(&source)
        .output();
    let cut = t.dir.join("cut.mp4");
    avet_tests::copy(&source, &cut);
    job.write_profile(profile);
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_av_sync(&job.result(), &cut, 0);
    t.assert_subtitle_track_count(&job.result(), 1);
}

// WebVTT in an MP4 is data for ffmpeg and unknown to mkvmerge
#[rstest]
fn wvtt(t: T) {
    let job = t.job();
    let (cues, text) = (t.dir.join("cues.srt"), t.dir.join("text.mp4"));
    avet_tests::write(&cues, "1\n00:00:01,000 --> 00:00:02,000\nHello\n");
    t.ff()
        .arg("-i")
        .arg(t.fixture("gop_h264.mp4"))
        .arg("-i")
        .arg(&cues)
        .args("-map 0:v -map 1 -c copy -c:s mov_text")
        .arg(&text)
        .output();
    let mut mp4 = std::fs::read(&text).unwrap();
    let tag = mp4.windows(4).rposition(|w| w == b"tx3g").unwrap();
    mp4[tag..tag + 4].copy_from_slice(b"wvtt");
    avet_tests::write(&job.source("test.mp4"), mp4);
    job.write_profile("[avet]\nvideo = \"copy\"\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("is WebVTT in an MP4, which ffmpeg and mkvmerge cannot read - skipped");
}

// closed captions from a broadcast that starts late, in a file whose name ffmpeg's filter syntax escapes
#[rstest]
fn captions(t: T) {
    let job = t.job();
    let result = job.output.join("it's a,b[c];d=e.mkv");
    avet_tests::copy(&t.fixture("captions.ts"), &job.source("it's a,b[c];d=e.ts"));
    job.write_profile("encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n");
    t.avet(&job.input, &job.output).must_run(&result, 120);
    assert_captions(&t, &result);
}

#[rstest]
fn captions_h264(t: T) {
    let (job, _) = run_subs(
        &t,
        "captions_h264",
        "captions_h264.mkv",
        "[subtitles]\ntitle = \"{format} ({flags})\"\n",
    );
    assert_captions(&t, &job.result());
    t.assert_stream_value(&job.result(), "s", "stream_tags=title", "SRT (SDH)");
}

#[rstest]
fn captions_copy(t: T) {
    let job = t.job();
    let source = t.fixture("captions_h264.mkv");
    avet_tests::copy(&source, &job.source("test.mkv"));
    job.write_profile("[avet]\nvideo = \"copy\"\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_subtitle_track_count(&job.result(), 0);
    t.assert_frames_with_side_data(
        &job.result(),
        "Closed Captions",
        t.frames_with_side_data(&source, "Closed Captions"),
    );
}

// caption data that begins after the first 300 frames
#[rstest]
fn captions_late(t: T) {
    let (job, _) = run_subs(&t, "captions_late", "captions_late.ts", "");
    assert_captions_at(&t, &job.result(), 338.0);
}

// caption data that holds only padding
#[rstest]
fn captions_padding(t: T) {
    let (job, _) = run_subs(&t, "captions_padding", "captions_padding.ts", "");
    t.assert_subtitle_track_count(&job.result(), 0);
    t.assert_log_contains("carries closed-caption data, but no captions");
}

#[rstest]
fn captions_strip(t: T) {
    let (job, _) = run_subs(
        &t,
        "captions_strip",
        "captions.ts",
        "[subtitles]\nmode = \"strip\"\n",
    );
    t.assert_subtitle_track_count(&job.result(), 0);
    t.assert_log_not_contains("closed captions");
}
