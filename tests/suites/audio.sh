#!/bin/sh
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)

# copy: codecs and track count unchanged
case_copy() {
    I="$WORKDIR/1/in"
    O="$WORKDIR/1/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_multiaudio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode = "copy"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "copy: no output"
    assert_audio_track_count "$O/test.mkv" 3
    assert_audio_codec "$O/test.mkv" 0 aac
    assert_audio_codec "$O/test.mkv" 1 ac3
    assert_audio_codec "$O/test.mkv" 2 aac
}
spawn case_copy

# global encode: all tracks transcoded
case_global_encode() {
    I="$WORKDIR/2/in"
    O="$WORKDIR/2/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_multiaudio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "aac"
bitrate = "96k"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "global encode: no output"
    assert_audio_track_count "$O/test.mkv" 3
    assert_audio_codec "$O/test.mkv" 0 aac
    assert_audio_codec "$O/test.mkv" 1 aac
    assert_audio_codec "$O/test.mkv" 2 aac
    [ "$(packet_hashes "$O/test.mkv" a:0)" != "$(packet_hashes "$FIXTURES_DIR/sdr_multiaudio.mkv" a:0)" ] ||
        fail "global encode: audio 0 came through as a copy"
    assert_log_contains "track 0: eng aac mono (lossy) -> AAC 96k"
    assert_log_contains "track 1: deu ac3 mono (lossy) -> AAC 96k"
}
spawn case_global_encode

# codec_rule: ac3 to aac, others copied
case_codec_rule() {
    I="$WORKDIR/3/in"
    O="$WORKDIR/3/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_multiaudio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode = "copy"
[audio.codec_rules]
ac3 = { mode = "encode", codec = "aac", bitrate = "128k" }
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "codec_rule: no output"
    assert_audio_track_count "$O/test.mkv" 3
    assert_audio_codec "$O/test.mkv" 0 aac
    assert_audio_codec "$O/test.mkv" 1 aac
    assert_audio_codec "$O/test.mkv" 2 aac
    assert_packets_identical "$O/test.mkv" a:0 "$FIXTURES_DIR/sdr_multiaudio.mkv" a:0
    assert_packets_identical "$O/test.mkv" a:2 "$FIXTURES_DIR/sdr_multiaudio.mkv" a:2
    assert_log_contains "track 0: eng aac mono (lossy) -> copy"
    assert_log_contains "track 1: deu ac3 mono (lossy) -> AAC 128k"
    assert_log_contains "track 2: jpn aac mono (lossy) -> copy"
}
spawn case_codec_rule

# codec_rule by format: wins over the rule for its codec, leaves other formats of a codec alone
case_format_rule() {
    I="$WORKDIR/28/in"
    O="$WORKDIR/28/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_multiaudio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
[avet]
video = "copy"
[audio]
mode = "copy"
[audio.codec_rules]
ac3             = { mode = "encode", codec = "aac", bitrate = "128k" }
"Dolby Digital" = { mode = "copy" }
aac             = { mode = "encode", codec = "libopus", bitrate = "64k" }
"HE-AAC"        = { mode = "copy" }
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "format rule: no output"
    assert_audio_track_count "$O/test.mkv" 3
    assert_audio_codec "$O/test.mkv" 0 opus
    assert_audio_codec "$O/test.mkv" 1 ac3
    assert_audio_codec "$O/test.mkv" 2 opus
    assert_packets_identical "$O/test.mkv" a:1 "$FIXTURES_DIR/sdr_multiaudio.mkv" a:1
    assert_log_not_contains "matches no track"
}
spawn case_format_rule

# language_whitelist: only deu track kept
case_whitelist() {
    I="$WORKDIR/4/in"
    O="$WORKDIR/4/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_multiaudio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["deu"]
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "whitelist: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_audio_codec "$O/test.mkv" 0 ac3
    assert_log_contains "[test] audio track 0 (eng) left out by the language whitelist"
    assert_log_contains "[test] audio track 2 (jpn) left out by the language whitelist"
    assert_log_not_contains "audio track 1 (deu) left out"
    assert_channel_frequencies "$O/test.mkv" 0 880
}
spawn case_whitelist

# whitelist + codec_rule combined
case_whitelist_rule() {
    I="$WORKDIR/5/in"
    O="$WORKDIR/5/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_multiaudio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["deu", "jpn"]
[audio.codec_rules]
ac3 = { mode = "encode", codec = "aac", bitrate = "128k" }
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "whitelist+rule: no output"
    assert_audio_track_count "$O/test.mkv" 2
    assert_audio_codec "$O/test.mkv" 0 aac
    assert_audio_codec "$O/test.mkv" 1 aac
    assert_channel_frequencies "$O/test.mkv" 0 880
    assert_channel_frequencies "$O/test.mkv" 1 220
}
spawn case_whitelist_rule

# no audio source: must not crash, output has 0 audio tracks
case_no_audio() {
    I="$WORKDIR/6/in"
    O="$WORKDIR/6/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_noaudio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "no-audio: no output"
    assert_audio_track_count "$O/test.mkv" 0
}
spawn case_no_audio

# 7.1 copy: channel layout preserved
case_copy_71() {
    I="$WORKDIR/7/in"
    O="$WORKDIR/7/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_71audio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode = "copy"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "7.1 copy: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_audio_channels "$O/test.mkv" 0 8
    assert_audio_codec "$O/test.mkv" 0 flac
}
spawn case_copy_71

# 7.1 encode to opus: aformat filter preserves 7.1 layout
case_encode_71() {
    I="$WORKDIR/8/in"
    O="$WORKDIR/8/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_71audio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "256k"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "7.1 encode: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_audio_channels "$O/test.mkv" 0 8
    assert_audio_codec "$O/test.mkv" 0 opus
}
spawn case_encode_71

# whitelist no match: every track is kept
case_whitelist_no_match() {
    I="$WORKDIR/9/in"
    O="$WORKDIR/9/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_simple.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["fra"]
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "whitelist no match: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_log_contains "[test] the language whitelist [\"fra\"] matched none of the audio tracks (eng) - all of them are kept"
    assert_log_not_contains "left out by the language whitelist"
}
spawn case_whitelist_no_match

# untagged audio track: no language tag, always kept by whitelist
case_untagged() {
    I="$WORKDIR/10/in"
    O="$WORKDIR/10/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_71audio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["fra"]
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "untagged track: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_audio_channels "$O/test.mkv" 0 8
    assert_audio_codec "$O/test.mkv" 0 flac
}
spawn case_untagged

# untagged in MP4: ffprobe reports "und", which still means untagged
case_untagged_mp4() {
    I="$WORKDIR/20/in"
    O="$WORKDIR/20/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_untagged.mp4" "$I/p/test.mp4"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode               = "copy"
language_whitelist = ["fra"]
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "und track: no output"
    assert_audio_track_count "$O/test.mkv" 1
}
spawn case_untagged_mp4

# lossless override: flac source to flac, without the lossy bitrate
case_lossless_override() {
    I="$WORKDIR/11/in"
    O="$WORKDIR/11/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_71audio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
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
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "lossless override: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_audio_channels "$O/test.mkv" 0 8
    assert_audio_codec "$O/test.mkv" 0 flac
    assert_audio_title "$O/test.mkv" 0 "FLAC" # untitled source to marker only
    assert_log_contains "(lossless) -> FLAC"
    assert_log_not_contains "FLAC 128k"
}
spawn case_lossless_override

# lossy default + per-layout bitrate: lossy tracks to opus
case_per_layout() {
    I="$WORKDIR/12/in"
    O="$WORKDIR/12/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_multiaudio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = { mono = "64k", stereo = "128k", default = "96k" }
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "per-layout: no output"
    assert_audio_track_count "$O/test.mkv" 3
    assert_audio_codec "$O/test.mkv" 0 opus
    assert_audio_codec "$O/test.mkv" 1 opus
    assert_audio_codec "$O/test.mkv" 2 opus
    assert_audio_title "$O/test.mkv" 0 "Opus" # untitled source to marker only
    assert_log_contains "track 0: eng aac mono (lossy) -> Opus 64k"
    assert_log_contains "track 2: jpn aac mono (lossy) -> Opus 64k"
}
spawn case_per_layout

# codec_rules beats lossless detection; per-layout 7.1 to opus
case_rule_beats_lossless() {
    I="$WORKDIR/13/in"
    O="$WORKDIR/13/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_71audio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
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
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "rule beats lossless: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_audio_channels "$O/test.mkv" 0 8
    assert_audio_codec "$O/test.mkv" 0 opus
    assert_log_contains "Opus 512k"
}
spawn case_rule_beats_lossless

# track title: copy keeps the source name unchanged
case_title_copy() {
    I="$WORKDIR/14/in"
    O="$WORKDIR/14/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_named_audio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode = "copy"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "title copy: no output"
    assert_audio_codec "$O/test.mkv" 0 ac3
    assert_audio_title "$O/test.mkv" 0 "Deutsch Dolby Digital 5.1"
}
spawn case_title_copy

# track title: encode appends the target codec marker
case_title_encode() {
    I="$WORKDIR/15/in"
    O="$WORKDIR/15/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_named_audio.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = { "5.1" = "320k", default = "192k" }
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "title encode: no output"
    assert_audio_codec "$O/test.mkv" 0 opus
    assert_audio_channels "$O/test.mkv" 0 6
    assert_log_contains "Opus 320k"
    assert_audio_title "$O/test.mkv" 0 "Deutsch Dolby Digital 5.1 (Opus)"
}
spawn case_title_encode

# audio.options reach ffmpeg: FLAC compression 0 against 12
case_flac_options() {
    for level in 0 12; do
        I="$WORKDIR/16-$level/in"
        O="$WORKDIR/16-$level/out"
        mkdir -p "$I/p" "$O"
        cp "$FIXTURES_DIR/pattern.mkv" "$I/p/test.mkv"
        cat >"$I/p/encode.toml" <<EOF
[avet]
video = "copy"
[audio]
mode    = "encode"
codec   = "flac"
options = { compression_level = $level }
EOF
        run_avet "$I" "$O" "$O/test.mkv" 180 || fail "flac level $level: no output"
        assert_audio_codec "$O/test.mkv" 0 flac
        assert_audio_samples_identical "$O/test.mkv" "$FIXTURES_DIR/pattern.mkv" 0
    done
    LOOSE=$(track_bytes "$WORKDIR/16-0/out/test.mkv" a:0)
    TIGHT=$(track_bytes "$WORKDIR/16-12/out/test.mkv" a:0)
    [ "$TIGHT" -lt "$LOOSE" ] ||
        fail "audio.options: compression_level 12 wrote $TIGHT bytes, level 0 wrote $LOOSE"
}
spawn case_flac_options

# BCP 47 tags survive the tracks ffmpeg writes, which keep ISO 639-2 only
case_bcp47() {
    I="$WORKDIR/18/in"
    O="$WORKDIR/18/out"
    mkdir -p "$I/p" "$O"
    mkvmerge -q -o "$I/p/test.mkv" --language 0:en-US --language 1:en-GB --language 2:de-CH \
        --language 3:en-US --language 4:de-AT --language 5:ja-JP "$FIXTURES_DIR/pattern.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "128k"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "BCP 47: no output"
    assert_bcp47_languages "$O/test.mkv" "en-US en-GB de-CH en-US de-AT ja-JP"
}
spawn case_bcp47

# a TS descriptor naming two languages: kept for either, written as the first
case_ts_languages() {
    I="$WORKDIR/21/in"
    O="$WORKDIR/21/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/lang_multi.ts" "$I/p/test.ts"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 50\n[audio]\nlanguage_whitelist = ["deu"]\n[subtitles]\nlanguage_whitelist = ["deu"]\n' \
        >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "TS languages: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_audio_language "$O/test.mkv" 0 ger
    assert_subtitle_track_count "$O/test.mkv" 1
    assert_subtitle_language "$O/test.mkv" 0 ger
}
spawn case_ts_languages

# a video language mkvmerge does not know leaves the video untagged, not the job failed
case_video_language() {
    I="$WORKDIR/22/in"
    O="$WORKDIR/22/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/lang_video.mkv" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 50\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "video language: no output"
    assert_stream_value "$O/test.mkv" v:0 stream_tags=language -
}
spawn case_video_language

# a codec ffmpeg cannot encode fails the file before the video, and the file stays
case_unknown_codec() {
    I="$WORKDIR/17/in"
    O="$WORKDIR/17/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_simple.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "nonexistent"
bitrate = "128k"
EOF
    run_avet_timed "$I" "$O" 60 "has no encoder"
    assert_log_contains "ffmpeg has no encoder 'nonexistent'"
    assert_log_not_contains "scene detection"
    assert_file_not_exists "$O/test.mkv"
    assert_file_exists "$O/.avet_test/.failed"
    assert_file_exists "$I/p/test.mkv"
}
spawn case_unknown_codec

# an encoder ffmpeg refuses stops the job before the video, for an option as for a track
case_refused_codec() {
    I="$WORKDIR/19/in"
    O="$WORKDIR/19/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_simple.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "opus"
bitrate = "128k"
EOF
    run_avet_timed "$I" "$O" 60 "job failed"
    assert_log_contains "experimental codecs are not enabled"
    assert_log_not_contains "scene detection"
    assert_file_exists "$O/.avet_test/.failed"
}
spawn case_refused_codec

case_refused_option() {
    I="$WORKDIR/23/in"
    O="$WORKDIR/23/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_simple.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[audio]
mode    = "encode"
codec   = "flac"
options = { compression_level = 13 }
EOF
    run_avet_timed "$I" "$O" 60 "job failed"
    assert_log_contains "try the audio encoders on the first second"
    assert_log_not_contains "scene detection"
    assert_file_exists "$O/.avet_test/.failed"
}
spawn case_refused_option

# encoding a track with more than 8 channels fails, as ADR-0001 leaves it out
case_refused_channels() { # CODEC
    I="$WORKDIR/24/$1/in"
    O="$WORKDIR/24/$1/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/tones_714.mov" "$I/p/test.mov"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 50\n[audio]\nmode = "encode"\ncodec = "%s"\nbitrate = "256k"\n' "$1" \
        >"$I/p/encode.toml"
    run_avet_timed "$I" "$O" 60 "job failed"
    assert_log_contains 'audio track 0 has 12 channels, and avet encodes tracks with up to 8 channels only: copy it with pcm_s16le = { mode = "copy" } in [audio.codec_rules]'
    assert_log_not_contains "scene detection"
    assert_file_exists "$O/.avet_test/.failed"
    assert_file_not_exists "$O/test.mkv"
}
for codec in flac libopus; do
    spawn case_refused_channels "$codec"
done

# a track that turns from a stereo lead-in to 5.1 keeps all six channels
case_layout_switch() {
    I="$WORKDIR/25/in"
    O="$WORKDIR/25/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/layout_switch.ts" "$I/p/test.ts"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 50\n[audio]\nmode = "encode"\ncodec = "libopus"\nbitrate = "256k"\n' \
        >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "layout switch: no output"
    assert_log_contains "changes its channel layout midway"
    assert_audio_channels "$O/test.mkv" 0 6
    ffmpeg -v error -ss 4 -i "$O/test.mkv" -map 0:a:0 -c copy "$WORKDIR/25/film.mka"
    assert_channel_frequencies "$WORKDIR/25/film.mka" 0 "300 500 700 90 1100 1300"
}
spawn case_layout_switch

# a track ffmpeg tagged with a two-letter language is filtered by the ISO 639-2 code mkvmerge reads
case_two_letter_language() {
    I="$WORKDIR/27/in"
    O="$WORKDIR/27/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -y -hide_banner -loglevel error -i "$FIXTURES_DIR/sdr_multiaudio.mkv" -map 0 -c copy \
        -metadata:s:a:0 language=en -metadata:s:a:1 language=de -metadata:s:a:2 language=fr "$I/p/test.mkv" ||
        fail "could not build the two-letter fixture"
    printf '[avet]\nvideo = "copy"\n[audio]\nlanguage_whitelist = ["deu"]\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "two-letter language: no output"
    assert_audio_track_count "$O/test.mkv" 1
    assert_audio_codec "$O/test.mkv" 0 ac3
}
spawn case_two_letter_language

# a TS descriptor whose first code mkvmerge does not know leaves the track untagged
case_unknown_ts_language() {
    I="$WORKDIR/26/in"
    O="$WORKDIR/26/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/lang_bad.ts" "$I/p/test.ts"
    printf '[avet]\nvideo = "copy"\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "unknown TS language: no output"
    assert_stream_value "$O/test.mkv" a:0 stream_tags=language -
}
spawn case_unknown_ts_language

test_done
