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

# 12-bit HDR10: 10-bit output, every static metadata value kept
case_hdr12() {
    encode hdr12 pattern_hdr12.mkv
    assert_log_contains "bit-depth conversion: 12-bit to 10-bit"
    assert_video_pix_fmt "$O/test.mkv" yuv420p10le
    assert_frames_match "$O/test.mkv" "$SRC"
    assert_hdr_static_match "$O/test.mkv" "$SRC"
    assert_stream_value "$O/test.mkv" v:0 stream=color_range,color_space,color_transfer,color_primaries "tv bt2020nc smpte2084 bt2020"
}
spawn case_hdr12

# full range and top-left chroma siting survive, and a downscale keeps the chroma where the source has it
case_fullrange() {
    encode fullrange pattern_fullrange.mkv
    assert_frames_match "$O/test.mkv" "$SRC"
    assert_stream_value "$O/test.mkv" v:0 stream=color_range,color_space,color_transfer,color_primaries,chroma_location "pc bt709 bt709 bt709 topleft"
}
spawn case_fullrange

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

# 4:2:2, 4:4:4, 4:4:0, RGB and gray are brought to 4:2:0 instead of failing
case_chroma() { # SUBSAMPLING
    encode "chroma$1" "pattern_$1.mkv"
    assert_log_contains "chroma conversion"
    assert_frames_match "$O/test.mkv" "$SRC"
    if [ "$1" = 422 ]; then
        assert_video_pix_fmt "$O/test.mkv" yuv420p10le
    else
        assert_video_pix_fmt "$O/test.mkv" yuv420p
        assert_stream_value "$O/test.mkv" v:0 stream=chroma_location center
    fi
}
for sub in 422 444 440; do
    spawn case_chroma "$sub"
done

case_to_yuv() { # FORMAT
    encode "$1" "pattern_$1.mkv"
    assert_frames_match "$O/test.mkv" "$SRC"
    assert_stream_value "$O/test.mkv" v:0 stream=color_range,color_space,chroma_location "tv bt470bg center"
    assert_video_pix_fmt "$O/test.mkv" yuv420p
}
for fmt in rgb gray; do
    spawn case_to_yuv "$fmt"
done

# interlaced, DV, packed 4:2:2 and RGB included: one frame per frame, fields kept apart; flagged alone, left as it is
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

case_interlaced_dv() {
    encode interlaced_dv pattern_dv.avi
    assert_log_contains "interlaced, bottom field first"
    assert_frames_match "$O/test.mkv" "$SRC" "bwdif=mode=send_frame:parity=bff:deint=all" 30
}
spawn case_interlaced_dv

case_interlaced_yuyv() {
    encode interlaced_yuyv pattern_interlaced_yuyv.mkv
    assert_frames_match "$O/test.mkv" "$SRC" "format=yuv422p,bwdif=mode=send_frame:parity=tff:deint=all" 30
}
spawn case_interlaced_yuyv

case_interlaced_bgr0() {
    encode interlaced_bgr0 pattern_interlaced_bgr0.mkv
    assert_log_contains "interlaced, top field first"
    assert_frames_match "$O/test.mkv" "$SRC" "format=yuv444p,bwdif=mode=send_frame:parity=tff:deint=all" 30
}
spawn case_interlaced_bgr0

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
case_down12to8() {
    encode down12to8 pattern_hdr12.mkv 'bit_depth = 8'
    assert_video_pix_fmt "$O/test.mkv" yuv420p
    assert_frames_match "$O/test.mkv" "$SRC" null 26
}
spawn case_down12to8

# the color description stays: SD primaries, full range, HLG, JPEG siting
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
for fixture in color_pal.mkv color_ntsc.mkv color_full8.mkv color_center.avi hlg.mkv; do
    spawn case_color "$fixture"
done

test_done
