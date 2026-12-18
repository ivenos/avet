#!/bin/sh
# Pixel formats and color: bit depth, chroma subsampling, range, siting, HDR static metadata.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)

encode() { # NAME FIXTURE [AVET_LINES]
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    mkdir -p "$I/p" "$O"
    SRC="$FIXTURES_DIR/$2"
    cp "$SRC" "$I/p/test.${2##*.}"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 8\ncrf = 40\n[avet]\n%b\n' "${3:-}" >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 180 || fail "$1: no output"
}

# HDR10: every static metadata value kept
case_hdr_static() {
    encode hdr_static pattern_hdr10.mkv
    assert_video_pix_fmt "$O/test.mkv" yuv420p10le
    assert_frames_match "$O/test.mkv" "$SRC"
    assert_hdr_static_match "$O/test.mkv" "$SRC"
    assert_stream_value "$O/test.mkv" v:0 stream=color_range,color_space,color_transfer,color_primaries "tv bt2020nc smpte2084 bt2020"
}
spawn case_hdr_static

# top-left chroma siting survives, and a downscale keeps the chroma where the source has it
case_topleft() {
    encode topleft pattern_topleft.mkv
    assert_frames_match "$O/test.mkv" "$SRC"
    assert_stream_value "$O/test.mkv" v:0 stream=color_range,color_space,color_transfer,color_primaries,chroma_location "tv bt709 bt709 bt709 topleft"
}
spawn case_topleft

case_scaled_chroma() {
    I="$WORKDIR/scaled_chroma/in"
    O="$WORKDIR/scaled_chroma/out"
    mkdir -p "$I/p" "$O"
    SRC="$FIXTURES_DIR/chroma_edges.mkv"
    cp "$SRC" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 8\ncrf = 1\n[avet]\nscale = 180\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 180 || fail "scaled chroma: no output"
    assert_frames_match "$O/test.mkv" "$SRC" "scale=320:180:flags=lanczos:in_chroma_loc=left:out_chroma_loc=left" 50
    assert_stream_value "$O/test.mkv" v:0 stream=chroma_location left
}
spawn case_scaled_chroma

# what ADR-0001 leaves out fails before the source is indexed, a frame rate FFMS2 counts before the scenes are detected
case_refused() { # FIXTURE MESSAGE [STEP]
    I="$WORKDIR/refused_$1/in"
    O="$WORKDIR/refused_$1/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/$1" "$I/p/test.${1##*.}"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 55\n' >"$I/p/encode.toml"
    run_avet_timed "$I" "$O" 60 "job failed"
    assert_log_contains "$2"
    assert_log_not_contains "${3:-indexing}"
    assert_file_exists "$O/.avet_test/.failed"
    assert_file_not_exists "$O/test.mkv"
}
spawn case_refused pattern_rgb.mkv "the video is RGB"
spawn case_refused pattern_gray.mkv "the video is grayscale"
spawn case_refused color_full8.mkv "the video is full range"
spawn case_refused color_mjpeg.avi "the video is full range"
spawn case_refused color_fcc.mkv "the fcc color matrix"
spawn case_refused color_240m.mkv "the smpte240m color matrix"
spawn case_refused color_log100.mkv "a logarithmic transfer"
spawn case_refused pattern_422.mkv "the video is yuv422p10le"
spawn case_refused pattern_444.mkv "the video is yuv444p"
spawn case_refused pattern_12bit.mkv "the video is yuv420p12le"
spawn case_refused pattern_dv.avi "the video is yuv411p"
spawn case_refused pattern_pixcrop.mkv "the video is cropped by its container"
spawn case_refused pattern_120fps.mkv "frames per second on average, and avet takes up to 60 only" "scene detection"

# interlaced: one frame per frame, fields kept apart; flagged alone, left as it is
case_interlaced() {
    encode interlaced pattern_interlaced.mkv 'keep_temp = true'
    assert_log_contains "interlaced, top field first"
    assert_frames_match "$O/test.mkv" "$SRC" "bwdif=mode=send_frame:parity=tff:deint=all"
    assert_frame_times_match "$O/test.mkv" "$SRC"
    [ "$(cat "$O/.avet_test/interlace.cache" 2>/dev/null)" = tff ] || fail "interlaced: not detected as top field first"
}
spawn case_interlaced

case_interlaced_bff() {
    encode interlaced_bff pattern_interlaced_bff.mkv
    assert_log_contains "interlaced, bottom field first"
    assert_frames_match "$O/test.mkv" "$SRC" "bwdif=mode=send_frame:parity=bff:deint=all"
    assert_frame_times_match "$O/test.mkv" "$SRC"
}
spawn case_interlaced_bff

case_interlaced_scaled() {
    encode interlaced_scaled pattern_interlaced.mkv 'scale = 90'
    # Downscaled chroma costs a few dB, more on arm64.
    assert_frames_match "$O/test.mkv" "$SRC" "bwdif=mode=send_frame:parity=tff:deint=all,scale=160:90:flags=lanczos" 22
}
spawn case_interlaced_scaled

case_flagged() {
    encode flagged pattern_flagged.mkv 'keep_temp = true'
    assert_log_contains "flagged interlaced, but the frames are not"
    assert_frames_match "$O/test.mkv" "$SRC"
    [ "$(cat "$O/.avet_test/interlace.cache" 2>/dev/null)" = progressive ] || fail "flagged: deinterlaced although the frames are progressive"
}
spawn case_flagged

# film frames 90 to 212 with soft telecine between interlaced video: left as they are, in even steps
case_hybrid() {
    encode hybrid pattern_hybrid.mkv
    assert_log_contains "soft telecine in parts of the video"
    assert_log_contains "interlaced, top field first"
    assert_frames_match "$O/test.mkv" "$SRC" "bwdif=mode=send_frame:parity=tff:deint=all:enable='not(between(n,91,213))'"
    steps=$(frame_times "$O/test.mkv" | awk '
        NR > 1 {
            k = NR - 2; d = $1 - p
            if (k >= 90 && k <= 212 ? d < 41 || d > 42.6 : d < 32.8 || d > 34.2) { printf "frame %d lasts %.1f ms", k, d; exit }
        }
        { p = $1 }')
    [ -z "$steps" ] || fail "hybrid: $steps"
}
spawn case_hybrid

# an interlace check that cannot be saved still deinterlaces
case_interlace_cache_dir() {
    mkdir -p "$WORKDIR/interlace_cache_dir/out/.avet_test/interlace.cache"
    encode interlace_cache_dir pattern_interlaced.mkv
    assert_log_contains "could not write interlace cache"
    assert_frames_match "$O/test.mkv" "$SRC" "bwdif=mode=send_frame:parity=tff:deint=all"
}
spawn case_interlace_cache_dir

# bit_depth converts without touching the picture
case_up8to10() {
    encode up8to10 pattern.mkv 'bit_depth = 10'
    assert_video_pix_fmt "$O/test.mkv" yuv420p10le
    assert_frames_match "$O/test.mkv" "$SRC"
}
spawn case_up8to10

# 8-bit chroma, dithered differently by FFMS2 and by the reference conversion.
case_down10to8() {
    encode down10to8 pattern_hdr10.mkv 'bit_depth = 8'
    assert_video_pix_fmt "$O/test.mkv" yuv420p
    assert_frames_match "$O/test.mkv" "$SRC" null 26
}
spawn case_down10to8

# the color description stays: SD primaries, HLG, center siting
case_color() { # FIXTURE
    encode "color_$1" "$1"
    assert_frames_match "$O/test.mkv" "$SRC"
    COLOR=$(stream_value "$SRC" v:0 stream=color_range,color_space,color_transfer,color_primaries,chroma_location)
    case "$COLOR" in
    - | *unknown*unknown*unknown*) fail "$1 carries no color description to keep" ;;
    esac
    assert_stream_value "$O/test.mkv" v:0 stream=color_range,color_space,color_transfer,color_primaries,chroma_location \
        "$COLOR"
}
for fixture in color_pal.mkv color_ntsc.mkv color_center.mkv hlg.mkv; do
    spawn case_color "$fixture"
done

test_done
