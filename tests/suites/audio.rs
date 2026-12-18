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

// a TS descriptor naming two languages: kept for either, written as the first
#[rstest]
fn ts_languages(t: T) {
    let job = setup(
        &t,
        "lang_multi.ts",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[audio]\nlanguage_whitelist = [\"deu\"]\n[subtitles]\nlanguage_whitelist = [\"deu\"]\n",
    );
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_audio_track_count(&job.result(), 1);
    t.assert_audio_language(&job.result(), 0, "ger");
    t.assert_subtitle_track_count(&job.result(), 1);
    t.assert_subtitle_language(&job.result(), 0, "ger");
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

// a codec ffmpeg cannot encode fails the file before the video, and the file stays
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
    t.assert_file_exists(&job.output.join(".avet_test/.failed"));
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

// encoding a track with more than 8 channels fails, as ADR-0001 leaves it out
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
fn layout_switch(t: T) {
    let job = setup(
        &t,
        "layout_switch.ts",
        "encoder = \"svt-av1\"\n[encoder_params]\npreset = 12\ncrf = 50\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"256k\"\n",
    );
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

// a TS descriptor whose first code mkvmerge does not know leaves the track untagged
#[rstest]
fn unknown_ts_language(t: T) {
    let job = setup(&t, "lang_bad.ts", "[avet]\nvideo = \"copy\"\n");
    t.avet(&job.input, &job.output).must_run(&job.result(), 120);
    t.assert_stream_value(&job.result(), "a:0", "stream_tags=language", "-");
}
