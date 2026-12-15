#!/bin/sh
# Frame geometry: crop, scale, odd sizes, sample aspect ratio, rotation and mirror, checked on content.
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

# crop: exactly the picture, no line off, bars uneven so a mirrored crop shows
case_crop() {
    encode crop pattern_bars.mkv 'crop = true'
    assert_log_contains "auto-crop: detected crop=640:276:0:44"
    assert_frames_match "$O/test.mkv" "$SRC" "crop=640:276:0:44"
}
spawn case_crop

# a container's crop is the picture, and auto-crop looks inside it
case_pixcrop() {
    encode pixcrop pattern_pixcrop.mkv
    assert_log_contains "the container crops the picture to 640x276 at 0,8"
    assert_frames_match "$O/test.mkv" "$SRC"
}
spawn case_pixcrop

case_pixcrop_crop() {
    encode pixcrop_crop pattern_pixcrop.mkv 'crop = true'
    assert_log_contains "auto-crop: detected crop=480:276:72:8"
    assert_frames_match "$O/test.mkv" "$SRC" "crop=480:276:72:0"
}
spawn case_pixcrop_crop

case_pixcrop_odd_crop() {
    encode pixcrop_odd_crop pattern_pixcrop_odd.mkv 'crop = true'
    assert_log_contains "auto-crop: detected crop=480:274:72:8"
    assert_stream_value "$O/test.mkv" v:0 stream=width,height "480 274"
}
spawn case_pixcrop_odd_crop

# an interlaced picture a container crops from row 2 starts two rows further in, never on a hidden row
case_interlaced_pixcrop() {
    I="$WORKDIR/interlaced_pixcrop/in"
    O="$WORKDIR/interlaced_pixcrop/out"
    mkdir -p "$I/p" "$O"
    mkvmerge -q -o "$WORKDIR/interlaced_pixcrop.mkv" --cropping 0:0,2,0,2 "$FIXTURES_DIR/pattern_interlaced.mkv"
    cp "$WORKDIR/interlaced_pixcrop.mkv" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 8\ncrf = 40\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 180 || fail "interlaced_pixcrop: no output"
    assert_log_contains "interlaced, top field first"
    assert_stream_value "$O/test.mkv" v:0 stream=width,height "320 174"
    assert_frames_match "$O/test.mkv" "$WORKDIR/interlaced_pixcrop.mkv" "crop=320:174:0:2,bwdif=mode=send_frame:parity=tff:deint=all"
}
spawn case_interlaced_pixcrop

# interlaced 4:2:2 has no subsampled chroma rows to keep in field order, so its crop starts on the bars' last row
case_interlaced_422_crop() {
    I="$WORKDIR/interlaced_422_crop/in"
    O="$WORKDIR/interlaced_422_crop/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -nostdin -y -hide_banner -loglevel error -f lavfi \
        -i "nullsrc=size=320x204:rate=50,geq=lum=128+60*sin(X/9+N*1.7)+50*cos(Y/7-N*1.1):cb=128+60*sin(X/40+Y/90+N*0.05):cr=128+60*cos(Y/30-X/70-N*0.04),format=yuv422p10le" \
        -frames:v 100 -vf "pad=320:240:0:18:black,tinterlace=mode=interleave_top,setfield=tff" \
        -c:v prores_ks -profile:v 2 -flags +ildct+ilme "$WORKDIR/interlaced_422_crop.mov"
    cp "$WORKDIR/interlaced_422_crop.mov" "$I/p/test.mov"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 8\ncrf = 40\n[avet]\ncrop = true\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 180 || fail "interlaced_422_crop: no output"
    assert_log_contains "auto-crop: detected crop=320:204:0:18"
    assert_log_contains "interlaced, top field first"
    assert_stream_value "$O/test.mkv" v:0 stream=width,height "320 204"
    assert_frames_match "$O/test.mkv" "$WORKDIR/interlaced_422_crop.mov" "crop=320:204:0:18,format=yuv422p10le,bwdif=mode=send_frame:parity=tff:deint=all"
}
spawn case_interlaced_422_crop

# crop, then scale what is left: wider than 16:9, it fills the width of the frame
case_crop_scale() {
    encode crop_scale pattern_bars.mkv 'crop = true\nscale = 180'
    # Downscaled chroma planes cost a few dB, still twice what a shifted frame reaches.
    assert_frames_match "$O/test.mkv" "$SRC" "crop=640:276:0:44,scale=320:138:flags=lanczos" 22
}
spawn case_crop_scale

# scale alone
case_scale() {
    encode scale pattern.mkv 'scale = 90'
    assert_frames_match "$O/test.mkv" "$SRC" "scale=160:90:flags=lanczos" 22
}
spawn case_scale

# an untagged HD source scaled to SD is tagged with the BT.709 its height had
case_untagged_hd() {
    I="$WORKDIR/untagged_hd/in"
    O="$WORKDIR/untagged_hd/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -nostdin -y -hide_banner -loglevel error -f lavfi -i "testsrc2=size=1280x720:rate=24" -frames:v 24 \
        -c:v libx264 -preset ultrafast -pix_fmt yuv420p "$I/p/test.mkv"
    [ "$(stream_value "$I/p/test.mkv" v:0 stream=color_space)" = unknown ] || fail "untagged_hd: the source carries a matrix"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\ncrf = 50\n[avet]\nscale = 360\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 180 || fail "untagged_hd: no output"
    assert_stream_value "$O/test.mkv" v:0 stream=color_space,color_transfer,color_primaries "bt709 bt709 bt709"
}
spawn case_untagged_hd

# an odd frame size loses its last column and row, and nothing else
case_odd() {
    encode odd pattern_odd.mkv
    assert_log_contains "odd frame size 321x181"
    assert_frames_match "$O/test.mkv" "$SRC" "crop=320:180:0:0"
}
spawn case_odd

# anamorphic: the picture stays 16:9 on screen, scaled or not
case_anamorphic() {
    encode anamorphic pattern_anamorphic.mkv
    assert_frames_match "$O/test.mkv" "$SRC"
    assert_stream_value "$O/test.mkv" v:0 stream=sample_aspect_ratio,display_aspect_ratio "64:45 16:9"
}
spawn case_anamorphic

case_anamorphic_scaled() {
    encode anamorphic_scaled pattern_anamorphic.mkv 'scale = 144'
    assert_frames_match "$O/test.mkv" "$SRC" "scale=180:144:flags=lanczos" 22
    assert_stream_value "$O/test.mkv" v:0 stream=width,height,sample_aspect_ratio,display_aspect_ratio "180 144 64:45 16:9"
}
spawn case_anamorphic_scaled

# anamorphic and wider than 16:9 on screen: the frame counts the width a player shows
case_anamorphic_wide_scaled() {
    I="$WORKDIR/anamorphic_wide_scaled/in"
    O="$WORKDIR/anamorphic_wide_scaled/out"
    mkdir -p "$I/p" "$O"
    mkvmerge -q -o "$WORKDIR/anamorphic_bars.mkv" --display-dimensions 0:1280x360 "$FIXTURES_DIR/pattern_bars.mkv"
    cp "$WORKDIR/anamorphic_bars.mkv" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 8\ncrf = 40\n[avet]\ncrop = true\nscale = 180\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 180 || fail "anamorphic_wide_scaled: no output"
    assert_stream_value "$O/test.mkv" v:0 stream=width,height,sample_aspect_ratio "160 70 2:1"
    assert_frames_match "$O/test.mkv" "$WORKDIR/anamorphic_bars.mkv" "crop=640:276:0:44,scale=160:70:flags=lanczos" 22
}
spawn case_anamorphic_wide_scaled

# rotation: a phone video still plays upright
case_rotation() { # DEGREES
    encode "rot$1" "pattern_rot$1.mp4"
    assert_frames_match "$O/test.mkv" "$SRC"
    ROT=$(stream_value "$SRC" v:0 stream_side_data=rotation)
    [ "$ROT" = "-" ] && fail "rot$1: the fixture carries no rotation"
    assert_stream_value "$O/test.mkv" v:0 stream_side_data=rotation "$ROT"
}
for degrees in 90 270; do
    spawn case_rotation "$degrees"
done

# a mirror goes into the pixels, and only the rotation left after it into the roll
case_mirror() { # NAME ROTATION
    encode "$1" "pattern_$1.mp4"
    assert_log_contains "the display matrix mirrors the picture"
    assert_frames_match "$O/test.mkv" "$SRC"
    assert_stream_value "$O/test.mkv" v:0 stream_side_data=rotation "$2"
}
for case in "hflip -" "vflip -" "rot90_hflip -90"; do
    set -- $case
    spawn case_mirror "$1" "$2"
done

# a flip keeps left-sited chroma beside its luma
case_hflip_chroma() {
    I="$WORKDIR/hflip_chroma/in"
    O="$WORKDIR/hflip_chroma/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -nostdin -y -hide_banner -loglevel error -f lavfi -i "testsrc2=size=640x360:rate=24" -frames:v 12 -pix_fmt yuv420p \
        -chroma_sample_location left -c:v libx264 -qp 0 -preset ultrafast "$WORKDIR/left.mp4"
    ffmpeg -nostdin -y -hide_banner -loglevel error -display_hflip -i "$WORKDIR/left.mp4" -c copy "$I/p/test.mp4"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 8\ncrf = 1\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 180 || fail "hflip_chroma: no output"
    UP="scale=iw:ih:in_chroma_loc=left:out_chroma_loc=left:flags=bicubic,format=yuv444p"
    CHROMA=$(ffmpeg -nostdin -hide_banner -noautorotate -i "$O/test.mkv" -noautorotate -i "$WORKDIR/left.mp4" -filter_complex \
        "[0:v:0]$UP,settb=1,setpts=N[a];[1:v:0]$UP,hflip,settb=1,setpts=N[b];[a][b]psnr" -fps_mode passthrough -f null - 2>&1 |
        grep -o 'u:[0-9.]* v:[0-9.]*' | tail -n 1)
    echo "$CHROMA" | awk '{ split($1, u, ":"); split($2, v, ":"); exit !(u[2] >= 33 && v[2] >= 33) }' ||
        fail "hflip_chroma: chroma sits off its luma ($CHROMA dB)"
}
spawn case_hflip_chroma

# video = copy keeps both too
# Each fixture with the property it is here for: expected and actual come from the same
# probe, so an entry the probe stops reporting would compare "-" against "-".
case_copy() { # FIXTURE ENTRY
    fixture="$1"
    entry="$2"
    name="copy_${fixture%%.*}"
    I="$WORKDIR/$name/in"
    O="$WORKDIR/$name/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/$fixture" "$I/p/test.${fixture##*.}"
    printf '[avet]\nvideo = "copy"\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "$name: no output"
    EXPECTED=$(stream_value "$FIXTURES_DIR/$fixture" v:0 "$entry")
    [ "$EXPECTED" = "-" ] && fail "$name: the fixture carries no $entry"
    assert_stream_value "$O/test.mkv" v:0 "$entry" "$EXPECTED"
}
for pair in "pattern_rot90.mp4 stream_side_data=rotation" \
    "pattern_anamorphic.mkv stream=sample_aspect_ratio,display_aspect_ratio"; do
    set -- $pair
    spawn case_copy "$1" "$2"
done

# a stream that turns interlaced after its start is found and deinterlaced
case_late_interlaced() {
    I="$WORKDIR/862/in"
    O="$WORKDIR/862/out"
    mkdir -p "$I/p" "$O"
    PATTERN="geq=lum=128+60*sin(X/9+N*1.7)+50*cos(Y/7-N*1.1):cb=128+60*sin(X/40+Y/9+N*1.3):cr=128+60*cos(Y/7-X/70-N*1.1)"
    ffmpeg -y -hide_banner -loglevel error -f lavfi -i "nullsrc=size=320x180:rate=25,$PATTERN,format=yuv420p" -frames:v 150 \
        -c:v libx264 -qp 8 -preset ultrafast -g 25 -muxdelay 0 "$WORKDIR/862/prog.ts" || fail "late_interlaced: could not build the progressive part"
    ffmpeg -y -hide_banner -loglevel error -f lavfi -i "nullsrc=size=320x180:rate=50,$PATTERN,format=yuv420p" -frames:v 300 \
        -vf "tinterlace=mode=interleave_top,setfield=tff" -c:v libx264 -qp 8 -preset ultrafast -flags +ildct+ilme -x264opts tff=1 -g 25 \
        -muxdelay 0 -output_ts_offset 6.08 "$WORKDIR/862/inter.ts" || fail "late_interlaced: could not build the interlaced part"
    cat "$WORKDIR/862/prog.ts" "$WORKDIR/862/inter.ts" >"$I/p/test.ts"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 11\ncrf = 20\n' >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 240 || fail "late_interlaced: no output"
    assert_log_contains "interlaced, top field first"
    combed=$(ffmpeg -hide_banner -i "$O/test.mkv" -map 0:v:0 -vf "select='gte(n,160)',idet" -f null - 2>&1 |
        grep "Multi frame detection" | tail -n 1 | sed 's/.*TFF: *\([0-9]*\).*/\1/')
    [ "${combed:-0}" -le 10 ] || fail "late_interlaced: idet still finds $combed combed frames in the output"
}
spawn case_late_interlaced

test_done
