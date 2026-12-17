#!/bin/sh
# Audio codecs and channel layouts: copied bit for bit, decoded in sync, every channel in place.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)

VIDEO='encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 50\n'
OPUS='[audio]\nmode = "encode"\ncodec = "libopus"\nbitrate = "192k"\n[audio.lossless]\ncodec = "flac"\n'

run() { # NAME FIXTURE AUDIO_LINES
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    mkdir -p "$I/p" "$O"
    SRC="$FIXTURES_DIR/$2"
    cp "$SRC" "$I/p/test.${2##*.}"
    printf '%b%b' "$VIDEO" "${3:-}" >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 300 || fail "$1: no output"
}

# copy: every codec Matroska holds, the same samples at the same time
case_copy() {
    run copy audio_codecs.mkv
    assert_tracks_match "$O/test.mkv" "$SRC" a
    i=0
    for codec in ac3 eac3 dts truehd mp2 mp3 aac alac flac wavpack tta vorbis opus pcm_f32le; do
        assert_audio_codec "$O/test.mkv" "$i" "$codec"
        # mkvmerge drops the padding FFmpeg marks for discarding on the last AC-3, E-AC-3 or DTS frame.
        extra=0
        case $codec in ac3 | eac3) extra=1536 ;; dts) extra=512 ;; esac
        assert_audio_samples_identical "$O/test.mkv" "$SRC" "$i" "$i" "$extra"
        assert_av_sync "$O/test.mkv" "$SRC" "$i"
        i=$((i + 1))
    done
}
spawn case_copy

# decoded: Opus, or FLAC from a lossless source
case_encode() {
    run encode audio_codecs.mkv "$OPUS"
    i=0
    for codec in opus opus opus flac opus opus opus flac flac flac flac opus opus flac; do
        assert_audio_codec "$O/test.mkv" "$i" "$codec"
        [ "$codec" = flac ] && [ "$i" != 13 ] && assert_audio_samples_identical "$O/test.mkv" "$SRC" "$i"
        assert_av_sync "$O/test.mkv" "$SRC" "$i"
        i=$((i + 1))
    done
}
spawn case_encode

case_rate() {
    run rate tone_32k.mkv "$OPUS"
    assert_audio_codec "$O/test.mkv" 0 opus
    assert_channel_frequencies "$O/test.mkv" 0 13000
}
spawn case_rate

# Blu-ray and broadcast: LPCM and SMPTE 302M as PCM, a stream announced but never sent
case_m2ts() {
    run m2ts audio_codecs.m2ts
    assert_log_contains "[test] audio track 2 (ac3) has no sample rate or channel count - skipped"
    assert_log_contains "[test] audio track 3: eng dts "
    assert_audio_track_count "$O/test.mkv" 6
    set -- "0 0 pcm_s24le" "1 1 truehd" "2 3 dts" "3 4 ac3" "4 5 pcm_s24le" "5 6 aac_latm"
    for track; do
        set -- $track
        assert_audio_codec "$O/test.mkv" "$1" "$3"
        assert_audio_samples_identical "$O/test.mkv" "$SRC" "$1" "$2"
        assert_av_sync "$O/test.mkv" "$SRC" "$1" "$2"
    done
}
spawn case_m2ts

# DVB-T2's LATM AAC as plain AAC, in its place before the AC-3, with the video encoded and copied; MPEG-TS has no default flag, so the first video and audio track get it
case_latm() { # MODE
    run "latm_$1" audio_latm.ts "[avet]\nvideo = \"$1\"\n"
    assert_log_contains "copy as AAC"
    assert_stream_value "$O/test.mkv" v:0 stream_disposition=default 1
    assert_stream_value "$O/test.mkv" a stream_disposition=default,forced "1 0 0 0"
    set -- "0 aac ger" "1 ac3 eng"
    for track; do
        set -- $track
        assert_audio_codec "$O/test.mkv" "$1" "$2"
        assert_audio_language "$O/test.mkv" "$1" "$3"
        assert_audio_samples_identical "$O/test.mkv" "$SRC" "$1"
        assert_av_sync "$O/test.mkv" "$SRC" "$1"
    done
}
for mode in encode copy; do
    spawn case_latm "$mode"
done

# LATM AAC stays with the picture behind a DVB subtitle that leads by less than a second, and across a wrap
E="$WORKDIR/600"
mkdir -p "$E"
ffmpeg -y -hide_banner -loglevel error -itsoffset 1.5 -i "$FIXTURES_DIR/pattern.mkv" -i "$FIXTURES_DIR/subs_bitmap.mkv" \
    -map 0:v -map 0:a:0 -map 0:a:0 -map 1:s:0 -c:v copy -c:a:0 aac -c:a:1 ac3 -c:s dvbsub \
    -mpegts_flags latm "$E/sub_lead.ts" || fail "could not build sub_lead.ts"
# mkvmerge keeps the absolute time of a wrap it finds in the 10 MB it probes.
ffmpeg -y -hide_banner -loglevel error -copyts -i "$FIXTURES_DIR/long.mkv" -map 0:v -map 0:a -map 0:a \
    -c:v libx264 -crf 30 -preset ultrafast -c:a:0 aac -c:a:1 ac3 -mpegts_flags latm -output_ts_offset 95378 \
    "$E/wrap.ts" || fail "could not build wrap.ts"
case_taken() { # SOURCE
    I="$E/$1/in"
    O="$E/$1/out"
    mkdir -p "$I/p" "$O"
    cp "$E/$1.ts" "$I/p/test.ts"
    printf '%b' "$VIDEO" >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 300 || fail "taken $1: no output"
    assert_log_contains "copy as AAC"
    assert_audio_codec "$O/test.mkv" 0 aac
    for i in 0 1; do
        assert_av_sync "$O/test.mkv" "$E/$1.ts" "$i"
    done
}
for source in sub_lead wrap; do
    spawn case_taken "$source"
done

# a broadcast track that starts after the part ffmpeg probes is kept
case_late() { # MODE
    run "late_$1" audio_late.ts "[avet]\nvideo = \"$1\"\n"
    assert_log_not_contains "has no sample rate or channel count"
    assert_audio_track_count "$O/test.mkv" 2
    assert_packets_identical "$O/test.mkv" a:0 "$SRC" a:0
    # Without a larger probe, ffmpeg cannot copy the late track out of the source.
    assert_packets_identical "$O/test.mkv" a:1 "$FIXTURES_DIR/audio_late.ac3" a:0
    for i in 0 1; do
        assert_stream_times_match "$O/test.mkv" "a:$i" "$SRC" "a:$i"
    done
}
for mode in encode copy; do
    spawn case_late "$mode"
done

case_late_first() { # MODE
    run "late_first_$1" audio_late_first.ts "[avet]\nvideo = \"$1\"\n"
    assert_audio_track_count "$O/test.mkv" 2
    for i in 0 1; do
        assert_stream_times_match "$O/test.mkv" "a:$i" "$SRC" "a:$i"
    done
}
for mode in encode copy; do
    spawn case_late_first "$mode"
done

# a track that starts four minutes into a recording is kept
case_late4() {
    run late4 audio_late4.ts '[avet]\nvideo = "copy"\n'
    assert_audio_track_count "$O/test.mkv" 2
    assert_packets_identical "$O/test.mkv" a:1 "$FIXTURES_DIR/audio_late.ac3" a:0
    assert_stream_times_match "$O/test.mkv" a:1 "$SRC" a:1
}
spawn case_late4

# LATM AAC that starts late, ahead of the AC-3 in PID order
case_late_latm() { # MODE
    mode=$1
    run "late_latm_$mode" audio_late_latm.ts "[avet]\nvideo = \"$mode\"\n"
    assert_log_contains "[test] audio track 0: eng aac_latm stereo (lossy) -> copy as AAC"
    assert_audio_track_count "$O/test.mkv" 2
    set -- "0 aac eng" "1 ac3 ger"
    for track; do
        set -- $track
        assert_audio_codec "$O/test.mkv" "$1" "$2"
        assert_audio_language "$O/test.mkv" "$1" "$3"
    done
    assert_stream_value "$O/test.mkv" a stream_disposition=default,visual_impaired "1 0 0 1"
    assert_audio_samples_identical "$O/test.mkv" "$FIXTURES_DIR/audio_late_latm.only.ts" 0 0
    assert_packets_identical "$O/test.mkv" a:1 "$SRC" a:0
    # Untyped, the LATM stream lists its PES packets rather than its frames.
    start=$(stream_times "$O/test.mkv" a:0 | head -n 1)
    src_start=$(stream_times "$SRC" 1 | head -n 1)
    awk -v a="$start" -v b="$src_start" 'BEGIN { exit !(a != "" && (a - b) ^ 2 <= 4) }' ||
        fail "late_latm_$mode: the AAC starts $start ms after the first frame, the source's LATM $src_start ms"
    assert_stream_times_match "$O/test.mkv" a:1 "$SRC" a:0
}
for mode in encode copy; do
    spawn case_late_latm "$mode"
done

# LATM AAC that starts 4 minutes in, and one that starts after 5 minutes
case_late_latm4() {
    run late_latm4 audio_late_latm4.ts '[avet]\nvideo = "copy"\n'
    assert_log_contains "[test] audio track 0: eng aac_latm stereo (lossy) -> copy as AAC"
    assert_log_contains "no type found in the first 5 minutes - skipped"
    assert_audio_track_count "$O/test.mkv" 2
    assert_audio_codec "$O/test.mkv" 0 aac
    assert_audio_codec "$O/test.mkv" 1 ac3
    assert_audio_samples_identical "$O/test.mkv" "$FIXTURES_DIR/audio_late_latm.only.ts" 0 0
}
spawn case_late_latm4

case_late_opus() {
    run late_opus audio_late.ts "$OPUS"
    assert_audio_codec "$O/test.mkv" 1 opus
    assert_audio_language "$O/test.mkv" 1 eng
}
spawn case_late_opus

# MP4: AAC and MP3 lose their priming, which Matroska cannot mark, and stay in sync
case_mp4() {
    run mp4 audio_codecs.mp4
    i=0
    for codec in aac aac alac mp3 ac3; do
        assert_audio_codec "$O/test.mkv" "$i" "$codec"
        assert_av_sync "$O/test.mkv" "$SRC" "$i"
        i=$((i + 1))
    done
    # AC-3's 256 priming samples are less than half a frame, which stays in.
    assert_audio_samples_identical "$O/test.mkv" "$SRC" 2
}
spawn case_mp4

case_mp4_encode() {
    run mp4_encode audio_codecs.mp4 "$OPUS"
    for i in 0 1 2 3 4; do
        assert_av_sync "$O/test.mkv" "$SRC" "$i"
    done
}
spawn case_mp4_encode

# Opus: each channel on its own speaker, with silence where the layout has more
case_layouts() {
    run layouts tones_layouts.mov '[audio]\nmode = "encode"\ncodec = "libopus"\nbitrate = "256k"\n'
    set -- "0 300 500 0 90 0 0" \
        "1 300 500 700" \
        "2 300 500 700 0 1100 0 0" \
        "3 300 500 1300 1500" \
        "4 300 500 700 1100 1300" \
        "5 300 500 700 1300 1500" \
        "6 300 500 700 0 1100 1300 1500" \
        "7 300 500 700 90 1100 1300 1500" \
        "8 300 500 700 90 1500 1100 1300" \
        "9 300 500 700 0 1100 1300 1500 1700" \
        "10 300 500 700 0 1500 1100 1300" \
        "13 300 500 0 90 700 0 0"
    for track; do
        assert_channel_frequencies "$O/test.mkv" "${track%% *}" "${track#* }"
    done
    # No Opus layout has front center pairs or a back center next to back left and right.
    assert_audio_channels "$O/test.mkv" 11 8
    assert_audio_channels "$O/test.mkv" 12 8
}
spawn case_layouts

case_layouts_714() { # FIXTURE
    run "layouts_${1%.mov}" "$1" '[audio]\nmode = "encode"\ncodec = "libopus"\nbitrate = "256k"\n'
    assert_channel_frequencies "$O/test.mkv" 0 "300 500 700 90 1100 1900 1300 1500"
}
for fixture in tones_714.mov tones_714_bed.mov; do
    spawn case_layouts_714 "$fixture"
done

case_layouts_flac() {
    run layouts_flac tones_layouts.mov '[audio]\nmode = "encode"\ncodec = "flac"\n'
    i=0
    while [ $i -lt 14 ]; do
        assert_audio_samples_identical "$O/test.mkv" "$SRC" "$i"
        layout=$(stream_value "$SRC" "a:$i" stream=channel_layout)
        [ "$layout" != - ] || fail "layouts: the source reports no layout for track $i"
        assert_stream_value "$O/test.mkv" "a:$i" stream=channel_layout "$layout"
        i=$((i + 1))
    done
}
spawn case_layouts_flac

test_done
