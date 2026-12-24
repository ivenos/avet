//! Audio codecs and channel layouts: copied bit for bit, decoded in sync, every channel in place.

use std::path::PathBuf;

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

// Blu-ray: LPCM as PCM, a stream announced but never sent; MPEG-TS has no default flag, so the first video and audio track get it
#[rstest]
fn m2ts(t: T) {
    let job = run(&t, "audio_codecs.m2ts", "");
    t.assert_log_contains(
        "[test] audio track 2 (ac3) has no sample rate or channel count - skipped",
    );
    t.assert_log_contains("[test] audio track 3: eng dts ");
    t.assert_audio_track_count(&job.result(), 4);
    t.assert_stream_value(&job.result(), "v:0", "stream_disposition=default", "1");
    t.assert_stream_value(&job.result(), "a", "stream_disposition=default", "1 0 0 0");
    for (index, source_index, codec) in [
        (0, 0, "pcm_s24le"),
        (1, 1, "truehd"),
        (2, 3, "dts"),
        (3, 4, "ac3"),
    ] {
        t.assert_audio_codec(&job.result(), index, codec);
        t.assert_audio_samples_identical_with(&job.result(), &job.source, index, source_index, 0);
        t.assert_av_sync_with(&job.result(), &job.source, index, source_index);
    }
}

// M2TS: a track that starts after the 5 MB and 7 s ffprobe reads by default is kept in place
#[rstest]
fn m2ts_late_track(t: T) {
    let source = t.dir.join("late.m2ts");
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("pattern.mkv"))
        .args("-itsoffset 8 -i")
        .arg(t.fixture("pattern.mkv"))
        .args("-map 0:v -map 0:a:0 -map 1:a:0 -t 10 -c:v copy -c:a:0 ac3 -c:a:1 eac3")
        .args("-mpegts_m2ts_mode 1")
        .arg(&source)
        .ok()
    {
        t.fail("could not build the M2TS");
    }
    let (i, o) = t.folders();
    avet_tests::copy(&source, &i.join("p/test.m2ts"));
    write(&i.join("p/encode.toml"), VIDEO);
    let out = o.join("test.mkv");
    t.avet(&i, &o).must_run(&out, 300);
    t.assert_audio_track_count(&out, 2);
    t.assert_audio_codec(&out, 1, "eac3");
    t.assert_stream_times_match(&out, "a:1", &source, "a:1");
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
