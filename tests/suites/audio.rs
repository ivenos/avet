use avet_tests::{Job, T, write};
use rstest::rstest;

use crate::t;

fn setup(t: &T, fixture: &str, profile: &str) -> Job {
    let job = t.job();
    let extension = fixture.rsplit('.').next().unwrap_or_default();
    avet_tests::copy(
        &t.fixture(fixture),
        &job.input.join(format!("p/test.{extension}")),
    );
    job.write_profile(profile);
    job
}

// copy: codecs and track count unchanged
#[rstest]
fn copy(t: T) {
    let job = setup(
        &t,
        "sdr_multiaudio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode = "copy"
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 3);
    t.assert_audio_codec(&job.result(), 0, "aac");
    t.assert_audio_codec(&job.result(), 1, "ac3");
    t.assert_audio_codec(&job.result(), 2, "aac");
}

// global encode: all tracks transcoded
#[rstest]
fn global_encode(t: T) {
    let job = setup(
        &t,
        "sdr_multiaudio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "aac"
bitrate = "96k"
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 3);
    t.assert_audio_codec(&job.result(), 0, "aac");
    t.assert_audio_codec(&job.result(), 1, "aac");
    t.assert_audio_codec(&job.result(), 2, "aac");
    if t.packet_hashes(&job.result(), "a:0")
        == t.packet_hashes(&t.fixture("sdr_multiaudio.mkv"), "a:0")
    {
        t.fail("global encode: audio 0 came through as a copy");
    }
    t.assert_log_contains("track 0: eng aac mono (lossy) -> AAC 96k");
    t.assert_log_contains("track 1: deu ac3 mono (lossy) -> AAC 96k");
}

// codec_rule: ac3 to aac, others copied
#[rstest]
fn codec_rule(t: T) {
    let job = setup(
        &t,
        "sdr_multiaudio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode = "copy"
[audio.codec_rules]
ac3 = { mode = "encode", codec = "aac", bitrate = "128k" }
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 3);
    t.assert_audio_codec(&job.result(), 0, "aac");
    t.assert_audio_codec(&job.result(), 1, "aac");
    t.assert_audio_codec(&job.result(), 2, "aac");
    t.assert_packets_identical(
        &job.result(),
        "a:0",
        &t.fixture("sdr_multiaudio.mkv"),
        "a:0",
    );
    t.assert_packets_identical(
        &job.result(),
        "a:2",
        &t.fixture("sdr_multiaudio.mkv"),
        "a:2",
    );
    t.assert_log_contains("track 0: eng aac mono (lossy) -> copy");
    t.assert_log_contains("track 1: deu ac3 mono (lossy) -> AAC 128k");
    t.assert_log_contains("track 2: jpn aac mono (lossy) -> copy");
}

// codec_rule by format: wins over the rule for its codec, leaves other formats of a codec alone
#[rstest]
fn format_rule(t: T) {
    let job = setup(
        &t,
        "sdr_multiaudio.mkv",
        r#"[avet]
video = "copy"
[audio]
mode = "copy"
[audio.codec_rules]
ac3             = { mode = "encode", codec = "aac", bitrate = "128k" }
"Dolby Digital" = { mode = "copy" }
aac             = { mode = "encode", codec = "libopus", bitrate = "64k" }
"HE-AAC"        = { mode = "copy" }
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 3);
    t.assert_audio_codec(&job.result(), 0, "opus");
    t.assert_audio_codec(&job.result(), 1, "ac3");
    t.assert_audio_codec(&job.result(), 2, "opus");
    t.assert_packets_identical(
        &job.result(),
        "a:1",
        &t.fixture("sdr_multiaudio.mkv"),
        "a:1",
    );
    t.assert_log_not_contains("matches no track");
}

// language_whitelist: only deu track kept
#[rstest]
fn whitelist(t: T) {
    let job = setup(
        &t,
        "sdr_multiaudio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["deu"]
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_audio_codec(&job.result(), 0, "ac3");
    t.assert_log_contains("[test] audio track 0 (eng) left out by the language whitelist");
    t.assert_log_contains("[test] audio track 2 (jpn) left out by the language whitelist");
    t.assert_log_not_contains("audio track 1 (deu) left out");
    t.assert_channel_frequencies(&job.result(), 0, &[880]);
}

// whitelist + codec_rule combined
#[rstest]
fn whitelist_rule(t: T) {
    let job = setup(
        &t,
        "sdr_multiaudio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["deu", "jpn"]
[audio.codec_rules]
ac3 = { mode = "encode", codec = "aac", bitrate = "128k" }
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 2);
    t.assert_audio_codec(&job.result(), 0, "aac");
    t.assert_audio_codec(&job.result(), 1, "aac");
    t.assert_channel_frequencies(&job.result(), 0, &[880]);
    t.assert_channel_frequencies(&job.result(), 1, &[220]);
}

// no audio source: must not crash, output has 0 audio tracks
#[rstest]
fn no_audio(t: T) {
    let job = setup(
        &t,
        "sdr_noaudio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 0);
}

// 7.1 copy: channel layout preserved
#[rstest]
fn copy_71(t: T) {
    let job = setup(
        &t,
        "sdr_71audio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode = "copy"
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_audio_channels(&job.result(), 0, 8);
    t.assert_audio_codec(&job.result(), 0, "flac");
}

// 7.1 encode to opus: aformat filter preserves 7.1 layout
#[rstest]
fn encode_71(t: T) {
    let job = setup(
        &t,
        "sdr_71audio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "256k"
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_audio_channels(&job.result(), 0, 8);
    t.assert_audio_codec(&job.result(), 0, "opus");
}

// max_channels mixes the 7.1 track down once, to what the encoder writes, with the bitrate and name of that layout
#[rstest]
#[case::opus("libopus", "stereo", 2, "Opus 96k as stereo")]
#[case::opus_surround("libopus", "5.1", 6, "Opus 256k as 5.1")]
#[case::aac("aac", "stereo", 2, "AAC 96k as 2.0")]
#[case::mp3("libmp3lame", "5.1", 2, "MP3 96k as 2.0")]
#[case::wide_enough("libopus", "7.1", 8, "Opus 400k")]
fn max_channels(
    t: T,
    #[case] codec: &str,
    #[case] limit: &str,
    #[case] channels: u32,
    #[case] log: &str,
) {
    let job = setup(
        &t,
        "sdr_71audio.mkv",
        &format!(
            r#"[avet]
video = "copy"
[audio]
mode         = "encode"
codec        = "{codec}"
bitrate      = {{ stereo = "96k", "5.1" = "256k", "7.1" = "400k" }}
max_channels = "{limit}"
"#
        ),
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_channels(&job.result(), 0, channels);
    t.assert_log_contains(&format!("-> {log}\n"));
}

// PCM in Matroska names no layout: the third of three channels is the center, the third of four the rear left
#[rstest]
#[case::center("3.0", "flac", "", 2, Some(0))]
#[case::center_mixed("3.0", "flac", "max_channels = \"stereo\"\n", 0, None)]
#[case::rear("quad", "libopus", "bitrate = \"192k\"\n", 2, Some(0))]
fn unnamed_layout(
    t: T,
    #[case] layout: &str,
    #[case] codec: &str,
    #[case] more: &str,
    #[case] heard: u32,
    #[case] silent: Option<u32>,
) {
    let job = t.job();
    let rest = if layout == "quad" { "|0" } else { "" };
    t.ff()
        .args("-i")
        .arg(t.fixture("sdr_simple.mkv"))
        .args("-f lavfi -i")
        .arg(format!(
            "aevalsrc=0|0|0.5*sin(2*PI*500*t){rest}:c={layout}:s=48000:d=4"
        ))
        .args("-map 0:v -map 1 -c:v copy -c:a pcm_s16le")
        .arg(job.source("test.mkv"))
        .output();
    job.write_profile(&format!(
        "[avet]\nvideo = \"copy\"\n[audio]\nmode = \"encode\"\ncodec = \"{codec}\"\ntitle = \"{{channels}}\"\n{more}"
    ));
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    let channels = if layout == "quad" { "4.0" } else { "3.0" };
    t.assert_audio_title(&job.result(), 0, channels);
    if codec == "flac" {
        let bits = t
            .ffprobe()
            .args(
                "-v error -select_streams a:0 -show_entries stream=bits_per_raw_sample -of csv=p=0",
            )
            .arg(job.result())
            .stdout();
        if bits.trim() != "16" {
            t.fail(format!("unnamed layout: {} bits, expected 16", bits.trim()));
        }
    }
    let peak = |channel: u32| -> f64 {
        t.ffmpeg()
            .args("-i")
            .arg(job.result())
            .args("-map 0:a:0 -af")
            .arg(format!("pan=mono|c0=c{channel},volumedetect"))
            .args("-f null -")
            .both()
            .split_once("max_volume: ")
            .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok())
            .unwrap_or(f64::NAN)
    };
    let loud = peak(heard);
    if loud.is_nan() || loud < -20.0 {
        t.fail(format!(
            "unnamed layout: channel {heard} peaks at {loud} dB"
        ));
    }
    if let Some(silent) = silent {
        let quiet = peak(silent);
        if quiet.is_nan() || quiet > -40.0 {
            t.fail(format!(
                "unnamed layout: channel {silent} peaks at {quiet} dB"
            ));
        }
    }
}

// a copied track keeps its channels, and one below the limit is not mixed up
#[rstest]
#[case::copied("sdr_71audio.mkv", "mode = \"copy\"\nmax_channels = \"stereo\"\n", 8)]
#[case::narrower(
    "sdr_multiaudio.mkv",
    "mode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"64k\"\nmax_channels = \"5.1\"\n",
    1
)]
fn max_channels_unused(t: T, #[case] fixture: &str, #[case] audio: &str, #[case] channels: u32) {
    let job = setup(
        &t,
        fixture,
        &format!("[avet]\nvideo = \"copy\"\n[audio]\n{audio}"),
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_channels(&job.result(), 0, channels);
}

// leave_out drops a commentary by its title, and the next track takes over as the default
#[rstest]
fn leave_out(t: T) {
    let job = t.job();
    let source = job.source("test.mkv");
    t.mkvmerge()
        .args("-q -o")
        .arg(&source)
        .args("--default-track-flag 1:yes --default-track-flag 2:no --default-track-flag 3:no")
        .args("--track-name")
        .arg("1:Audiokommentar")
        .args("--track-name")
        .arg("3:Audio Description")
        .arg(t.fixture("sdr_multiaudio.mkv"))
        .output();
    let run = |kinds: &str| {
        job.write_profile(&format!(
            "[avet]\nvideo = \"copy\"\n[audio]\nleave_out = [{kinds}]\n"
        ));
        t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    };
    run("\"commentary\", \"audio-description\"");
    t.assert_log_contains("[test] audio track 0 (eng) left out as commentary");
    t.assert_log_contains("[test] audio track 2 (jpn) left out as audio description");
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_channel_frequencies(&job.result(), 0, &[880]);
    t.assert_stream_value(&job.result(), "a:0", "stream_disposition=default", "1");
}

// whitelist no match: every track is kept
#[rstest]
fn whitelist_no_match(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["fra"]
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_log_contains("[test] the language whitelist [\"fra\"] matched none of the audio tracks (eng) - all of them are kept");
    t.assert_log_not_contains("left out by the language whitelist");
}

// untagged audio track: no language tag, always kept by whitelist
#[rstest]
fn untagged(t: T) {
    let job = setup(
        &t,
        "sdr_71audio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["fra"]
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_audio_channels(&job.result(), 0, 8);
    t.assert_audio_codec(&job.result(), 0, "flac");
}

// untagged in MP4: ffprobe reports "und", which still means untagged
#[rstest]
fn untagged_mp4(t: T) {
    let job = setup(
        &t,
        "sdr_untagged.mp4",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["fra"]
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
}

// lossless override: flac source to flac, without the lossy bitrate
#[rstest]
fn lossless_override(t: T) {
    let job = setup(
        &t,
        "sdr_71audio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "128k"
[audio.lossless]
codec   = "flac"
options = { compression_level = 12 }
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_audio_channels(&job.result(), 0, 8);
    t.assert_audio_codec(&job.result(), 0, "flac");
    // untitled source to marker only
    t.assert_audio_title(&job.result(), 0, "FLAC");
    t.assert_log_contains("(lossless) -> FLAC");
    t.assert_log_not_contains("FLAC 128k");
}

// lossy default + per-layout bitrate: lossy tracks to opus
#[rstest]
fn per_layout(t: T) {
    let job = setup(
        &t,
        "sdr_multiaudio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = { mono = "64k", stereo = "128k", default = "96k" }
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 3);
    t.assert_audio_codec(&job.result(), 0, "opus");
    t.assert_audio_codec(&job.result(), 1, "opus");
    t.assert_audio_codec(&job.result(), 2, "opus");
    // untitled source to marker only
    t.assert_audio_title(&job.result(), 0, "Opus");
    t.assert_log_contains("track 0: eng aac mono (lossy) -> Opus 64k");
    t.assert_log_contains("track 2: jpn aac mono (lossy) -> Opus 64k");
}

// codec_rules beats lossless detection; per-layout 7.1 to opus
#[rstest]
fn rule_beats_lossless(t: T) {
    let job = setup(
        &t,
        "sdr_71audio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "128k"
[audio.lossless]
codec   = "flac"
[audio.codec_rules]
flac = { mode = "encode", codec = "libopus", bitrate = { "7.1" = "512k", default = "128k" } }
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_audio_channels(&job.result(), 0, 8);
    t.assert_audio_codec(&job.result(), 0, "opus");
    t.assert_log_contains("Opus 512k");
}

// track title: copy keeps the source name unchanged
#[rstest]
fn title_copy(t: T) {
    let job = setup(
        &t,
        "sdr_named_audio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode = "copy"
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_codec(&job.result(), 0, "ac3");
    t.assert_audio_title(&job.result(), 0, "Deutsch Dolby Digital 5.1");
}

// track title: encode appends the target codec marker
#[rstest]
fn title_encode(t: T) {
    let job = setup(
        &t,
        "sdr_named_audio.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = { "5.1" = "320k", default = "192k" }
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_codec(&job.result(), 0, "opus");
    t.assert_audio_channels(&job.result(), 0, 6);
    t.assert_log_contains("Opus 320k");
    t.assert_audio_title(&job.result(), 0, "Deutsch Dolby Digital 5.1 (Opus)");
}

// audio.options reach ffmpeg: FLAC compression 0 against 12
#[rstest]
fn flac_options(t: T) {
    for level in [0, 12] {
        let job = t.job_in(&format!("16-{level}"));
        avet_tests::copy(&t.fixture("pattern.mkv"), &job.input.join("p/test.mkv"));
        write(
            &job.profile(),
            format!(
                r#"[avet]
video = "copy"
[audio]
mode    = "encode"
codec   = "flac"
options = {{ compression_level = {level} }}
"#
            ),
        );
        t.avet(&job.input, &job.output).must_run(&job.result(), 180);
        t.assert_audio_codec(&job.result(), 0, "flac");
        t.assert_audio_samples_identical(&job.result(), &t.fixture("pattern.mkv"), 0);
    }
    let loose = t.track_bytes(&t.dir.join("16-0/out/test.mkv"), "a:0");
    let tight = t.track_bytes(&t.dir.join("16-12/out/test.mkv"), "a:0");
    if tight >= loose {
        t.fail(format!(
            "audio.options: compression_level 12 wrote {tight} bytes, level 0 wrote {loose}"
        ));
    }
}

// BCP 47 tags survive the tracks ffmpeg writes, which keep ISO 639-2 only
#[rstest]
fn bcp47(t: T) {
    let job = t.job();
    t.mkvmerge()
        .args("-q -o")
        .arg(job.input.join("p/test.mkv"))
        .args("--language 0:en-US --language 1:en-GB --language 2:de-CH --language 3:en-US")
        .args("--language 4:de-AT --language 5:ja-JP")
        .arg(t.fixture("pattern.mkv"))
        .output();
    write(
        &job.profile(),
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "128k"
"#,
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_bcp47_languages(&job.result(), "en-US en-GB de-CH en-US de-AT ja-JP");
}

// a video language mkvmerge does not know leaves the video untagged, not the job failed
#[rstest]
fn video_language(t: T) {
    let job = setup(
        &t,
        "lang_video.mkv",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_stream_value(&job.result(), "v:0", "stream_tags=language", "-");
}

// a codec ffmpeg cannot encode stops the profile before the video, and the file stays
#[rstest]
fn unknown_codec(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "nonexistent"
bitrate = "128k"
"#,
    );
    t.avet(&job.input, &job.output)
        .run_timed(60, "has no encoder");
    t.assert_log_contains("ffmpeg has no encoder 'nonexistent'");
    t.assert_log_not_contains("scene detection");
    t.assert_file_not_exists(&job.result());
    t.assert_dir_not_exists(&job.output.join(".avet_test"));
    t.assert_file_exists(&job.input.join("p/test.mkv"));
}

// an encoder ffmpeg refuses stops the job before the video, for an option as for a track
#[rstest]
fn refused_codec(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "opus"
bitrate = "128k"
"#,
    );
    t.avet(&job.input, &job.output).run_timed(60, "job failed");
    t.assert_log_contains("experimental codecs are not enabled");
    t.assert_log_not_contains("scene detection");
    t.assert_file_exists(&job.output.join(".avet_test/.failed"));
}

#[rstest]
fn refused_option(t: T) {
    let job = setup(
        &t,
        "sdr_simple.mkv",
        r#"encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "flac"
options = { compression_level = 13 }
"#,
    );
    t.avet(&job.input, &job.output).run_timed(60, "job failed");
    t.assert_log_contains("try the audio encoders on the first second");
    t.assert_log_not_contains("scene detection");
    t.assert_file_exists(&job.output.join(".avet_test/.failed"));
}

// encoding a track with more than 8 channels fails, as the supported sources leave it out
#[rstest]
#[case::flac("flac")]
#[case::libopus("libopus")]
fn refused_channels(t: T, #[case] codec: &str) {
    let job = setup(
        &t,
        "tones_714.mov",
        &format!(
            "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[audio]\nmode = \"encode\"\ncodec = \"{codec}\"\nbitrate = \"256k\"\n"
        ),
    );
    t.avet(&job.input, &job.output).run_timed(60, "job failed");
    t.assert_log_contains("audio track 0 has 12 channels, and avet encodes tracks with up to 8 channels only: copy it with pcm_s16le = { mode = \"copy\" } in [audio.codec_rules]");
    t.assert_log_not_contains("scene detection");
    t.assert_file_exists(&job.output.join(".avet_test/.failed"));
    t.assert_file_not_exists(&job.result());
}

// a track that turns from a stereo lead-in to 5.1 keeps all six channels
#[rstest]
#[case::ts("ts")]
#[case::mp4_with_a_cover("mp4")]
fn layout_switch(t: T, #[case] container: &str) {
    let job = setup(
        &t,
        "layout_switch.ts",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"256k\"\n",
    );
    if container == "mp4" {
        let ts = job.input.join("p/test.ts");
        t.ffmpeg()
            .args("-y -v error -i")
            .arg(&ts)
            .args("-f lavfi -i color=red:s=64x64:d=0.04:r=25 -map 0:v -map 0:a -map 1:v -c copy")
            .args("-c:v:1 mjpeg -disposition:v:1 attached_pic")
            .arg(job.input.join("p/test.mp4"))
            .output();
        std::fs::remove_file(&ts).expect("remove the TS");
    }
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_log_contains("changes its channel layout midway");
    t.assert_audio_channels(&job.result(), 0, 6);
    let film = t.dir.join("film.mka");
    t.ffmpeg()
        .args("-v error -ss 4 -i")
        .arg(job.result())
        .args("-map 0:a:0 -c copy")
        .arg(&film)
        .output();
    t.assert_channel_frequencies(&film, 0, &[300, 500, 700, 90, 1100, 1300]);
}

// a track ffmpeg tagged with a two-letter language is filtered by the ISO 639-2 code mkvmerge reads
#[rstest]
fn two_letter_language(t: T) {
    let job = t.job();
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("sdr_multiaudio.mkv"))
        .args("-map 0 -c copy -metadata:s:a:0 language=en -metadata:s:a:1 language=de")
        .args("-metadata:s:a:2 language=fr")
        .arg(job.input.join("p/test.mkv"))
        .ok()
    {
        t.fail("could not build the two-letter fixture");
    }
    write(
        &job.profile(),
        "[avet]\nvideo = \"copy\"\n[audio]\nlanguage_whitelist = [\"deu\"]\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_audio_codec(&job.result(), 0, "ac3");
}

// a downmix keeps its level whatever sample format the encoder takes, and loud passages stay below full scale
#[rstest]
#[case::eac3("eac3", 0.2, -9.3)]
#[case::eac3_loud("eac3", 0.9, -1.0)]
#[case::mp3("libmp3lame", 0.2, -4.1)]
#[case::mp3_loud("libmp3lame", 0.9, -1.0)]
fn downmix_level(t: T, #[case] codec: &str, #[case] amplitude: f64, #[case] peak: f64) {
    let job = t.job();
    let tone = vec![format!("{amplitude}*sin(880*PI*t)"); 8].join("|");
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x180:rate=24:duration=4 -f lavfi -i")
        .arg(format!("aevalsrc=exprs={tone}:c=7.1:s=48000:d=4"))
        .args("-c:v libx264 -preset ultrafast -c:a flac")
        .arg(job.source("test.mkv"))
        .output();
    job.write_profile(&format!(
        "[avet]\nvideo = \"copy\"\n[audio]\nmode = \"encode\"\ncodec = \"{codec}\"\nbitrate = \"320k\"\n"
    ));
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    let report = t
        .ffmpeg()
        .args("-hide_banner -nostdin -ss 1 -t 2 -i")
        .arg(job.result())
        .args("-map 0:a:0 -af aformat=sample_fmts=fltp,astats=measure_perchannel=none -f null -")
        .both();
    let measured = report.lines().find_map(|line| {
        line.split_once("Peak level dB: ")?
            .1
            .trim()
            .parse::<f64>()
            .ok()
    });
    if !measured.is_some_and(|m| (m - peak).abs() < 0.8) {
        t.fail(format!("{codec}: the peak is {measured:?} dB, not {peak}"));
    }
}
