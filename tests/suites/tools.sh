#!/bin/sh
# What avet reads off its tools: a release that words one of these differently fails here.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)
W="$WORKDIR"
FF="ffmpeg -nostdin -y -hide_banner -loglevel error"

$FF -f lavfi -i "testsrc2=size=320x240:rate=24" -frames:v 12 -pix_fmt yuv420p -c:v ffv1 "$W/src.mkv"
$FF -i "$W/src.mkv" -f yuv4mpegpipe "$W/src.y4m"
tool ffmsindex -f "$W/src.mkv" "$W/src.ffindex" >/dev/null 2>&1
[ -s "$W/src.y4m" ] && [ -s "$W/src.ffindex" ] || {
    fail "tools: could not build the source"
    test_done
}

# the encoders say "Encoding" once they took their arguments, which names the one to blame
for encoder in SvtAv1EncApp SvtAv1EncApp-hdr SvtAv1EncApp-essential; do
    tool "$encoder" --preset 12 --crf 45 -i "$W/src.y4m" -b "$W/$encoder.ivf" 2>&1 | grep -q '^Encoding' ||
        fail "$encoder: no 'Encoding' line on a good run"
    tool "$encoder" --prest 12 --crf 45 -i "$W/src.y4m" -b "$W/refused.ivf" 2>&1 | grep -q '^Encoding' &&
        fail "$encoder: an 'Encoding' line although it refused its arguments"
done
[ -s "$W/SvtAv1EncApp.ivf" ] || {
    fail "tools: could not build the encode"
    test_done
}

# ffmpeg: a reader gone is "Broken pipe", and the summaries of idet and cropdetect
tool sh -c 'exec 3>&1; ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i testsrc2=size=320x240:rate=24 \
    -frames:v 100 -f yuv4mpegpipe pipe:1 2>&3 | head -c 100 >/dev/null' | grep -q 'Broken pipe' ||
    fail "ffmpeg: no 'Broken pipe' once its reader is gone"
tool ffmpeg -nostdin -hide_banner -i "$W/src.mkv" -map 0:v:0 -vf idet -f null - 2>&1 |
    grep -qE 'Multi frame detection: TFF: *[0-9]+ BFF: *[0-9]+ Progressive: *[0-9]+' ||
    fail "ffmpeg idet: no 'Multi frame detection: TFF: <n> BFF: <n> Progressive: <n>' line"
tool ffmpeg -nostdin -hide_banner -i "$W/src.mkv" -map 0:v:0 -vf cropdetect=0.094:2:0 -f null - 2>&1 |
    grep -qE ' crop=320:240:0:0$' || fail "ffmpeg cropdetect: no 'crop=W:H:X:Y' at the end of a line"

# ffmpeg bwdif: enable decides at the frame it takes in, while it puts out the one before
untouched=$(tool ffmpeg -nostdin -hide_banner -loglevel error -f yuv4mpegpipe -i "$W/src.y4m" -f yuv4mpegpipe -i "$W/src.y4m" \
    -lavfi "[0:v]bwdif=mode=send_frame:parity=tff:deint=all:enable='not(between(n,4,6))',settb=1,setpts=N[a];[1:v]settb=1,setpts=N[b];[a][b]psnr=stats_file=-" \
    -fps_mode passthrough -f null - | awk '/psnr_y:inf/ { split($1, n, ":"); printf "%d ", n[2] - 1 }')
[ "$untouched" = "3 4 5 " ] ||
    fail "ffmpeg bwdif: enable='not(between(n,4,6))' left the frames '$untouched' alone, expected 3 4 5"

# ffmpeg: the flag columns of -codecs and -encoders, which avet reads by position
codecs=$(tool ffmpeg -hide_banner -codecs)
encoders=$(tool ffmpeg -hide_banner -encoders)
flags_of() { printf '%s\n' "$1" | awk -v name="$2" '$2 == name { print $1; exit }'; }
case "$(flags_of "$codecs" flac)" in
D?A??S) ;;
*) fail "ffmpeg -codecs: flac has the flags '$(flags_of "$codecs" flac)', expected D?A??S" ;;
esac
case "$(flags_of "$codecs" aac)" in
D?A??[!S]) ;;
*) fail "ffmpeg -codecs: aac has the flags '$(flags_of "$codecs" aac)', expected D?A?? without S" ;;
esac
case "$(flags_of "$encoders" libopus)" in
A?????) ;;
*) fail "ffmpeg -encoders: libopus has the flags '$(flags_of "$encoders" libopus)', expected A and five more" ;;
esac

# ffprobe: the layout ffmpeg mixes 7.1 down to for E-AC-3, and none for PCM in Matroska or for Vorbis past 8 channels
$FF -f lavfi -i "sine=frequency=440:duration=1" -af aformat=channel_layouts=7.1 -c:a pcm_s16le "$W/pcm.mkv"
$FF -i "$W/pcm.mkv" -map 0:a:0 -c:a eac3 "$W/eac3.mkv"
$FF -f lavfi -i "sine=frequency=440:duration=1" -af aformat=channel_layouts=7.1.4 -c:a libvorbis "$W/vorbis.mkv"
layout() { ffprobe -v error -select_streams a:0 -show_entries stream=channels,channel_layout -of json "$1" | tr -d ' \n'; }
for sample in 'pcm.mkv "channels":8' 'eac3.mkv "channels":6,"channel_layout":"5.1(side)"' 'vorbis.mkv "channels":12'; do
    file=${sample%% *}
    want="{${sample#* }}"
    got=$(layout "$W/$file")
    case "$got" in *"$want"*) ;; *) fail "ffprobe: $file has '$got', expected $want" ;; esac
done

# ffmpeg, mkvmerge and ffmsindex on a full disk
tool ffmpeg -nostdin -hide_banner -loglevel error -y -i "$W/src.mkv" -map 0:v:0 -c copy -f matroska /dev/full 2>&1 |
    grep -q 'No space left' || fail "ffmpeg: no 'No space left' on a full disk"
tool mkvmerge --ui-language en_US -o /dev/full "$W/src.mkv" 2>&1 | grep -q 'No space left' ||
    fail "mkvmerge: no 'No space left' on a full disk"
tool ffmsindex -f "$W/src.mkv" /dev/full 2>&1 | grep -q 'No space left' ||
    fail "ffmsindex: no 'No space left' on a full disk"

# ffprobe: a TS stream it has read no packet of has no type until avet probes deeper
types() { ffprobe -v error "$@" -show_entries stream=index,codec_type -of csv=p=0 "$FIXTURES_DIR/audio_late_latm.ts" | grep , | sort -u | cut -d, -f2 | sort | tr '\n' ' '; }
[ "$(types)" = "audio unknown video " ] || fail "ffprobe: the late LATM stream has the types '$(types)', expected 'audio unknown video '"
[ "$(types -analyzeduration 300M -probesize 1G -fflags +nobuffer)" = "audio audio video " ] ||
    fail "ffprobe: the deeper probe gives the types '$(types -analyzeduration 300M -probesize 1G -fflags +nobuffer)', expected 'audio audio video '"

# ffprobe: the packets an MP4 edit list cuts off carry the flag D
dropped=$(ffprobe -v error -select_streams v:0 -show_entries packet=pts,flags -of json "$FIXTURES_DIR/gop_cut.mp4" | grep -cE '"flags": "[^"]*D')
[ "$dropped" = 8 ] || fail "ffprobe: $dropped packets of gop_cut.mp4 carry the flag D, expected 8"

# ffprobe: the side data the HDR detection reads, by type, field and form of the value
DV="$FIXTURES_DIR/dv81_hdr10plus.mkv"
frame_side=$(ffprobe -v error -select_streams v:0 -read_intervals '%+#1' -show_frames -show_entries frame=side_data_list -of json "$DV")
stream_side=$(ffprobe -v error -select_streams v:0 -show_entries stream_side_data=dv_profile,dv_bl_signal_compatibility_id -of json "$DV")
for field in red_x red_y green_x green_y blue_x blue_y white_point_x white_point_y min_luminance max_luminance; do
    printf '%s\n' "$frame_side" | grep -qE "\"$field\": \"[0-9]+/[0-9]+\"" || fail "ffprobe: no fraction $field in the frame side data"
done
for field in max_content max_average vdr_rpu_profile; do
    printf '%s\n' "$frame_side" | grep -qE "\"$field\": [0-9]+" || fail "ffprobe: no number $field in the frame side data"
done
for field in dv_profile dv_bl_signal_compatibility_id; do
    printf '%s\n' "$stream_side" | grep -qE "\"$field\": [0-9]+" || fail "ffprobe: no number $field in the stream side data"
done
for type in hdr10+ dolby; do
    printf '%s\n' "$frame_side" | grep '"side_data_type": ' | grep -qiF "$type" || fail "ffprobe: no frame side data type that names $type"
done

# FFVship: the device list and its own verdict on a device
gpus=$(tool FFVship --list-gpu 2>&1)
printf '%s\n' "$gpus" | grep -qE '^GPU [0-9]+: .+' || fail "FFVship --list-gpu: no 'GPU <n>: <name>' line in: $gpus"
printf '%s\n' "$gpus" | grep -q 'llvmpipe' || fail "FFVship --list-gpu: the image's software device is not named llvmpipe in: $gpus"
tool FFVship --gpu-info --gpu-id 0 2>&1 | grep -qx 'Passes Kernel Check: [01]' ||
    fail "FFVship --gpu-info: no 'Passes Kernel Check: <0|1>' line"

# ffmpeg: the Vulkan device listing scene detection picks a GPU from, and what it runs there
listing=$(tool ffmpeg -nostdin -hide_banner -loglevel verbose -init_hw_device vulkan -f lavfi -i nullsrc -frames:v 1 -f null - 2>&1)
printf '%s\n' "$listing" | grep -qE '^\[Vulkan @ 0x[0-9a-f]+\] GPU listing:$' ||
    fail "ffmpeg: no 'GPU listing:' line in: $listing"
printf '%s\n' "$listing" | grep -qE '^\[Vulkan @ 0x[0-9a-f]+\] +0: llvmpipe .+ \(software\) \(0x[0-9a-f]+\)$' ||
    fail "ffmpeg: the software device is not listed as '0: llvmpipe ... (software) (0x<id>)' in: $listing"
tool ffmpeg -hide_banner -hwaccels | grep -qx vulkan || fail "ffmpeg: no vulkan hwaccel"
tool ffmpeg -hide_banner -filters | grep -qE '^ [.A-Z|]+ scale_vulkan ' || fail "ffmpeg: no scale_vulkan filter"

# FFVship: one cumulative CVVDP score per frame, for the display config target_quality.rs writes
MODEL='{"avet":{"name":"avet","resolution":[320,240],"colorspace":"sRGB","viewing_distance_meters":0.7472,"diagonal_size_inches":30.000,"max_luminance":200,"contrast":1000000,"E_ambient":10,"k_refl":0.005}}'
cvvdp() { # MODEL_KEY GPU_ID -> stderr
    {
        tool FFVship -s "$W/src.mkv" -e "$W/SvtAv1EncApp.ivf" --source-index "$W/src.ffindex" -m CVVDP \
            --start 0 --encoded-offset -0 --displayModel "$1" --displayConfig "$MODEL" --gpu-id "$2" \
            --json "$W/cvvdp.json" >/dev/null
    } 2>&1
}
rm -f "$W/cvvdp.json"
cvvdp avet 0 >/dev/null
rows=$(tr -d ' \n' <"$W/cvvdp.json" 2>/dev/null | grep -oE '\[[0-9]+(\.[0-9]+)?\]' | wc -l | tr -d ' ')
[ "$rows" = 12 ] || fail "FFVship CVVDP json: expected 12 rows of one score, got $rows in: $(cat "$W/cvvdp.json" 2>/dev/null)"
last=$(tr -d ' \n' <"$W/cvvdp.json" 2>/dev/null | grep -oE '[0-9]+(\.[0-9]+)?\]\]$' | tr -d ']')
awk -v jod="$last" 'BEGIN { exit !(jod > 0 && jod <= 10) }' || fail "FFVship CVVDP json: the last score '$last' is no JOD"

# FFVship: how it read each of the two files, which avet compares and picks the display by
$FF -f lavfi -i "testsrc2=size=320x240:rate=24" -frames:v 2 -vf "format=yuv420p10le,setparams=colorspace=bt2020nc:color_trc=smpte2084:color_primaries=bt2020" \
    -c:v ffv1 "$W/pq.mkv"
$FF -i "$W/pq.mkv" -strict -1 -f yuv4mpegpipe "$W/pq.y4m"
tool ffmsindex -f "$W/pq.mkv" "$W/pq.ffindex" >/dev/null 2>&1
tool SvtAv1EncApp --preset 12 --crf 45 --color-primaries 9 --transfer-characteristics 16 --matrix-coefficients 9 \
    -i "$W/pq.y4m" -b "$W/pq.ivf" >/dev/null 2>&1
read=$(tool FFVship -s "$W/pq.mkv" -e "$W/pq.ivf" --source-index "$W/pq.ffindex" -m CVVDP --start 0 --encoded-offset -0 \
    --displayModel avet --displayConfig "$MODEL" --gpu-id 0 --json "$W/pq.json" --verbose 2>/dev/null)
blocks=$(printf '%s\n' "$read" | awk '/Source-Colorspace/ { b = "source" } /Encoded-Colorspace/ { b = "encoded" }
    b != "" && /^(Color Family|Range|YUV Matrix|Transfer Function|Primaries): / { printf "%s %s\n", b, $0 }')
for side in source encoded; do
    for line in "Color Family: YUV" "Range: Limited" "YUV Matrix: BT2020_NCL" "Transfer Function: PQ" "Primaries: BT2020"; do
        printf '%s\n' "$blocks" | grep -qxF "$side $line" || fail "FFVship --verbose: no '$line' for the $side in: $(echo $blocks)"
    done
done

# Vship's errors: the type on the line after VshipException
type_after_exception() { awk 'prev == "VshipException" { sub(/:.*/, ""); print; exit } { prev = $0 }'; }
got=$(cvvdp nope 0 | type_after_exception)
[ "$got" = BadDisplayModel ] || fail "FFVship: an unknown display model reports '$got', expected BadDisplayModel"
got=$(cvvdp avet 99 | type_after_exception)
[ "$got" = BadDeviceArgument ] || fail "FFVship: a GPU that is not there reports '$got', expected BadDeviceArgument"
got=$(docker exec -e VK_DRIVER_FILES=/nonexistent.json -e VK_ICD_FILENAMES=/nonexistent.json "$_TOOLS" FFVship --list-gpu 2>&1 |
    type_after_exception)
[ "$got" = InternalError ] || fail "FFVship: no Vulkan driver reports '$got', expected InternalError"
for type in OutOfVRAM OutOfRAM InternalError DeviceCountError NoDeviceDetected BadDeviceArgument BadDeviceCode; do
    tool grep -qaF "$type: " /usr/local/lib/libvship.so || fail "libvship: no error type $type"
done
tool grep -qaF "Pinned buffer allocation failed" /usr/local/bin/FFVship || fail "FFVship: no message about a failed pinned buffer"

# vmaf: the three CAMBI scores per frame, the encode's own under a name that takes the options
$FF -i "$W/SvtAv1EncApp.ivf" -pix_fmt yuv420p -f yuv4mpegpipe "$W/enc.y4m"
for feature in cambi=full_ref=true cambi=full_ref=true:eotf=pq; do
    rm -f "$W/cambi.json"
    tool vmaf --reference "$W/src.y4m" --distorted "$W/enc.y4m" --no_prediction --feature "$feature" \
        --json --output "$W/cambi.json" >/dev/null 2>&1
    frames=$(grep -o '"frameNum"' "$W/cambi.json" 2>/dev/null | wc -l | tr -d ' ')
    [ "$frames" = 12 ] || fail "vmaf $feature: expected 12 frames, got $frames"
    keys=$(grep -oE '"cambi[a-z_]*"' "$W/cambi.json" 2>/dev/null | tr -d '"' | sort -u | tr '\n' ' ')
    case " $keys" in *" cambi_full_reference "*) ;; *) fail "vmaf $feature: no cambi_full_reference among: $keys" ;; esac
    own=$(printf '%s\n' $keys | grep -vcE '^cambi_(source|full_reference)')
    [ "$own" = 1 ] || fail "vmaf $feature: expected one score of the encode itself among: $keys"
done

# mkvmerge: English on request, and the track properties avet joins the tools by
tool mkvmerge --ui-language en_US -o "$W/none.mkv" "$W/missing.mkv" 2>&1 | grep -q '^Error: ' ||
    fail "mkvmerge --ui-language en_US: no 'Error: ' line for a missing file"
identified=$(tool mkvmerge --ui-language en_US --identify --identification-format json "$FIXTURES_DIR/pattern.mkv")
for property in '"number":' '"language":' '"language_ietf":'; do
    printf '%s\n' "$identified" | grep -qF "$property" || fail "mkvmerge --identify: no $property property"
done
code=$(tool sh -c 'ffmpeg -nostdin -hide_banner -loglevel quiet -re -f lavfi -i testsrc2=size=64x64:rate=24 -f null - & p=$!; sleep 1; kill -TERM $p; wait $p; echo $?')
[ "$code" = 255 ] || fail "ffmpeg after SIGTERM: exit code $code, avet reads 255 as stopped from outside"
empty=$(ffprobe -v error -select_streams s:0 -show_entries packet=size -of csv=p=0 "$FIXTURES_DIR/subs_text.mp4" | head -n 1 | tr -d ,)
[ "$empty" = 2 ] || fail "mov_text: the empty sample has $empty bytes, avet reads 2"

# the encoders: the first line of --version, which provenance names the encoder by
for encoder in SvtAv1EncApp SvtAv1EncApp-hdr SvtAv1EncApp-essential; do
    line=$(tool "$encoder" --version 2>/dev/null | head -n 1)
    printf '%s\n' "$line" | grep -qE '^SVT-AV1[^ ]* v[^ ]+ \([a-z]+\)$' ||
        fail "$encoder --version: the first line '$line' is not '<name> v<version> (<build>)'"
done

# mkvpropedit: track:aN counts audio tracks in ffprobe's order, and an argument with @ in front names an option file
$FF -f lavfi -i "testsrc2=size=64x64:rate=24" -f lavfi -i "sine=frequency=440" -f lavfi -i "sine=frequency=880" \
    -t 1 -map 0:v -map 1:a -map 2:a -c:v ffv1 -c:a flac -metadata:s:a:0 title=First "$W/titles.mkv"
tool mkvpropedit --ui-language en_US "$W/titles.mkv" --edit track:a2 --set name=Second --edit track:a1 --delete name >/dev/null ||
    fail "mkvpropedit: could not edit the titles"
[ "$(stream_value "$W/titles.mkv" a:0 stream_tags=title)" = - ] || fail "mkvpropedit: --delete name kept the first title"
[ "$(stream_value "$W/titles.mkv" a:1 stream_tags=title)" = Second ] || fail "mkvpropedit: track:a2 is not the second audio track"
cp "$W/titles.mkv" "$W/@titles.mkv"
tool sh -c "cd '$W' && mkvpropedit @titles.mkv --edit track:a1 --set name=X" >/dev/null 2>&1 &&
    fail "mkvpropedit: @titles.mkv was read as a file to edit"
tool sh -c "cd '$W' && mkvpropedit ./@titles.mkv --edit track:a1 --set name=X" >/dev/null ||
    fail "mkvpropedit: ./@titles.mkv was not read as a file to edit"

test_done
