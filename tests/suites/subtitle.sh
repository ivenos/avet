#!/bin/sh
# Tests for subtitle.rs: track selection, strip mode, language whitelist.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)

# copy: all subtitle tracks preserved
case_copy() {
    I="$WORKDIR/1/in"
    O="$WORKDIR/1/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_subtitles.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[subtitles]
mode = "copy"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "copy: no output"
    assert_subtitle_track_count "$O/test.mkv" 2
}
spawn case_copy

# strip: no subtitle tracks in output
case_strip() {
    I="$WORKDIR/2/in"
    O="$WORKDIR/2/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_subtitles.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[subtitles]
mode = "strip"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "strip: no output"
    assert_subtitle_track_count "$O/test.mkv" 0
}
spawn case_strip

# language_whitelist: only matching track kept
case_whitelist() {
    I="$WORKDIR/3/in"
    O="$WORKDIR/3/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_subtitles.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[subtitles]
language_whitelist = ["deu"]
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "whitelist: no output"
    assert_subtitle_track_count "$O/test.mkv" 1
    assert_log_contains "[test] subtitle track 0 (eng) left out by the language whitelist"
    # Counting alone would pass with the English track kept. mkvmerge writes the
    # bibliographic form, so "deu" comes back out as "ger".
    assert_subtitle_language "$O/test.mkv" 0 ger
}
spawn case_whitelist

# whitelist written in the other ISO 639-2 spelling still matches
# The everyday case: feeding an avet output back into the profile that produced it.
case_iso_alias() {
    I="$WORKDIR/7/in"
    O="$WORKDIR/7/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -y -hide_banner -loglevel error -i "$FIXTURES_DIR/sdr_subtitles.mkv" \
        -map 0 -c copy -metadata:s:s:1 language=ger "$I/p/test.mkv" ||
        fail "could not build ger-tagged fixture"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[subtitles]
language_whitelist = ["deu"]
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "iso alias: no output"
    assert_subtitle_track_count "$O/test.mkv" 1
    assert_subtitle_language "$O/test.mkv" 0 ger
}
spawn case_iso_alias

# a subtitle ffmpeg tagged with a two-letter language is filtered by the ISO 639-2 code mkvmerge reads
case_two_letter() {
    I="$WORKDIR/8/in"
    O="$WORKDIR/8/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -y -hide_banner -loglevel error -i "$FIXTURES_DIR/sdr_subtitles.mkv" \
        -map 0 -c copy -metadata:s:s:0 language=en -metadata:s:s:1 language=de "$I/p/test.mkv" ||
        fail "could not build the two-letter fixture"
    printf '[avet]\nvideo = "copy"\n[subtitles]\nlanguage_whitelist = ["deu"]\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "two-letter language: no output"
    assert_subtitle_track_count "$O/test.mkv" 1
    assert_subtitle_language "$O/test.mkv" 0 ger
}
spawn case_two_letter

# source without subtitles + copy: 0 tracks, no error
case_no_subs() {
    I="$WORKDIR/4/in"
    O="$WORKDIR/4/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_simple.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[subtitles]
mode = "copy"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "no-sub source: no output"
    assert_subtitle_track_count "$O/test.mkv" 0
}
spawn case_no_subs

# whitelist with no matching language: 0 subtitle tracks
case_whitelist_no_match() {
    I="$WORKDIR/5/in"
    O="$WORKDIR/5/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_subtitles.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[subtitles]
language_whitelist = ["fra"]
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "sub whitelist no match: no output"
    assert_subtitle_track_count "$O/test.mkv" 0
    assert_log_contains "[test] the language whitelist [\"fra\"] matched none of the subtitle tracks (eng, "
}
spawn case_whitelist_no_match

# default (no [subtitles] section): all subtitle tracks preserved
case_default() {
    I="$WORKDIR/6/in"
    O="$WORKDIR/6/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_subtitles.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "sub default: no output"
    assert_subtitle_track_count "$O/test.mkv" 2
}
spawn case_default

run_subs() { # NAME FIXTURE [SUBTITLE_LINES]
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    mkdir -p "$I/p" "$O"
    SRC="$FIXTURES_DIR/$2"
    cp "$SRC" "$I/p/test.${2##*.}"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 50\n%b' "${3:-}" >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "$1: no output"
}

# bitmap and timed text from every container: the same tracks, shown at the same time
case_bitmap() {
    run_subs bitmap subs_bitmap.mkv
    assert_subtitle_track_count "$O/test.mkv" 3
    assert_tracks_match "$O/test.mkv" "$SRC" s
    for i in 0 1 2; do
        assert_subtitle_events_match "$O/test.mkv" "s:$i" "$SRC" "s:$i"
    done
}
spawn case_bitmap

case_container() { # FIXTURE
    run_subs "$1" "$1"
    assert_subtitle_track_count "$O/test.mkv" 2
    [ "$1" = subs_text.mp4 ] || assert_tracks_match "$O/test.mkv" "$SRC" s
    for i in 0 1; do
        assert_subtitle_events_match "$O/test.mkv" "s:$i" "$SRC" "s:$i"
    done
    if [ "$1" = subs_text.mp4 ]; then
        assert_subtitle_language "$O/test.mkv" 0 eng
        assert_subtitle_language "$O/test.mkv" 1 ger
        assert_stream_value "$O/test.mkv" s stream=codec_name "subrip subrip"
    fi
}
for fixture in subs_bitmap.m2ts subs_dvb.ts subs_text.mp4; do
    spawn case_container "$fixture"
done

case_whitelist_dvb() {
    run_subs whitelist_dvb subs_dvb.ts '[subtitles]\nlanguage_whitelist = ["deu"]\n'
    assert_subtitle_track_count "$O/test.mkv" 1
    assert_subtitle_language "$O/test.mkv" 0 ger
    assert_subtitle_events_match "$O/test.mkv" s:0 "$SRC" s:0
}
spawn case_whitelist_dvb

# a TTML track Matroska cannot hold goes, and the whitelist still picks the right track
case_ttml() {
    run_subs ttml subs_ttml.mp4 '[subtitles]\nlanguage_whitelist = ["eng"]\n'
    assert_log_contains "(ttml) cannot be stored in Matroska - skipped"
    assert_subtitle_track_count "$O/test.mkv" 1
    assert_subtitle_language "$O/test.mkv" 0 eng
    assert_subtitle_events_match "$O/test.mkv" s:0 "$SRC" s:1
}
spawn case_ttml

case_ttml_ger() {
    run_subs ttml_ger subs_ttml.mp4 '[subtitles]\nlanguage_whitelist = ["deu"]\n'
    assert_subtitle_track_count "$O/test.mkv" 0
    assert_log_contains "cannot be stored in Matroska"
    assert_log_not_contains "matched none"
}
spawn case_ttml_ger

test_done
