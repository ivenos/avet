#!/bin/sh
# The assertions themselves: each has to catch a deliberately broken file and pass the
# intact one, or a green run proves nothing.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)

SRC="$FIXTURES_DIR/pattern.mkv"
W="$WORKDIR"
FF="ffmpeg -nostdin -y -hide_banner -loglevel error"

expect_fail() { # DESCRIPTION ASSERTION...
    local desc="$1" fails="$_FAIL" errors="$_ERRORS" caught
    shift
    _FAIL=0
    _ERRORS=""
    "$@"
    caught="$_FAIL"
    _FAIL="$fails"
    _ERRORS="$errors"
    [ "$caught" -eq 1 ] || fail "selftest: $desc went unnoticed"
}

expect_pass() { # DESCRIPTION ASSERTION...
    local desc="$1" fails="$_FAIL" errors="$_ERRORS" caught report
    shift
    _FAIL=0
    _ERRORS=""
    "$@"
    caught="$_FAIL"
    report="$_ERRORS"
    _FAIL="$fails"
    _ERRORS="$errors"
    [ "$caught" -eq 0 ] || fail "selftest: $desc failed on intact input: $report"
}

X264="-c:v libx264 -qp 0 -preset ultrafast"

# A broken variant that was never written would make its expect_fail pass for nothing.
need() {
    for f in "$@"; do
        [ -s "$f" ] || {
            fail "selftest: could not build $f"
            test_done
        }
    done
}

# frames: swapped, shifted and mis-cropped pictures
$FF -i "$SRC" -map 0:v -vf "shuffleframes=0 1 2 3 5 4" $X264 "$W/swapped.mkv"
$FF -i "$SRC" -map 0:v -vf "trim=start_frame=1,setpts=PTS-STARTPTS,tpad=stop=1:stop_mode=clone" $X264 "$W/shifted.mkv"
$FF -i "$FIXTURES_DIR/pattern_bars.mkv" -vf "crop=640:276:0:46" $X264 "$W/crop46.mkv"
need "$W/swapped.mkv" "$W/shifted.mkv" "$W/crop46.mkv"
expect_pass "identical frames" assert_frames_match "$SRC" "$SRC"
expect_fail "two swapped frames" assert_frames_match "$W/swapped.mkv" "$SRC"
expect_fail "every frame one late" assert_frames_match "$W/shifted.mkv" "$SRC"
expect_fail "a crop two lines low" assert_frames_match "$W/crop46.mkv" "$FIXTURES_DIR/pattern_bars.mkv" "crop=640:276:0:44"
expect_pass "the right crop" assert_frames_match "$W/crop46.mkv" "$FIXTURES_DIR/pattern_bars.mkv" "crop=640:276:0:46"
expect_fail "another frame count" assert_frames_match "$FIXTURES_DIR/pattern_vfr.mkv" "$SRC"

# frame times: one frame five milliseconds late
{
    echo "# timestamp format v2"
    i=0
    while [ $i -lt 240 ]; do
        if [ $i -eq 100 ]; then echo "$((i * 1000 / 24 + 5))"; else echo "$((i * 1000 / 24))"; fi
        i=$((i + 1))
    done
} >"$W/late.txt"
mkvmerge -q -o "$W/late.mkv" --timestamps "0:$W/late.txt" "$SRC"
need "$W/late.mkv"
expect_pass "unchanged frame times" assert_frame_times_match "$SRC" "$SRC"
expect_fail "one late frame" assert_frame_times_match "$W/late.mkv" "$SRC"

# sync, packets, stream times, tracks, chapters, attachments
mkvmerge -q -o "$W/audio40.mkv" --sync 1:40 "$SRC"
mkvmerge -q -o "$W/audio15.mkv" --sync 1:15 "$SRC"
mkvmerge -q -o "$W/sub100.mkv" --sync 3:100 "$SRC"
mkvmerge -q -o "$W/sub3.mkv" --sync 3:3 "$SRC"
mkvmerge -q -o "$W/chapters50.mkv" --chapter-sync 50 "$SRC"
mkvmerge -q -o "$W/chapters3.mkv" --chapter-sync 3 "$SRC"
mkvmerge -q -o "$W/nochapters.mkv" --no-chapters "$SRC"
mkvmerge -q -o "$W/flag.mkv" --default-track-flag 1:no "$SRC"
head -c 4096 /dev/zero >"$W/font.ttf"
mkvmerge -q -o "$W/attachment.mkv" --no-attachments "$SRC" --attachment-mime-type font/ttf --attach-file "$W/font.ttf"
$FF -i "$SRC" -map 0 -c copy -c:a:0 flac -compression_level 0 "$W/reflac.mkv"
$FF -i "$SRC" -map 0 -c copy -c:a:0 flac -filter:a:0 volume=0.99 "$W/quieter.mkv"
need "$W/audio40.mkv" "$W/audio15.mkv" "$W/sub100.mkv" "$W/sub3.mkv" "$W/chapters50.mkv" "$W/chapters3.mkv" \
    "$W/nochapters.mkv" "$W/flag.mkv" "$W/attachment.mkv" "$W/reflac.mkv" "$W/quieter.mkv"
expect_pass "audio in sync" assert_av_sync "$SRC" "$SRC" 0
expect_fail "audio 40 ms late" assert_av_sync "$W/audio40.mkv" "$SRC" 0
expect_fail "audio 15 ms late" assert_av_sync "$W/audio15.mkv" "$SRC" 0
expect_pass "identical packets" assert_packets_identical "$SRC" a:0 "$SRC" a:0
expect_fail "re-encoded packets" assert_packets_identical "$W/reflac.mkv" a:0 "$SRC" a:0
expect_pass "same samples" assert_audio_samples_identical "$W/reflac.mkv" "$SRC" 0
expect_fail "quieter samples" assert_audio_samples_identical "$W/quieter.mkv" "$SRC" 0
expect_pass "subtitles on time" assert_stream_times_match "$SRC" s:0 "$SRC" s:0
expect_fail "subtitles 100 ms late" assert_stream_times_match "$W/sub100.mkv" s:0 "$SRC" s:0
expect_fail "subtitles 3 ms late" assert_stream_times_match "$W/sub3.mkv" s:0 "$SRC" s:0
expect_pass "same tracks" assert_tracks_match "$SRC" "$SRC" a
expect_fail "a lost default flag" assert_tracks_match "$W/flag.mkv" "$SRC" a
expect_pass "same chapters" assert_chapters_match "$SRC" "$SRC"
expect_fail "chapters 50 ms late" assert_chapters_match "$W/chapters50.mkv" "$SRC"
expect_fail "chapters 3 ms late" assert_chapters_match "$W/chapters3.mkv" "$SRC"
expect_fail "no chapters" assert_chapters_match "$W/nochapters.mkv" "$SRC"
chapters() { # FILE LAST_TITLE
    printf 'CHAPTER01=00:00:00.000\nCHAPTER01NAME=Opening\nCHAPTER02=00:00:03.500\nCHAPTER02NAME=Middle\nCHAPTER03=00:00:07.250\nCHAPTER03NAME=%s\n' "$2" >"$W/$1.txt"
    mkvmerge -q -o "$W/$1.mkv" --no-chapters --chapters "$W/$1.txt" "$SRC"
    need "$W/$1.mkv"
}
chapters retitled "The Finish"
chapters comma_one "Act One, Scene One"
chapters comma_two "Act One, Scene Two"
expect_pass "the same chapters again" assert_chapters_match "$W/comma_one.mkv" "$W/comma_one.mkv"
expect_fail "another second word in a title" assert_chapters_match "$W/retitled.mkv" "$SRC"
expect_fail "a title differing after a comma" assert_chapters_match "$W/comma_two.mkv" "$W/comma_one.mkv"
expect_pass "same attachments" assert_attachments_match "$SRC" "$SRC"
expect_fail "a changed attachment" assert_attachments_match "$W/attachment.mkv" "$SRC"

# a corrupted stream, a swapped channel, changed bytes
cp "$SRC" "$W/corrupt.mkv"
# A single block of random bytes still decodes cleanly about once in 200 runs.
corrupt_size=$(stat -c %s "$W/corrupt.mkv")
for part in 1 2 3; do
    dd if=/dev/urandom of="$W/corrupt.mkv" bs=1 seek=$((corrupt_size * part / 4)) \
        count=4096 conv=notrunc 2>/dev/null
done
$FF -i "$FIXTURES_DIR/tones_71.mkv" -map 0 -c:v copy -c:a flac -af "pan=7.1|FL=FR|FR=FL|FC=FC|LFE=LFE|BL=BL|BR=BR|SL=SL|SR=SR" "$W/swapped_lr.mkv"
need "$W/corrupt.mkv" "$W/swapped_lr.mkv"
expect_pass "a clean decode" assert_decodes_cleanly "$SRC"
expect_fail "corrupted packets" assert_decodes_cleanly "$W/corrupt.mkv"
expect_pass "channels in place" assert_channel_frequencies "$FIXTURES_DIR/tones_71.mkv" 0 "300 500 700 90 1100 1300 1700 1900"
expect_fail "left and right swapped" assert_channel_frequencies "$W/swapped_lr.mkv" 0 "300 500 700 90 1100 1300 1700 1900"
$FF -i "$FIXTURES_DIR/tones_71.mkv" -map 0:a:0 -af "pan=7.1|c0=c0|c1=c1|c3=c3|c4=c4|c5=c5|c6=c6|c7=c7" \
    -c:a libopus -mapping_family 1 -b:a 256k "$W/silent_fc.mkv"
need "$W/silent_fc.mkv"
expect_pass "a silent channel through Opus" assert_channel_frequencies "$W/silent_fc.mkv" 0 "300 500 0 90 1100 1300 1700 1900"
expect_fail "a tone where it is silent" assert_channel_frequencies "$W/silent_fc.mkv" 0 "300 500 700 90 1100 1300 1700 1900"
expect_pass "same bytes" assert_same_bytes "$SRC" "$SRC"
expect_fail "changed bytes" assert_same_bytes "$W/corrupt.mkv" "$SRC"

# pictures bit for bit, subtitle events, chunk keyframes, samples cut short
printf '[{"index":0,"start_frame":0,"end_frame":239}]' >"$W/one_chunk.json"
printf '[{"index":0,"start_frame":0,"end_frame":99},{"index":1,"start_frame":100,"end_frame":239}]' >"$W/two_chunks.json"
$FF -i "$SRC" -map 0:a:0 -af "atrim=end_sample=479960" -c:a flac "$W/short40.mkv"
$FF -i "$SRC" -map 0:a:0 -af "apad=pad_len=4800" -c:a flac "$W/long4800.mkv"
need "$W/short40.mkv" "$W/long4800.mkv"
expect_pass "the same pictures" assert_frames_identical "$SRC" "$SRC"
expect_fail "two swapped pictures" assert_frames_identical "$W/swapped.mkv" "$SRC"
expect_pass "subtitles shown on time" assert_subtitle_events_match "$SRC" s:0 "$SRC" s:0
expect_fail "subtitles 100 ms late" assert_subtitle_events_match "$W/sub100.mkv" s:0 "$SRC" s:0
expect_fail "subtitles shown 3 ms late" assert_subtitle_events_match "$W/sub3.mkv" s:0 "$SRC" s:0
printf '1\n00:00:01,000 --> 00:00:02,500\nFirst line.\n\n2\n00:00:04,000 --> 00:00:06,042\nGarbled line.\n\n' >"$W/garbled.srt"
mkvmerge -q -o "$W/garbled_subs.mkv" --no-subtitles "$SRC" --language 0:eng "$W/garbled.srt"
need "$W/garbled_subs.mkv"
expect_fail "another text at the same time" assert_subtitle_events_match "$W/garbled_subs.mkv" s:0 "$SRC" s:0
expect_fail "another text from the first picture on" assert_subtitle_events_match "$W/garbled_subs.mkv" s:0 "$SRC" s:0 from_picture
expect_pass "the same text from MP4" assert_subtitle_events_match "$FIXTURES_DIR/subs_text.mp4" s:0 "$SRC" s:0
expect_pass "bitmap subtitles, no text to read" assert_subtitle_events_match "$FIXTURES_DIR/subs_bitmap.mkv" s:0 "$FIXTURES_DIR/subs_bitmap.mkv" s:0
expect_pass "bitmap subtitles in a TS" assert_subtitle_events_match "$FIXTURES_DIR/subs_dvb.ts" s:0 "$FIXTURES_DIR/subs_dvb.ts" s:0
expect_pass "a chunk on a keyframe" assert_keyframes_at_chunks "$SRC" "$W/one_chunk.json"
expect_fail "a chunk without one" assert_keyframes_at_chunks "$SRC" "$W/two_chunks.json"
printf '[]' >"$W/no_chunks.json"
expect_fail "a list with no chunk" assert_keyframes_at_chunks "$SRC" "$W/no_chunks.json"
expect_fail "40 samples short" assert_audio_samples_identical "$W/short40.mkv" "$SRC" 0
expect_fail "40 samples short, 4800 too many allowed" assert_audio_samples_identical "$W/short40.mkv" "$SRC" 0 0 4800
expect_fail "4800 samples too many" assert_audio_samples_identical "$W/long4800.mkv" "$SRC" 0
expect_pass "4800 samples too many, allowed" assert_audio_samples_identical "$W/long4800.mkv" "$SRC" 0 0 4800
expect_fail "4800 samples too many, 4000 allowed" assert_audio_samples_identical "$W/long4800.mkv" "$SRC" 0 0 4000

# scene lists: a gap, an overlap, a late start, a short chunk
printf '[{"index":0,"start_frame":0,"end_frame":99},{"index":1,"start_frame":120,"end_frame":239}]' >"$W/gap.json"
printf '[{"index":0,"start_frame":0,"end_frame":99},{"index":1,"start_frame":90,"end_frame":239}]' >"$W/overlap.json"
printf '[{"index":0,"start_frame":4,"end_frame":239}]' >"$W/late.json"
printf '[{"index":0,"start_frame":0,"end_frame":9},{"index":1,"start_frame":10,"end_frame":239}]' >"$W/short.json"
expect_pass "a gapless scene list" assert_scenes_cover "$W/one_chunk.json"
expect_pass "two gapless chunks" assert_scenes_cover "$W/two_chunks.json"
expect_fail "a gap between chunks" assert_scenes_cover "$W/gap.json"
expect_fail "two chunks overlapping" assert_scenes_cover "$W/overlap.json"
expect_fail "a list starting late" assert_scenes_cover "$W/late.json"
expect_fail "a missing scene list" assert_scenes_cover "$W/missing.json"
expect_fail "an empty scene list" assert_scenes_cover "$W/no_chunks.json"
expect_pass "chunks of 100 frames" assert_min_chunk_frames "$W/two_chunks.json" 100
expect_fail "a ten-frame chunk" assert_min_chunk_frames "$W/short.json" 24
expect_pass "a short last chunk" assert_min_chunk_frames "$W/gap.json" 100
expect_pass "chunks of 140 frames" assert_max_chunk_frames "$W/two_chunks.json" 140
expect_fail "a chunk 40 frames over" assert_max_chunk_frames "$W/two_chunks.json" 100
expect_fail "a long last chunk" assert_max_chunk_frames "$W/short.json" 100

# frame counts, stream values and track flags
$FF -i "$SRC" -map 0:a:0 -c copy "$W/audio_only.mkv"
need "$W/audio_only.mkv"
expect_pass "the frame count" assert_video_frames "$SRC" 240
expect_fail "240 frames too many" assert_video_frames "$FIXTURES_DIR/pattern_vfr.mkv" 240
expect_fail "counting an absent file" assert_video_frames "$W/missing.mkv" 240
expect_pass "the pixel format" assert_stream_value "$SRC" v:0 stream=pix_fmt yuv420p
expect_fail "the wrong one" assert_stream_value "$SRC" v:0 stream=pix_fmt yuv420p10le
expect_fail "no expected value" assert_stream_value "$SRC" v:0 stream_side_data=rotation ""
expect_pass "no rotation, spelled out" assert_stream_value "$SRC" v:0 stream_side_data=rotation -
expect_fail "no rotation in no file" assert_stream_value "$W/missing.mkv" v:0 stream_side_data=rotation -
expect_fail "no rotation without video" assert_stream_value "$W/audio_only.mkv" v:0 stream_side_data=rotation -
expect_pass "a stream that is there" assert_has_stream "$SRC" v:0
expect_fail "one that is not" assert_has_stream "$W/audio_only.mkv" v:0
expect_fail "one in no file" assert_has_stream "$W/missing.mkv" v:0
expect_pass "language and flags" assert_track_flags_match "$SRC" "$SRC" a
expect_fail "a lost default flag" assert_track_flags_match "$W/flag.mkv" "$SRC" a

# HDR static metadata and the dynamic side data
hdr10() { # NAME WHITE_POINT LUMINANCE MAX_CLL, in x265's units of 1/50000 and 0.0001 cd/m2
    $FF -f lavfi -i "color=c=gray:size=64x64:rate=24" -frames:v 2 -pix_fmt yuv420p10le \
        -vf "setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc" \
        -c:v libx265 -x265-params \
        "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP($2)L($3):max-cll=$4" \
        "$W/x265_$1.mkv"
    # ffmpeg's Matroska muxer writes no mastering display for a libx265 encode.
    set -- "$1" "$(echo "$2" | awk -F, '{ print $1 / 50000 "," $2 / 50000 }')" "$(echo "$3" | awk -F, '{ print $1 / 10000 "," $2 / 10000 }')" "$4"
    mkvmerge -q -o "$W/$1.mkv" --chromaticity-coordinates 0:0.68,0.32,0.265,0.69,0.15,0.06 --white-colour-coordinates "0:$2" \
        --max-luminance "0:${3%,*}" --min-luminance "0:${3#*,}" --max-content-light "0:${4%,*}" --max-frame-light "0:${4#*,}" "$W/x265_$1.mkv"
}
hdr10 "wp15636,16451" 15636,16451 10000000,5 1017,391
hdr10 "wp15635,16450" 15635,16450 10000000,5 1017,391
hdr10 max_luminance 15636,16451 10010000,5 1017,391
hdr10 min_luminance 15636,16451 10000000,6 1017,391
hdr10 max_cll 15636,16451 10000000,5 1018,391
hdr10 max_fall 15636,16451 10000000,5 1017,392
need "$W/wp15636,16451.mkv" "$W/wp15635,16450.mkv" "$W/max_luminance.mkv" "$W/min_luminance.mkv" "$W/max_cll.mkv" "$W/max_fall.mkv"
expect_pass "the same mastering display" assert_hdr_static_match "$W/wp15636,16451.mkv" "$W/wp15636,16451.mkv"
# One unit of x265's 1/50000 grid: exactly what rounding to four decimals costs.
expect_fail "a white point off by one" assert_hdr_static_match "$W/wp15635,16450.mkv" "$W/wp15636,16451.mkv"
expect_fail "a peak luminance 1 cd/m2 high" assert_hdr_static_match "$W/max_luminance.mkv" "$W/wp15636,16451.mkv"
expect_fail "a minimum luminance 0.0001 cd/m2 high" assert_hdr_static_match "$W/min_luminance.mkv" "$W/wp15636,16451.mkv"
expect_fail "MaxCLL one high" assert_hdr_static_match "$W/max_cll.mkv" "$W/wp15636,16451.mkv"
expect_fail "MaxFALL one high" assert_hdr_static_match "$W/max_fall.mkv" "$W/wp15636,16451.mkv"
expect_fail "a source with no metadata" assert_hdr_static_match "$SRC" "$SRC"

DV="$FIXTURES_DIR/dv81_hdr10plus.mkv"
expect_pass "HDR10+ on every frame" assert_frames_with_side_data "$DV" "SMPTE2094-40" 48
expect_fail "one frame too few" assert_frames_with_side_data "$DV" "SMPTE2094-40" 47
expect_fail "frames carrying none" assert_frames_with_side_data "$SRC" "SMPTE2094-40" 48
expect_fail "none without video" assert_frames_with_side_data "$W/audio_only.mkv" "Dolby Vision" 0
$FF -i "$DV" -map 0:v -c copy -bsf:v noise=amount=1 "$W/garbled.mkv"
need "$W/garbled.mkv"
expect_fail "none in frames that never decode" assert_frames_with_side_data "$W/garbled.mkv" "Dolby Vision" 0
expect_pass "HDR10+ values as in the source" assert_hdr10plus_matches "$DV" "$DV"
expect_fail "another sequence of them" assert_hdr10plus_matches "$FIXTURES_DIR/hdr10plus_sparse.mkv" "$DV"
expect_fail "none at all" assert_hdr10plus_matches "$SRC" "$DV"
need "$FIXTURES_DIR/hdr10plus_anchors.mkv"
[ "$(hdr10plus_average_rgb "$FIXTURES_DIR/hdr10plus_anchors.mkv")" = "$(hdr10plus_average_rgb "$DV")" ] ||
    fail "selftest: hdr10plus_anchors.mkv should differ from its source in the tone curve alone"
expect_fail "another tone curve, the same AverageRGB" assert_hdr10plus_matches "$FIXTURES_DIR/hdr10plus_anchors.mkv" "$DV"
expect_pass "the Dolby Vision record" assert_dovi_record "$DV" "8,1"
expect_fail "the wrong profile" assert_dovi_record "$DV" "10,1"
expect_fail "no record at all" assert_dovi_record "$SRC" "8,1"
expect_fail "no record without video" assert_dovi_record "$W/audio_only.mkv" ""

expect_pass "seeks landing correctly" assert_seeks_land_on_frames "$SRC"
$FF -i "$SRC" -map 0:v:0 $X264 -g 10 -bf 0 "$W/gop10.mkv"
mkvmerge -q -o "$W/cues_everywhere.mkv" --cues 0:all "$W/gop10.mkv"
need "$W/cues_everywhere.mkv"
expect_pass "the same GOPs with keyframe cues" assert_seeks_land_on_frames "$W/gop10.mkv"
expect_fail "seeks landing late" assert_seeks_land_on_frames "$W/cues_everywhere.mkv"

# the plain ffprobe assertions the suites lean on most
# pattern.mkv: 320x180 h264, flac "English" (eng, stereo) and aac "Kommentar" (ger),
# three subtitle tracks eng/ger/jpn, an attachment and three chapters.
: >"$W/empty.mkv"
mkdir -p "$W/adir"
expect_pass "a file that is there" assert_file_exists "$SRC"
expect_fail "a file that is not" assert_file_exists "$W/missing.mkv"
expect_pass "a file with content" assert_file_nonempty "$SRC"
expect_fail "a zero-byte file" assert_file_nonempty "$W/empty.mkv"
expect_pass "an absent file" assert_file_not_exists "$W/missing.mkv"
expect_fail "a file that exists" assert_file_not_exists "$SRC"
expect_pass "a directory" assert_dir_exists "$W/adir"
expect_fail "a missing directory" assert_dir_exists "$W/nodir"
expect_pass "no such directory" assert_dir_not_exists "$W/nodir"
expect_fail "a directory that is there" assert_dir_not_exists "$W/adir"

expect_pass "a readable file" assert_probeable "$SRC"
expect_fail "a zero-byte one" assert_probeable "$W/empty.mkv"
expect_fail "one ffprobe rejects" assert_probeable "$W/font.ttf"

expect_pass "two audio tracks" assert_audio_track_count "$SRC" 2
expect_fail "counting three" assert_audio_track_count "$SRC" 3
expect_pass "the audio codec" assert_audio_codec "$SRC" 0 flac
expect_fail "the wrong codec" assert_audio_codec "$SRC" 0 opus
expect_pass "the channel count" assert_audio_channels "$SRC" 0 2
expect_fail "the wrong count" assert_audio_channels "$SRC" 0 6
expect_pass "the audio language" assert_audio_language "$SRC" 1 ger
expect_fail "the wrong language" assert_audio_language "$SRC" 1 jpn
expect_pass "the track title" assert_audio_title "$SRC" 0 English
expect_fail "the wrong title" assert_audio_title "$SRC" 0 Deutsch

expect_pass "three subtitle tracks" assert_subtitle_track_count "$SRC" 3
expect_fail "counting two" assert_subtitle_track_count "$SRC" 2
expect_pass "the subtitle language" assert_subtitle_language "$SRC" 2 jpn
expect_fail "the wrong one" assert_subtitle_language "$SRC" 2 eng

expect_pass "the video codec" assert_video_codec "$SRC" h264
expect_fail "the wrong codec" assert_video_codec "$SRC" av1
expect_pass "the video height" assert_video_height "$SRC" 180
expect_fail "the wrong height" assert_video_height "$SRC" 1080
expect_pass "the pixel format again" assert_video_pix_fmt "$SRC" yuv420p
expect_fail "a ten-bit one" assert_video_pix_fmt "$SRC" yuv420p10le

expect_pass "the HLG transfer" assert_color_transfer "$FIXTURES_DIR/hlg.mkv" arib-std-b67
expect_fail "PQ instead" assert_color_transfer "$FIXTURES_DIR/hlg.mkv" smpte2084
expect_pass "the BT.2020 primaries" assert_color_primaries "$FIXTURES_DIR/hlg.mkv" bt2020
expect_fail "BT.709 instead" assert_color_primaries "$FIXTURES_DIR/hlg.mkv" bt709

GRAY="color=c=gray:size=64x64:rate=24"
$FF -f lavfi -i "$GRAY" -frames:v 4 -pix_fmt yuv420p10le -c:v libsvtav1 -preset 12 \
    -vf setparams=color_trc=arib-std-b67:color_primaries=bt2020:colorspace=bt2020nc "$W/hlg_av1.mkv" 2>/dev/null
$FF -f lavfi -i "$GRAY" -frames:v 4 -pix_fmt yuv420p10le -c:v libsvtav1 -preset 12 "$W/untagged.ivf" 2>/dev/null
mkvmerge -q -o "$W/tags_only.mkv" --colour-transfer-characteristics 0:18 --colour-primaries 0:9 \
    --chromaticity-coordinates 0:0.68,0.32,0.265,0.69,0.15,0.06 --white-colour-coordinates 0:0.31272,0.32902 \
    --max-luminance 0:1000 --min-luminance 0:0.0005 --max-content-light 0:1017 --max-frame-light 0:391 "$W/untagged.ivf"
need "$W/hlg_av1.mkv" "$W/tags_only.mkv"
expect_pass "HLG in the AV1 bitstream too" assert_color_transfer "$W/hlg_av1.mkv" arib-std-b67
expect_fail "HLG in Matroska alone" assert_color_transfer "$W/tags_only.mkv" arib-std-b67
expect_fail "BT.2020 in Matroska alone" assert_color_primaries "$W/tags_only.mkv" bt2020
expect_fail "HDR10 in Matroska alone" assert_hdr_static_match "$W/tags_only.mkv" "$W/wp15636,16451.mkv"
expect_pass "a color entry by name" assert_color_value "$W/hlg_av1.mkv" color_space bt2020nc
expect_fail "another value for it" assert_color_value "$W/hlg_av1.mkv" color_space bt709
$FF -f lavfi -i "$GRAY" -frames:v 4 -pix_fmt yuv420p10le -c:v libsvtav1 -preset 12 \
    -vf setparams=color_trc=smpte2084:color_primaries=bt2020:colorspace=bt2020nc \
    -svtav1-params "mastering-display=G(0.265,0.69)B(0.15,0.06)R(0.68,0.32)WP(0.31272,0.32902)L(1000,0.0005):content-light=1017,391" \
    "$W/hdr10.ivf" 2>/dev/null
mkvmerge -q -o "$W/bitstream_only.mkv" "$W/hdr10.ivf"
mkvmerge -q -o "$W/hdr10_av1.mkv" --colour-transfer-characteristics 0:16 --colour-primaries 0:9 \
    --chromaticity-coordinates 0:0.68,0.32,0.265,0.69,0.15,0.06 --white-colour-coordinates 0:0.31272,0.32902 \
    --max-luminance 0:1000 --min-luminance 0:0.0005 --max-content-light 0:1017 --max-frame-light 0:391 "$W/hdr10.ivf"
need "$W/bitstream_only.mkv" "$W/hdr10_av1.mkv"
expect_pass "PQ in Matroska and the AV1 bitstream" assert_color_transfer "$W/hdr10_av1.mkv" smpte2084
expect_fail "PQ in the AV1 bitstream alone" assert_color_transfer "$W/bitstream_only.mkv" smpte2084
expect_pass "HDR10 in Matroska and the AV1 bitstream" assert_hdr_static_match "$W/hdr10_av1.mkv" "$W/wp15636,16451.mkv"
expect_fail "HDR10 in the AV1 bitstream alone" assert_hdr_static_match "$W/bitstream_only.mkv" "$W/wp15636,16451.mkv"
# A bitstream that cannot be pulled out is not one that agrees.
ffmpeg() {
    case " $* " in *" -f obu "*) return 1 ;; esac
    tool ffmpeg "$@"
}
expect_fail "a bitstream that cannot be read" assert_color_transfer "$W/hlg_av1.mkv" arib-std-b67
ffmpeg() { tool ffmpeg "$@"; }

mkvmerge -q -o "$W/bcp47.mkv" --language 1:en-GB --language 2:de-CH "$SRC"
need "$W/bcp47.mkv"
expect_pass "the BCP 47 tags" assert_bcp47_languages "$W/bcp47.mkv" "und en-GB de-CH en de ja"
expect_fail "their ISO 639-2 base" assert_bcp47_languages "$SRC" "und en-GB de-CH en de ja"

RUN_LOGS="[test] encoding: 4 chunks
[test] audio track 0: eng aac stereo (lossy) -> Opus 128k
[test] done"
expect_pass "a line that is logged" assert_log_contains "4 chunks"
expect_fail "a line that is not" assert_log_contains "job failed"
expect_pass "a line that is absent" assert_log_not_contains "job failed"
expect_fail "a line that is present" assert_log_not_contains "4 chunks"
expect_pass "a pattern with a dash" assert_log_contains "-> Opus 128k"
expect_fail "and its absence" assert_log_not_contains "-> Opus 128k"
RUN_LOGS=""

# A file no seek can read at all must not pass as "every seek landed".
expect_fail "seeking in nothing" assert_seeks_land_on_frames "$W/missing.mkv"

# no file at all and a zero-byte one, where "none of this in there" is true of every property
sweep() { # ASSERTION, with @ for the file
    local broken
    for broken in "$W/missing.mkv" "$W/empty.mkv"; do
        expect_fail "${broken##*/} in: $1" eval "$(printf '%s' "$1" | sed "s|@|$broken|")"
    done
}
sweep 'assert_file_nonempty @'
sweep 'assert_probeable @'
sweep 'assert_audio_track_count @ 2'
sweep 'assert_audio_codec @ 0 flac'
sweep 'assert_audio_channels @ 0 2'
sweep 'assert_audio_language @ 1 ger'
sweep 'assert_audio_title @ 0 English'
sweep 'assert_subtitle_track_count @ 3'
sweep 'assert_subtitle_language @ 2 jpn'
sweep 'assert_bcp47_languages @ "und en-GB de-CH en de ja"'
sweep 'assert_video_codec @ h264'
sweep 'assert_video_height @ 180'
sweep 'assert_video_pix_fmt @ yuv420p'
sweep 'assert_video_frames @ 240'
sweep 'assert_color_value @ color_transfer arib-std-b67'
sweep 'assert_color_transfer @ arib-std-b67'
sweep 'assert_color_primaries @ bt2020'
sweep 'assert_has_stream @ v:0'
sweep 'assert_stream_value @ v:0 stream=pix_fmt yuv420p'
sweep 'assert_scenes_cover @'
sweep 'assert_min_chunk_frames @ 24'
sweep 'assert_max_chunk_frames @ 240'
sweep 'assert_keyframes_at_chunks @ "$W/one_chunk.json"'
sweep 'assert_frames_match @ "$SRC"'
sweep 'assert_frames_identical @ "$SRC"'
sweep 'assert_frame_times_match @ "$SRC"'
sweep 'assert_seeks_land_on_frames @'
sweep 'assert_decodes_cleanly @'
sweep 'assert_same_bytes @ "$SRC"'
sweep 'assert_av_sync @ "$SRC" 0'
sweep 'assert_packets_identical @ a:0 "$SRC" a:0'
sweep 'assert_audio_samples_identical @ "$SRC" 0'
sweep 'assert_channel_frequencies @ 0 "300 500"'
sweep 'assert_stream_times_match @ s:0 "$SRC" s:0'
sweep 'assert_subtitle_events_match @ s:0 "$SRC" s:0'
sweep 'assert_chapters_match @ "$SRC"'
sweep 'assert_tracks_match @ "$SRC" a'
sweep 'assert_track_flags_match @ "$SRC" a'
sweep 'assert_attachments_match @ "$SRC"'
sweep 'assert_frames_with_side_data @ "SMPTE2094-40" 48'
sweep 'assert_hdr10plus_matches @ "$DV"'
sweep 'assert_dovi_record @ "8,1"'
sweep 'assert_hdr_static_match @ "$W/wp15636,16451.mkv"'

# An assertion nobody has seen fail is not known to be able to, and one that reads a file
# has to be in the sweep above.
for assertion in $(grep -oE '^assert_[a-z0-9_]+' "$(dirname "$0")/../lib.sh" | sort -u); do
    grep -qE "expect_fail .* $assertion( |\$)" "$0" || fail "selftest: $assertion is never shown to fail"
    case "$assertion" in
    assert_file_exists | assert_file_not_exists | assert_dir_exists | assert_dir_not_exists) continue ;;
    assert_log_contains | assert_log_not_contains) continue ;;
    esac
    grep -qF "sweep '$assertion @" "$0" || fail "selftest: $assertion is not tried on a missing and an empty file"
done

test_done
