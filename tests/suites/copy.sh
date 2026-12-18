#!/bin/sh
# video = copy from every container, checked against the lossless pattern each fixture was made from.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)

MASTER="$FIXTURES_DIR/pattern.mkv"
COPY='[avet]\nvideo = "copy"\n'

run() { # NAME FIXTURE PROFILE
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    mkdir -p "$I/p" "$O"
    SRC="$FIXTURES_DIR/$2"
    cp "$SRC" "$I/p/test.${2##*.}"
    printf '%b' "$3" >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 300 || fail "$1: no output"
}

case_wrap() {
    run copy_wrap gop_wrap.m2ts "$COPY"
    assert_frames_identical "$O/test.mkv" "$SRC"
    assert_av_sync "$O/test.mkv" "$FIXTURES_DIR/long.mkv" 0
    assert_subtitle_events_match "$O/test.mkv" s:0 "$SRC" s:0
}
spawn case_wrap

# the same pictures, still in sync where mkvmerge sets its own time zero
case_container() { # FIXTURE
    run "copy_$1" "$1" "$COPY"
    assert_frames_identical "$O/test.mkv" "$SRC"
    assert_av_sync "$O/test.mkv" "$MASTER" 0
}
for fixture in gop_h264.mp4 gop_h264.flv gop_h264.ts gop_mpeg4.avi; do
    spawn case_container "$fixture"
done

# recordings that start mid-GOP stay in sync, whatever mkvmerge drops before the first key frame
case_mid_gop() { # FIXTURE
    I="$WORKDIR/306-$1/in"
    O="$WORKDIR/306-$1/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -y -hide_banner -loglevel error -i "$FIXTURES_DIR/$1" -map 0 -c copy -f mpegts "$WORKDIR/306-$1/full.ts"
    pos=$(ffprobe -v error -select_streams v:0 -show_entries packet=pos -of csv=p=0 "$WORKDIR/306-$1/full.ts" | sed -n 40p | tr -d ,)
    tail -c +$((pos / 188 * 188 + 1)) "$WORKDIR/306-$1/full.ts" >"$WORKDIR/306-$1/recording.ts"
    cp "$WORKDIR/306-$1/recording.ts" "$I/p/test.ts"
    printf '%b' "$COPY" >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "$1 from mid-GOP: no output"
    assert_av_sync "$O/test.mkv" "$WORKDIR/306-$1/recording.ts" 0
}
for fixture in gop_h264.ts gop_hevc.ts gop_mpeg2.m2ts; do
    spawn case_mid_gop "$fixture"
done

# The frames the edit list hides play in front, with silence under them.
case_cut() {
    run copy_cut gop_cut.mp4 "$COPY"
    assert_av_sync "$O/test.mkv" "$SRC" 0
}
spawn case_cut

# mkvmerge drops MJPEG from MP4
case_uncopyable() { # NUMBER CODEC EXTENSION
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -y -hide_banner -loglevel error -i "$MASTER" -map 0:v -map 0:a:0 -frames:v 24 \
        -c:v "$2" -c:a aac "$I/p/test.$3" || fail "could not build the $2 fixture"
    printf '%b' "$COPY" >"$I/p/encode.toml"
    run_avet_timed "$I" "$O" 60 "job failed"
    assert_log_contains "mkvmerge could not copy the $2 video"
    assert_file_not_exists "$O/test.mkv"
    assert_file_exists "$O/.avet_test/.failed"
    assert_file_exists "$I/p/test.$3"
}
spawn case_uncopyable 300 mjpeg mp4

# a cover picture is not the copied video
case_cover() {
    I="$WORKDIR/303/in"
    O="$WORKDIR/303/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -y -hide_banner -loglevel error -f lavfi -i "color=red:s=64x64" -frames:v 1 "$WORKDIR/303/cover.jpg"
    ffmpeg -y -hide_banner -loglevel error -i "$MASTER" -i "$WORKDIR/303/cover.jpg" -map 0:v -map 0:a:0 -map 1:v -frames:v:0 24 \
        -c:v:0 libx264 -preset ultrafast -c:a aac -c:v:1 copy -disposition:v:1 attached_pic "$I/p/test.mp4" || fail "could not build the cover fixture"
    cp "$I/p/test.mp4" "$WORKDIR/303/source.mp4"
    printf '%b' "$COPY" >"$I/p/encode.toml"
    run_avet "$I" "$O" "$O/test.mkv" 120 || fail "cover: no output"
    assert_frames_identical "$O/test.mkv" "$WORKDIR/303/source.mp4"
    assert_stream_value "$O/test.mkv" v stream=codec_name:stream_disposition=attached_pic "h264 0 mjpeg 1"
}
spawn case_cover

# with no other track the failure still names the video
case_video_only() {
    I="$WORKDIR/304/in"
    O="$WORKDIR/304/out"
    mkdir -p "$I/p" "$O"
    ffmpeg -y -hide_banner -loglevel error -i "$MASTER" -map 0:v -frames:v 24 -c:v mjpeg "$I/p/test.mp4" || fail "could not build the MJPEG fixture"
    printf '%b' "$COPY" >"$I/p/encode.toml"
    run_avet_timed "$I" "$O" 60 "job failed"
    assert_log_contains "mkvmerge could not copy the mjpeg video"
    assert_file_not_exists "$O/test.mkv"
    assert_file_exists "$I/p/test.mp4"
}
spawn case_video_only

test_done
