//! Audio codecs and channel layouts: copied bit for bit, decoded in sync, every channel in place.

use std::path::{Path, PathBuf};

use avet_tests::{T, mkdirs, write};
use rstest::rstest;

use crate::t;

const VIDEO: &str = "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n";
const OPUS: &str = "[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"192k\"\n[audio.lossless]\ncodec = \"flac\"\n";

struct Job {
    input: PathBuf,
    output: PathBuf,
    source: PathBuf,
}

impl Job {
    fn result(&self) -> PathBuf {
        self.output.join("test.mkv")
    }
}

fn run(t: &T, fixture: &str, audio: &str) -> Job {
    let job = Job {
        input: t.dir.join("in"),
        output: t.dir.join("out"),
        source: t.fixture(fixture),
    };
    mkdirs(&job.input.join("p"));
    mkdirs(&job.output);
    let extension = fixture.rsplit('.').next().unwrap_or_default();
    avet_tests::copy(&job.source, &job.input.join(format!("p/test.{extension}")));
    write(&job.input.join("p/encode.toml"), format!("{VIDEO}{audio}"));
    t.avet(&job.input, &job.output).must_run(&job.result(), 300);
    job
}

// copy: every codec Matroska holds, the same samples at the same time
#[rstest]
fn copy(t: T) {
    let job = run(&t, "audio_codecs.mkv", "");
    t.assert_tracks_match(&job.result(), &job.source, "a");
    let codecs = [
        "ac3",
        "eac3",
        "dts",
        "truehd",
        "mp2",
        "mp3",
        "aac",
        "alac",
        "flac",
        "wavpack",
        "tta",
        "vorbis",
        "opus",
        "pcm_f32le",
    ];
    for (i, codec) in codecs.into_iter().enumerate() {
        t.assert_audio_codec(&job.result(), i, codec);
        // mkvmerge drops the padding FFmpeg marks for discarding on the last AC-3, E-AC-3 or DTS frame.
        let extra = match codec {
            "ac3" | "eac3" => 1536,
            "dts" => 512,
            _ => 0,
        };
        t.assert_audio_samples_identical_with(&job.result(), &job.source, i, i, extra);
        t.assert_av_sync(&job.result(), &job.source, i);
    }
}

// decoded: Opus, or FLAC from a lossless source
#[rstest]
fn encode(t: T) {
    let job = run(&t, "audio_codecs.mkv", OPUS);
    let codecs = [
        "opus", "opus", "opus", "flac", "opus", "opus", "opus", "flac", "flac", "flac", "flac",
        "opus", "opus", "flac",
    ];
    for (i, codec) in codecs.into_iter().enumerate() {
        t.assert_audio_codec(&job.result(), i, codec);
        if codec == "flac" && i != 13 {
            t.assert_audio_samples_identical(&job.result(), &job.source, i);
        }
        t.assert_av_sync(&job.result(), &job.source, i);
    }
}

#[rstest]
fn rate(t: T) {
    let job = run(&t, "tone_32k.mkv", OPUS);
    t.assert_audio_codec(&job.result(), 0, "opus");
    t.assert_channel_frequencies(&job.result(), 0, &[13000]);
}

// Blu-ray and broadcast: LPCM and SMPTE 302M as PCM, a stream announced but never sent
#[rstest]
fn m2ts(t: T) {
    let job = run(&t, "audio_codecs.m2ts", "");
    t.assert_log_contains(
        "[test] audio track 2 (ac3) has no sample rate or channel count - skipped",
    );
    t.assert_log_contains("[test] audio track 3: eng dts ");
    t.assert_audio_track_count(&job.result(), 6);
    for (index, source_index, codec) in [
        (0, 0, "pcm_s24le"),
        (1, 1, "truehd"),
        (2, 3, "dts"),
        (3, 4, "ac3"),
        (4, 5, "pcm_s24le"),
        (5, 6, "aac_latm"),
    ] {
        t.assert_audio_codec(&job.result(), index, codec);
        t.assert_audio_samples_identical_with(&job.result(), &job.source, index, source_index, 0);
        t.assert_av_sync_with(&job.result(), &job.source, index, source_index);
    }
}

// DVB-T2's LATM AAC as plain AAC, in its place before the AC-3, with the video encoded and copied; MPEG-TS has no default flag, so the first video and audio track get it
#[rstest]
#[case::encode("encode")]
#[case::copy("copy")]
fn latm(t: T, #[case] mode: &str) {
    let job = run(
        &t,
        "audio_latm.ts",
        &format!("[avet]\nvideo = \"{mode}\"\n"),
    );
    t.assert_log_contains("copy as AAC");
    t.assert_stream_value(&job.result(), "v:0", "stream_disposition=default", "1");
    t.assert_stream_value(
        &job.result(),
        "a",
        "stream_disposition=default,forced",
        "1 0 0 0",
    );
    for (index, codec, language) in [(0, "aac", "ger"), (1, "ac3", "eng")] {
        t.assert_audio_codec(&job.result(), index, codec);
        t.assert_audio_language(&job.result(), index, language);
        t.assert_audio_samples_identical(&job.result(), &job.source, index);
        t.assert_av_sync(&job.result(), &job.source, index);
    }
}

fn build_sub_lead(t: &T, file: &Path) {
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -itsoffset 1.5 -i")
        .arg(t.fixture("pattern.mkv"))
        .arg("-i")
        .arg(t.fixture("subs_bitmap.mkv"))
        .args("-map 0:v -map 0:a:0 -map 0:a:0 -map 1:s:0 -c:v copy -c:a:0 aac -c:a:1 ac3")
        .args("-c:s dvbsub -mpegts_flags latm")
        .arg(file)
        .ok()
    {
        t.fail("could not build sub_lead.ts");
    }
}

// mkvmerge keeps the absolute time of a wrap it finds in the 10 MB it probes.
fn build_wrap(t: &T, file: &Path) {
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -copyts -i")
        .arg(t.fixture("long.mkv"))
        .args("-map 0:v -map 0:a -map 0:a -c:v libx264 -crf 30 -preset ultrafast -c:a:0 aac")
        .args("-c:a:1 ac3 -mpegts_flags latm -output_ts_offset 95378")
        .arg(file)
        .ok()
    {
        t.fail("could not build wrap.ts");
    }
}

// LATM AAC stays with the picture behind a DVB subtitle that leads by less than a second, and across a wrap
#[rstest]
#[case::sub_lead("sub_lead")]
#[case::wrap("wrap")]
fn taken(t: T, #[case] source: &str) {
    let file = t.dir.join(format!("{source}.ts"));
    match source {
        "sub_lead" => build_sub_lead(&t, &file),
        _ => build_wrap(&t, &file),
    }
    let input = t.dir.join(source).join("in");
    let output = t.dir.join(source).join("out");
    mkdirs(&input.join("p"));
    mkdirs(&output);
    avet_tests::copy(&file, &input.join("p/test.ts"));
    write(&input.join("p/encode.toml"), VIDEO);
    let result = output.join("test.mkv");
    t.avet(&input, &output).must_run(&result, 300);
    t.assert_log_contains("copy as AAC");
    t.assert_audio_codec(&result, 0, "aac");
    for i in [0, 1] {
        t.assert_av_sync(&result, &file, i);
    }
}

// a broadcast track that starts after the part ffmpeg probes is kept
#[rstest]
#[case::encode("encode")]
#[case::copy("copy")]
fn late(t: T, #[case] mode: &str) {
    let job = run(
        &t,
        "audio_late.ts",
        &format!("[avet]\nvideo = \"{mode}\"\n"),
    );
    t.assert_log_not_contains("has no sample rate or channel count");
    t.assert_audio_track_count(&job.result(), 2);
    t.assert_packets_identical(&job.result(), "a:0", &job.source, "a:0");
    // Without a larger probe, ffmpeg cannot copy the late track out of the source.
    t.assert_packets_identical(&job.result(), "a:1", &t.fixture("audio_late.ac3"), "a:0");
    for i in [0, 1] {
        let spec = format!("a:{i}");
        t.assert_stream_times_match(&job.result(), &spec, &job.source, &spec);
    }
}

#[rstest]
#[case::encode("encode")]
#[case::copy("copy")]
fn late_first(t: T, #[case] mode: &str) {
    let job = run(
        &t,
        "audio_late_first.ts",
        &format!("[avet]\nvideo = \"{mode}\"\n"),
    );
    t.assert_audio_track_count(&job.result(), 2);
    for i in [0, 1] {
        let spec = format!("a:{i}");
        t.assert_stream_times_match(&job.result(), &spec, &job.source, &spec);
    }
}

// a track that starts four minutes into a recording is kept
#[rstest]
fn late4(t: T) {
    let job = run(&t, "audio_late4.ts", "[avet]\nvideo = \"copy\"\n");
    t.assert_audio_track_count(&job.result(), 2);
    t.assert_packets_identical(&job.result(), "a:1", &t.fixture("audio_late.ac3"), "a:0");
    t.assert_stream_times_match(&job.result(), "a:1", &job.source, "a:1");
}

// LATM AAC that starts late, ahead of the AC-3 in PID order
#[rstest]
#[case::encode("encode")]
#[case::copy("copy")]
fn late_latm(t: T, #[case] mode: &str) {
    let job = run(
        &t,
        "audio_late_latm.ts",
        &format!("[avet]\nvideo = \"{mode}\"\n"),
    );
    t.assert_log_contains("[test] audio track 0: eng aac_latm stereo (lossy) -> copy as AAC");
    t.assert_audio_track_count(&job.result(), 2);
    for (index, codec, language) in [(0, "aac", "eng"), (1, "ac3", "ger")] {
        t.assert_audio_codec(&job.result(), index, codec);
        t.assert_audio_language(&job.result(), index, language);
    }
    t.assert_stream_value(
        &job.result(),
        "a",
        "stream_disposition=default,visual_impaired",
        "1 0 0 1",
    );
    t.assert_audio_samples_identical(&job.result(), &t.fixture("audio_late_latm.only.ts"), 0);
    t.assert_packets_identical(&job.result(), "a:1", &job.source, "a:0");
    // Untyped, the LATM stream lists its PES packets rather than its frames.
    let start = t.stream_times(&job.result(), "a:0").first().copied();
    let source_start = t.stream_times(&job.source, "1").first().copied();
    if !start.is_some_and(|start| (start - source_start.unwrap_or(0.0)).powi(2) <= 4.0) {
        let shown = |time: Option<f64>| time.map_or(String::new(), |time| format!("{time:.1}"));
        t.fail(format!(
            "late_latm_{mode}: the AAC starts {} ms after the first frame, the source's LATM {} ms",
            shown(start),
            shown(source_start)
        ));
    }
    t.assert_stream_times_match(&job.result(), "a:1", &job.source, "a:0");
}

// LATM AAC that starts 4 minutes in, and one that starts after 5 minutes
#[rstest]
fn late_latm4(t: T) {
    let job = run(&t, "audio_late_latm4.ts", "[avet]\nvideo = \"copy\"\n");
    t.assert_log_contains("[test] audio track 0: eng aac_latm stereo (lossy) -> copy as AAC");
    t.assert_log_contains("no type found in the first 5 minutes - skipped");
    t.assert_audio_track_count(&job.result(), 2);
    t.assert_audio_codec(&job.result(), 0, "aac");
    t.assert_audio_codec(&job.result(), 1, "ac3");
    t.assert_audio_samples_identical(&job.result(), &t.fixture("audio_late_latm.only.ts"), 0);
}

#[rstest]
fn late_opus(t: T) {
    let job = run(&t, "audio_late.ts", OPUS);
    t.assert_audio_codec(&job.result(), 1, "opus");
    t.assert_audio_language(&job.result(), 1, "eng");
}

// MP4: AAC and MP3 lose their priming, which Matroska cannot mark, and stay in sync
#[rstest]
fn mp4(t: T) {
    let job = run(&t, "audio_codecs.mp4", "");
    for (i, codec) in ["aac", "aac", "alac", "mp3", "ac3"].into_iter().enumerate() {
        t.assert_audio_codec(&job.result(), i, codec);
        t.assert_av_sync(&job.result(), &job.source, i);
    }
    // AC-3's 256 priming samples are less than half a frame, which stays in.
    t.assert_audio_samples_identical(&job.result(), &job.source, 2);
}

#[rstest]
fn mp4_encode(t: T) {
    let job = run(&t, "audio_codecs.mp4", OPUS);
    for i in [0, 1, 2, 3, 4] {
        t.assert_av_sync(&job.result(), &job.source, i);
    }
}

// Opus: each channel on its own speaker, with silence where the layout has more
#[rstest]
fn layouts(t: T) {
    let job = run(
        &t,
        "tones_layouts.mov",
        "[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"256k\"\n",
    );
    let tracks: [(usize, &[i64]); 12] = [
        (0, &[300, 500, 0, 90, 0, 0]),
        (1, &[300, 500, 700]),
        (2, &[300, 500, 700, 0, 1100, 0, 0]),
        (3, &[300, 500, 1300, 1500]),
        (4, &[300, 500, 700, 1100, 1300]),
        (5, &[300, 500, 700, 1300, 1500]),
        (6, &[300, 500, 700, 0, 1100, 1300, 1500]),
        (7, &[300, 500, 700, 90, 1100, 1300, 1500]),
        (8, &[300, 500, 700, 90, 1500, 1100, 1300]),
        (9, &[300, 500, 700, 0, 1100, 1300, 1500, 1700]),
        (10, &[300, 500, 700, 0, 1500, 1100, 1300]),
        (13, &[300, 500, 0, 90, 700, 0, 0]),
    ];
    for (track, frequencies) in tracks {
        t.assert_channel_frequencies(&job.result(), track, frequencies);
    }
    // No Opus layout has front center pairs or a back center next to back left and right.
    t.assert_audio_channels(&job.result(), 11, 8);
    t.assert_audio_channels(&job.result(), 12, 8);
}

#[rstest]
fn layouts_flac(t: T) {
    let job = run(
        &t,
        "tones_layouts.mov",
        "[audio]\nmode = \"encode\"\ncodec = \"flac\"\n",
    );
    for i in 0..14 {
        t.assert_audio_samples_identical(&job.result(), &job.source, i);
        let spec = format!("a:{i}");
        let layout = t.stream_value(&job.source, &spec, "stream=channel_layout");
        if layout == "-" {
            t.fail(format!(
                "layouts: the source reports no layout for track {i}"
            ));
        }
        t.assert_stream_value(&job.result(), &spec, "stream=channel_layout", &layout);
    }
}
