#!/bin/sh
# Track titles from templates, provenance tags, avet retitle and what avet.strip leaves out.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)
FF="ffmpeg -nostdin -y -hide_banner -loglevel error"

# AC-3 5.1 to encode, AAC flagged by its title to copy, and SRT that is forced, SDH and neither
SOURCE="$WORKDIR/source.mkv"
$FF -i "$FIXTURES_DIR/sdr_named_audio.mkv" -i "$FIXTURES_DIR/sdr_subtitles.mkv" \
    -map 0:v -map 0:a -map 1:a -map 1:s:0 -map 1:s:1 -map 1:s:0 -c copy \
    -metadata:s:a:1 "title=Director's commentary" -metadata:s:s:0 title=English -metadata:s:s:2 title=Plain \
    -disposition:s:0 forced -disposition:s:1 hearing_impaired -disposition:s:2 0 "$SOURCE" || {
        fail "could not build the source"
        test_done
    }
VERSION=$(docker run --rm "$TEST_IMAGE" --version)
SVT=$(tool SvtAv1EncApp --version | head -n 1 | sed 's/ (release)$//')

# templates name every track and provenance tags only what avet encodes
case_templates() {
    I="$WORKDIR/1/in"
    O="$WORKDIR/1/out"
    mkdir -p "$I/p" "$O"
    cp "$SOURCE" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
crf    = 50
[avet]
keyint     = true
provenance = true
[audio]
mode    = "encode"
codec   = "libopus"
bitrate = "320k"
title   = "{format} {channels} ({codec}, {flags})"
[audio.codec_rules]
aac = { mode = "copy" }
[subtitles]
title = "{format} ({flags})"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "templates and provenance: no output"
    assert_stream_value "$O/test.mkv" a:0 stream_tags=title "Dolby Digital 5.1 (Opus)"
    assert_stream_value "$O/test.mkv" a:1 stream_tags=title "AAC 1.0 (Commentary)"
    assert_stream_value "$O/test.mkv" s:0 stream_tags=title "SRT (Forced)"
    assert_stream_value "$O/test.mkv" s:1 stream_tags=title "SRT (SDH)"
    assert_stream_value "$O/test.mkv" s:2 stream_tags=title "SRT"
    assert_stream_value "$O/test.mkv" v:0 stream_tags=ENCODER "$VERSION, $SVT"
    assert_stream_value "$O/test.mkv" v:0 stream_tags=ENCODER_SETTINGS "crf=50 / preset=12 / chroma-sample-position=1 / input-depth=8 / keyint=5s / crop=none / scale=none"
    assert_stream_value "$O/test.mkv" v:0 stream_tags=SOURCE "H.264 Constrained Baseline 8 bit, 640x360, 24 fps, SDR / test.mkv"
    assert_stream_value "$O/test.mkv" v:0 stream_tags=QUALITY -
    OPUS=$(stream_value "$O/test.mkv" a:0 stream_tags=ENCODER)
    case $OPUS in
    "$VERSION, libopus 1."*) ;;
    *) fail "templates and provenance: the Opus track's ENCODER is $OPUS" ;;
    esac
    assert_stream_value "$O/test.mkv" a:0 stream_tags=ENCODER_SETTINGS "320 kb/s / 5.1"
    assert_stream_value "$O/test.mkv" a:0 stream_tags=SOURCE "AC3 5.1, 448 kb/s, 48 kHz / test.mkv"
    assert_stream_value "$O/test.mkv" a:1 stream_tags=ENCODER -
    assert_stream_value "$O/test.mkv" a:1 stream_tags=SOURCE -
    assert_stream_value "$O/test.mkv" s:0 stream_tags=ENCODER -
}
spawn case_templates

# copy mode names the tracks it copies, and a template that comes out empty removes the title
case_copy_mode() {
    I="$WORKDIR/2/in"
    O="$WORKDIR/2/out"
    mkdir -p "$I/p" "$O"
    cp "$SOURCE" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
[avet]
video      = "copy"
provenance = true
[audio]
title = "{format} {channels} ({codec})"
[subtitles]
title = "{flags}"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "copy mode titles: no output"
    assert_stream_value "$O/test.mkv" a:0 stream_tags=title "Dolby Digital 5.1"
    assert_stream_value "$O/test.mkv" a:1 stream_tags=title "AAC 1.0"
    assert_stream_value "$O/test.mkv" s:0 stream_tags=title "Forced"
    assert_stream_value "$O/test.mkv" s:1 stream_tags=title "SDH"
    assert_stream_value "$O/test.mkv" s:2 stream_tags=title -
    assert_stream_value "$O/test.mkv" v:0 stream_tags=ENCODER -
    assert_stream_value "$O/test.mkv" a:0 stream_tags=ENCODER -
}
spawn case_copy_mode

# bitmap subtitles are named by the format written
case_bitmap() {
    I="$WORKDIR/3/in"
    O="$WORKDIR/3/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/subs_bitmap.mkv" "$I/p/test.mkv"
    printf '[avet]\nvideo = "copy"\n[subtitles]\ntitle = "{format} ({flags})"\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "bitmap subtitle titles: no output"
    assert_stream_value "$O/test.mkv" s:0 stream_tags=title "PGS"
    assert_stream_value "$O/test.mkv" s:1 stream_tags=title "PGS (Forced)"
    assert_stream_value "$O/test.mkv" s:2 stream_tags=title "VobSub"
}
spawn case_bitmap

# LATM AAC that mkvmerge takes from the transport stream is named as well
case_latm() {
    I="$WORKDIR/4/in"
    O="$WORKDIR/4/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/audio_latm.ts" "$I/p/test.ts"
    printf '[avet]\nvideo = "copy"\n[audio]\ntitle = "{format} {channels} ({codec})"\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "LATM titles: no output"
    assert_log_contains "copy as AAC"
    assert_stream_value "$O/test.mkv" a:0 stream_tags=title "AAC 2.0"
    assert_stream_value "$O/test.mkv" a:1 stream_tags=title "Dolby Digital 2.0"
}
spawn case_latm

# a track the encoder mixes down is logged and named by both layouts, tagged and given its bitrate by the one written, and retitled alike
case_mixdown() {
    I="$WORKDIR/7/in"
    O="$WORKDIR/7/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/tones_71.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
[avet]
video      = "copy"
provenance = true
[audio]
mode    = "encode"
codec   = "eac3"
bitrate = { "5.1" = "448k", "7.1" = "768k" }
title   = "{format} {channels} ({codec} {codec_channels}, {flags})"
EOF
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "mixdown titles: no output"
    assert_audio_codec "$O/test.mkv" 0 eac3
    assert_stream_value "$O/test.mkv" a:0 stream=channels 6
    assert_log_contains "flac 7.1 (lossless) -> E-AC-3 448k as 5.1"
    assert_stream_value "$O/test.mkv" a:0 stream_tags=title "FLAC 7.1 (E-AC-3 5.1)"
    assert_stream_value "$O/test.mkv" a:0 stream_tags=ENCODER_SETTINGS "448 kb/s / 5.1"
    SOURCE_TAG=$(stream_value "$O/test.mkv" a:0 stream_tags=SOURCE)
    case $SOURCE_TAG in
    "FLAC 7.1, "*" / test.mkv") ;;
    *) fail "mixdown titles: the SOURCE tag is $SOURCE_TAG" ;;
    esac
    again=$(docker run --rm --label "avet-test-tools=${AVET_TEST_RUN:-$$}" --user "$(id -u):$(id -g)" \
        -v "$O:/data:z" "$TEST_IMAGE" retitle /data) || fail "mixdown titles: retitle exit code $?"
    [ -z "$again" ] || fail "mixdown titles: retitle lists changes: $again"
}
spawn case_mixdown

# retitle lists what it would change, writes it with --apply, and goes on past a broken file
case_retitle() {
    R="$WORKDIR/5/data"
    mkdir -p "$R/sub" "$R/.avet_old" "$R/profile"
    $FF -i "$FIXTURES_DIR/sdr_named_audio.mkv" -i "$FIXTURES_DIR/sdr_subtitles.mkv" \
        -map 0:v -map 0:a -map 1:a -map 1:s:0 -c:v copy -c:s copy \
        -filter:a:0 aformat=channel_layouts=5.1 -c:a:0 libopus -mapping_family:a:0 1 -b:a:0 256k -c:a:1 libopus -b:a:1 64k \
        -metadata:s:a:0 "title=Deutsch Dolby Digital 5.1 (Opus)" -metadata:s:a:1 title=Opus -disposition:a:0 comment -disposition:s:0 forced "$R/a.mkv" ||
        fail "retitle: could not build a.mkv"
    cp "$R/a.mkv" "$R/.avet_old/a.mkv"
    cp "$FIXTURES_DIR/sdr_named_audio.mkv" "$R/sub/c.mkv"
    printf 'not a video\n' >"$R/bad.mkv"
    printf 'notes\n' >"$R/notes.txt"
    printf 'encoder = "svt-av1"\n[subtitles]\ntitle = "{flags}"\n' >"$R/profile/encode.toml"
    retitle() {
        docker run --rm --label "avet-test-tools=${AVET_TEST_RUN:-$$}" --user "$(id -u):$(id -g)" \
            -v "$R:/data:z" "$TEST_IMAGE" retitle "$@" 2>"$WORKDIR/5/stderr"
    }
    expected='/data/a.mkv
  audio track 0: "Deutsch Dolby Digital 5.1 (Opus)" -> "Dolby Digital 5.1 (Opus, Commentary)"
  audio track 1: "Opus" -> "Opus 1.0"
  subtitle track 0: no title -> "SRT (Forced)"
/data/sub/c.mkv
  audio track 0: "Deutsch Dolby Digital 5.1" -> "Dolby Digital 5.1"'
    listed=$(retitle /data) && fail "retitle: exit code 0 although bad.mkv could not be read"
    [ "$listed" = "$expected" ] || fail "retitle: listed
$listed
expected
$expected"
    grep -q '^/data/bad.mkv: ' "$WORKDIR/5/stderr" || fail "retitle: bad.mkv is not reported: $(cat "$WORKDIR/5/stderr")"
    assert_stream_value "$R/a.mkv" a:0 stream_tags=title "Deutsch Dolby Digital 5.1 (Opus)"
    applied=$(retitle --apply /data) && fail "retitle --apply: exit code 0 although bad.mkv could not be read"
    [ "$applied" = "$expected" ] || fail "retitle --apply: listed
$applied"
    assert_stream_value "$R/a.mkv" a:0 stream_tags=title "Dolby Digital 5.1 (Opus, Commentary)"
    assert_stream_value "$R/a.mkv" a:1 stream_tags=title "Opus 1.0"
    assert_stream_value "$R/a.mkv" s:0 stream_tags=title "SRT (Forced)"
    assert_stream_value "$R/sub/c.mkv" a:0 stream_tags=title "Dolby Digital 5.1"
    assert_stream_value "$R/.avet_old/a.mkv" a:0 stream_tags=title "Deutsch Dolby Digital 5.1 (Opus)"
    assert_frames_identical "$R/sub/c.mkv" "$FIXTURES_DIR/sdr_named_audio.mkv"
    again=$(retitle /data/a.mkv /data/sub) || fail "retitle: exit code $? on files it can read"
    [ -z "$again" ] || fail "retitle: a second run lists changes: $again"
    profiled=$(retitle --profile /data/profile --apply /data/a.mkv) || fail "retitle --profile: exit code $?"
    [ "$profiled" = '/data/a.mkv
  subtitle track 0: "SRT (Forced)" -> "Forced"' ] || fail "retitle --profile: listed $profiled"
    assert_stream_value "$R/a.mkv" a:0 stream_tags=title "Dolby Digital 5.1 (Opus, Commentary)"
    assert_stream_value "$R/a.mkv" s:0 stream_tags=title "Forced"
}
spawn case_retitle

# retitle --apply writes a relative path that starts with @, which mkvpropedit would read as a file of options
case_retitle_at() {
    R="$WORKDIR/6"
    mkdir -p "$R"
    cp "$FIXTURES_DIR/sdr_named_audio.mkv" "$R/@film.mkv"
    docker run --rm --label "avet-test-tools=${AVET_TEST_RUN:-$$}" --user "$(id -u):$(id -g)" \
        -v "$R:/data:z" -w /data "$TEST_IMAGE" retitle --apply @film.mkv >/dev/null ||
        fail "retitle @film.mkv: exit code $?"
    assert_stream_value "$R/@film.mkv" a:0 stream_tags=title "Dolby Digital 5.1"
}
spawn case_retitle_at

# retitle --apply leaves a file alone on a disk too full to write its track headers anew
case_retitle_full_disk() {
    out=$(docker run --rm --label "avet-test-tools=${AVET_TEST_RUN:-$$}" --user "$(id -u):$(id -g)" \
        --tmpfs "/data:size=2m,uid=$(id -u),gid=$(id -g)" --entrypoint sh "$TEST_IMAGE" -c '
        cd /tmp
        FF="ffmpeg -nostdin -hide_banner -loglevel error"
        $FF -f lavfi -i testsrc2=size=64x36:rate=25 -f lavfi -i sine -t 1 -c:v libx264 \
            -filter:a aformat=channel_layouts=5.1 -c:a eac3 v.mkv || exit 9
        printf "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n" >s.ass
        i=0
        while [ $i -lt 40 ]; do
            printf "Style: Sign%02d,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n" $i >>s.ass
            i=$((i + 1))
        done
        printf "\n[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:00.10,0:00:00.50,Sign00,Hi\n" >>s.ass
        $FF -i v.mkv -i s.ass -i s.ass -map 0 -map 1 -map 2 -c copy -disposition:s:1 forced /data/a.mkv || exit 9
        md5sum </data/a.mkv >before
        cat /dev/zero >/data/fill 2>/dev/null
        avet retitle --apply /data/a.mkv >/dev/null 2>&1 && echo "exit code 0"
        md5sum </data/a.mkv | cmp -s - before || echo "the file changed"
        rm /data/fill
        ffprobe -v error -show_entries stream=index -of csv=p=0 /data/a.mkv | wc -l' 2>&1)
    [ "$out" = 4 ] || fail "retitle on a full disk: $out"
}
spawn case_retitle_full_disk

# The file's title, whether it has global tags and the names of its attachments, sorted.
extras() {
    {
        mkvmerge -J "$1" | sed -n 's/^ *"title": "\(.*\)",\{0,1\}$/title \1/p'
        mkvmerge -i "$1" | sed -n "s/^Global tags: .*/global tags/p; s/^Attachment ID [0-9]*: .*file name '\(.*\)'$/attachment \1/p"
    } | sort | tr '\n' ' ' | sed 's/ *$//'
}

# a title, global tags, the font of the ASS track, a cover and a text file, in Matroska and MP4
S="$WORKDIR/8"
mkdir -p "$S"
printf '<?xml version="1.0"?>\n<Tags><Tag><Targets><TargetTypeValue>50</TargetTypeValue></Targets><Simple><Name>COMMENT</Name><String>Release notes</String></Simple></Tag></Tags>\n' >"$S/tags.xml"
printf 'Release notes\n' >"$S/release.nfo"
{
    $FF -f lavfi -i color=red:s=64x64 -frames:v 1 "$S/cover.jpg" &&
        mkvmerge -q -o "$S/source.mkv" --title "Source Title" --global-tags "$S/tags.xml" \
            --attachment-mime-type image/jpeg --attach-file "$S/cover.jpg" \
            --attachment-mime-type text/plain --attach-file "$S/release.nfo" "$FIXTURES_DIR/pattern.mkv" &&
        $FF -i "$FIXTURES_DIR/gop_h264.mp4" -i "$S/cover.jpg" -map 0:v -map 0:a -map 1 -c copy \
            -disposition:v:1 attached_pic -metadata title="Source Title" -metadata comment="Release notes" "$S/source.mp4"
} || fail "could not build the strip sources"
[ "$(extras "$S/source.mkv")" = "attachment cover.jpg attachment font.ttf attachment release.nfo global tags title Source Title" ] ||
    fail "the strip source has [$(extras "$S/source.mkv")]"
[ "$(extras "$S/source.mp4")" = "attachment cover.jpg global tags title Source Title" ] ||
    fail "the MP4 strip source has [$(extras "$S/source.mp4")]"

strip_run() { # NAME SOURCE PROFILE
    I="$S/$1/in"
    O="$S/$1/out"
    mkdir -p "$I/p" "$O"
    cp "$2" "$I/p/test.${2##*.}"
    printf '%b' "$3" >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "strip $1: no output"
}

# strip leaves out the title, the global tags and every attachment but the font of the ASS track, and avet's own tags stay
case_strip() {
    strip_run encode "$S/source.mkv" 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nprovenance = true\nstrip = ["title", "tags", "attachments"]\n'
    [ "$(extras "$O/test.mkv")" = "attachment font.ttf" ] || fail "strip: the output has [$(extras "$O/test.mkv")]"
    assert_stream_value "$O/test.mkv" v:0 stream_tags=ENCODER "$VERSION, $SVT"
}
spawn case_strip

# without an ASS track the font goes as well, and what strip doesn't name stays
case_strip_attachments() {
    strip_run copy "$S/source.mkv" '[avet]\nvideo = "copy"\nstrip = ["attachments"]\n[subtitles]\nlanguage_whitelist = ["eng"]\n'
    [ "$(extras "$O/test.mkv")" = "global tags title Source Title" ] || fail "strip attachments: the output has [$(extras "$O/test.mkv")]"
}
spawn case_strip_attachments

# the title, the metadata and the cover of an MP4
case_strip_mp4() {
    strip_run mp4 "$S/source.mp4" '[avet]\nvideo = "copy"\nstrip = ["title", "tags", "attachments"]\n'
    [ -z "$(extras "$O/test.mkv")" ] || fail "strip MP4: the output has [$(extras "$O/test.mkv")]"
}
spawn case_strip_mp4

test_done
