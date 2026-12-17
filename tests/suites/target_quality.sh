#!/bin/sh
# Tests for target_quality. A CI runner has no GPU: without one the job has to say so, and
# with AVET_SOFTWARE_GPU the whole search runs on the image's software device, on clips
# small enough for it.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)
FF="ffmpeg -nostdin -y -hide_banner -loglevel error"

# No GPU: target_quality fails with a clear error, no output, no crash
case_no_gpu() {
    I="$WORKDIR/1/in"
    O="$WORKDIR/1/out"
    mkdir -p "$I/p" "$O"
    cp "$FIXTURES_DIR/sdr_simple.mkv" "$I/p/test.mkv"
    cat >"$I/p/encode.toml" <<'EOF'
encoder = "svt-av1"
[encoder_params]
preset = 12
[target_quality]
jod = 9.5
EOF
    run_avet_timed "$I" "$O" 90 "requires a GPU"

    # "requires a GPU" alone also covers FFVship failing to start, so a broken bundle would
    # keep this green. This wording needs FFVship to have run and enumerated a device.
    assert_log_contains "found only a software Vulkan device"
    assert_log_contains "llvmpipe"
    assert_log_contains "gpus: all for NVIDIA"
    assert_file_not_exists "$O/test.mkv"
    assert_log_contains "retrying on the next scan"
    assert_file_not_exists "$O/.avet_test/.failed"
}
spawn case_no_gpu

search() { # NAME SOURCE [TARGET_QUALITY_LINES] [AVET_LINES] [ENCODER]
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    mkdir -p "$I/p" "$O"
    SRC="$2"
    cp "$SRC" "$I/p/test.mkv"
    printf 'encoder = "%s"\n[encoder_params]\npreset = 12\n[avet]\nkeep_temp = true\n%b[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 3\n%b' \
        "${5:-svt-av1}" "${4:-}" "${3:-}" >"$I/p/encode.toml"
    TEST_SOFTWARE_GPU=1 run_avet "$I" "$O" "$O/test.mkv" 600 || fail "$1: no output"
}

# the search end to end: probes, a CRF per chunk, the finished chunk measured as well
$FF -f lavfi -i "testsrc2=size=320x180:rate=24" -frames:v 24 -pix_fmt yuv420p -c:v ffv1 "$WORKDIR/sdr.mkv"
case_sdr() {
    search sdr "$WORKDIR/sdr.mkv" '' 'provenance = true\n'
    assert_log_contains "display 320x180 SDR"
    assert_log_contains "chunk 00001 probe 1/3 crf"
    assert_log_contains "chunk 00001 target crf"
    assert_log_contains "lowest JOD"
    assert_video_frames "$O/test.mkv" 24
    assert_frames_match "$O/test.mkv" "$SRC" null 20
    grep -q '"crf"' "$O/.avet_test/tq.json" 2>/dev/null || fail "sdr: tq.json holds no solved CRF"
    grep -q '"measured"' "$O/.avet_test/tq.json" 2>/dev/null || fail "sdr: the finished chunk was not measured"
    [ -z "$(find "$O/.avet_test" -maxdepth 1 \( -name 'probe_*' -o -name 'cvvdp_*' -o -name 'cambi_*' \))" ] || fail "sdr: probe files were left behind"
    QUALITY=$(stream_value "$O/test.mkv" v:0 stream_tags=QUALITY)
    case $QUALITY in
    "target 9 JOD +0.05 (CVVDP, probe preset 13) / reached "*" JOD / "*" chunk"*" / CRF median "*) ;;
    *) fail "sdr: QUALITY tag is $QUALITY" ;;
    esac
    SETTINGS=$(stream_value "$O/test.mkv" v:0 stream_tags=ENCODER_SETTINGS)
    case $SETTINGS in
    "preset=12 / input-depth=8 / "*" / crf="*) ;;
    *) fail "sdr: ENCODER_SETTINGS tag is $SETTINGS" ;;
    esac
}
spawn case_sdr

# a measurement during which FFVship crashes runs once more, and the job goes on
case_abort() {
    I="$WORKDIR/abort/in"
    O="$WORKDIR/abort/out"
    mkdir -p "$I/p" "$O"
    cp "$WORKDIR/sdr.mkv" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 3\n' >"$I/p/encode.toml"
    printf '#!/bin/sh\ncase "$*" in *--json*) ulimit -c 0; mkdir /tmp/aborted 2>/dev/null && kill -ABRT $$ ;; esac\nexec /usr/local/bin/FFVship "$@"\n' >"$WORKDIR/abort/FFVship"
    chmod +x "$WORKDIR/abort/FFVship"
    TEST_SOFTWARE_GPU=1 start_avet "$I" "$O" 2 -v "$WORKDIR/abort/FFVship:/opt/FFVship:ro,z" --entrypoint sh "$TEST_IMAGE" \
        -c 'mkdir /tmp/bin && cp /usr/local/bin/avet /opt/FFVship /tmp/bin/ && exec /tmp/bin/avet'
    wait_for_log "[test] done" 600 || fail "abort: the job did not finish"
    kill_avet
    assert_log_contains "FFVship aborted, measuring once more"
    assert_file_nonempty "$O/test.mkv"
    assert_file_not_exists "$O/.avet_test/.failed"
}
spawn case_abort

# a CAMBI limit puts vmaf into every probe that holds the floor
case_cambi() {
    search cambi "$WORKDIR/sdr.mkv" 'max_cambi = 20\n'
    assert_log_contains "CAMBI at most 20"
    assert_log_contains ", CAMBI "
}
spawn case_cambi

# an 8-bit source that SVT-AV1-Essential encodes as 10-bit is held against a 10-bit reference
case_essential_cambi() {
    search essential_cambi "$WORKDIR/sdr.mkv" 'max_cambi = 20\n' '' svt-av1-essential
    assert_log_contains ", CAMBI "
    assert_log_contains "chunk 00001 target crf"
}
spawn case_essential_cambi

# a BT.2020 matrix without a transfer is PQ to FFVship, and the display follows what it reads
$FF -f lavfi -i "testsrc2=size=320x180:rate=24" -frames:v 24 -vf "format=yuv420p10le,setparams=colorspace=bt2020nc" \
    -c:v ffv1 "$WORKDIR/bt2020.mkv"
case_bt2020() {
    search bt2020 "$WORKDIR/bt2020.mkv"
    assert_log_contains "display 320x180 SDR"
    assert_log_contains "FFVship reads the source as PQ, display 320x180 HDR"
}
spawn case_bt2020

# a scaled encode is held against the scaled picture, which carries the tags of the encode
case_scaled() {
    search scaled "$WORKDIR/bt2020.mkv" '' 'scale = 90\n'
    assert_log_contains "FFVship reads the source as PQ, display 160x90 HDR"
    assert_log_contains "chunk 00001 target crf"
    assert_frames_match "$O/test.mkv" "$SRC" "scale=160:90:flags=lanczos" 20
    grep -q '"measured"' "$O/.avet_test/tq.json" 2>/dev/null || fail "scaled: the finished chunk was not measured"
    [ -z "$(find "$O/.avet_test" -maxdepth 1 \( -name 'probe_*' -o -name 'cvvdp_*' -o -name 'cambi_*' -o -name 'reference_*' \))" ] || fail "scaled: probe files were left behind"
}
spawn case_scaled

# and CAMBI reads its reference from the same file; libvmaf returns no CAMBI with both sides below 216
case_scaled_cambi() {
    $FF -f lavfi -i "testsrc2=size=640x360:rate=24" -frames:v 24 -pix_fmt yuv420p -c:v ffv1 "$WORKDIR/sdr360.mkv"
    search scaled_cambi "$WORKDIR/sdr360.mkv" 'max_cambi = 20\n' 'scale = 180\n'
    assert_log_contains "display 320x180 SDR"
    assert_log_contains ", CAMBI "
}
spawn case_scaled_cambi

# a picture too small for CAMBI is encoded by JOD alone
case_small_cambi() {
    search small_cambi "$WORKDIR/sdr.mkv" 'max_cambi = 20\nmax_cambi_diff = 5\n' 'scale = 90\n'
    assert_log_contains "160x90 is too small for CAMBI, so max_cambi and max_cambi_diff are left out"
    assert_log_contains "chunk 00001 target crf"
    assert_log_not_contains ", CAMBI "
    assert_log_not_contains "CAMBI at most"
}
spawn case_small_cambi

# a mirrored encode is held against the mirrored picture
case_mirrored() {
    $FF -display_hflip -i "$WORKDIR/sdr.mkv" -c copy "$WORKDIR/hflip.mkv"
    search mirrored "$WORKDIR/hflip.mkv"
    assert_log_contains "the display matrix mirrors the picture"
    assert_log_not_contains "floor unreachable"
    assert_frames_match "$O/test.mkv" "$SRC" null 20
    JOD=$(printf '%s\n' "$RUN_LOGS" | grep -o 'lowest JOD [0-9.]*' | tail -n 1 | cut -d ' ' -f 3)
    awk -v jod="${JOD:-0}" 'BEGIN { exit !(jod >= 8.5) }' || fail "mirrored: the finished chunk scored JOD '$JOD'"
    [ -z "$(find "$O/.avet_test" -maxdepth 1 \( -name 'probe_*' -o -name 'cvvdp_*' -o -name 'cambi_*' -o -name 'reference_*' \))" ] || fail "mirrored: probe files were left behind"
}
spawn case_mirrored

# a full-range picture stays full range in the reference
case_full_range() {
    search full_range "$FIXTURES_DIR/color_full8.mkv"
    assert_log_contains "chunk 00001 starts near the end of the file"
    assert_log_not_contains "two different pictures"
    JOD=$(printf '%s\n' "$RUN_LOGS" | grep -o 'lowest JOD [0-9.]*' | tail -n 1 | cut -d ' ' -f 3)
    awk -v jod="${JOD:-0}" 'BEGIN { exit !(jod >= 8.5) }' || fail "full_range: the finished chunk scored JOD '$JOD'"
}
spawn case_full_range

# synthesized film grain stays out of the score: with it, crf 10 scores about JOD 9.1, without it 9.9
$FF -f lavfi -i "testsrc2=size=320x180:rate=24,noise=alls=30:allf=t" -frames:v 24 -pix_fmt yuv420p -c:v ffv1 "$WORKDIR/grainy.mkv"
case_film_grain() {
    I="$WORKDIR/film_grain/in"
    O="$WORKDIR/film_grain/out"
    mkdir -p "$I/p" "$O"
    cp "$WORKDIR/grainy.mkv" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\nfilm-grain = 50\n[avet]\nkeep_temp = true\n[target_quality]\njod = 9.5\nmin_crf = 10\nmax_probes = 3\n' >"$I/p/encode.toml"
    TEST_SOFTWARE_GPU=1 run_avet "$I" "$O" "$O/test.mkv" 600 || fail "film_grain: no output"
    assert_log_contains "chunk 00001 target crf"
    assert_log_not_contains "floor unreachable"
    assert_log_not_contains "two different pictures"
    JOD=$(printf '%s\n' "$RUN_LOGS" | grep -o 'lowest JOD [0-9.]*' | tail -n 1 | cut -d ' ' -f 3)
    awk -v jod="${JOD:-0}" 'BEGIN { exit !(jod >= 9.5) }' || fail "film_grain: the finished chunk scored JOD '$JOD'"
    WITH=$(ffmpeg -nostdin -v error -i "$O/test.mkv" -map 0:v:0 -f md5 -)
    WITHOUT=$(ffmpeg -nostdin -v error -export_side_data film_grain -i "$O/test.mkv" -map 0:v:0 -f md5 -)
    [ "$WITH" != "$WITHOUT" ] || fail "film_grain: the output plays without film grain"
    [ -z "$(find "$O/.avet_test" -maxdepth 1 -name 'grainless_*')" ] || fail "film_grain: grain-free copies were left behind"
}
spawn case_film_grain

# an untagged source over 650 rows cropped to fewer: the finished chunk is measured
case_crop_hd() {
    $FF -f lavfi -i "testsrc2=size=192x536:rate=24" -frames:v 24 -vf "pad=192:720:0:92:black,format=yuv420p" -c:v ffv1 "$WORKDIR/hd_bars.mkv"
    search crop_hd "$WORKDIR/hd_bars.mkv" '' 'crop = true\n'
    assert_log_contains "display 192x536 SDR"
    assert_log_not_contains "not measured"
    grep -q '"measured"' "$O/.avet_test/tq.json" 2>/dev/null || fail "crop_hd: the finished chunk was not measured"
    [ -z "$(find "$O/.avet_test" -maxdepth 1 \( -name 'probe_*' -o -name 'cvvdp_*' -o -name 'cambi_*' \))" ] || fail "crop_hd: probe files were left behind"
}
spawn case_crop_hd

# only the chunk that starts near the end of the file is held against a reference
case_near_end() {
    $FF -f lavfi -i "testsrc2=size=320x180:rate=24" -frames:v 160 -pix_fmt yuv420p -c:v libx264 -preset veryfast -crf 14 -bf 3 \
        -x264-params scenecut=0:keyint=48 "$WORKDIR/gop.mkv"
    search 830 "$WORKDIR/gop.mkv" '' '[scene_detection]\nextra_split = 72\n'
    assert_log_contains "chunk 00003 starts near the end of the file"
    assert_log_not_contains "chunk 00001 starts near the end"
    assert_log_not_contains "floor unreachable"
    assert_video_frames "$O/test.mkv" 160
    assert_frames_match "$O/test.mkv" "$SRC" null 20
    [ -z "$(find "$O/.avet_test" -maxdepth 1 \( -name 'probe_*' -o -name 'cvvdp_*' -o -name 'cambi_*' -o -name 'reference_*' \))" ] || fail "near the end: probe files were left behind"
}
spawn case_near_end

# a chunk whose frames grow past the source's first size is held against a reference, which FFVship can read
case_size_change() {
    X="-c:v libx264 -preset veryfast -crf 14 -bf 3 -pix_fmt yuv420p -x264-params scenecut=0:keyint=100:repeat-headers=1 -f mpegts"
    $FF -f lavfi -i "testsrc2=size=320x180:rate=24" -frames:v 48 $X -output_ts_offset 0 "$WORKDIR/grow_a.ts"
    $FF -f lavfi -i "testsrc2=size=640x360:rate=24" -frames:v 122 $X -output_ts_offset 2.5 "$WORKDIR/grow_b.ts"
    I="$WORKDIR/831/in"
    O="$WORKDIR/831/out"
    mkdir -p "$I/p" "$O"
    cat "$WORKDIR/grow_a.ts" "$WORKDIR/grow_b.ts" >"$I/p/test.ts"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\n[avet]\nkeep_temp = true\n[scene_detection]\nextra_split = 48\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 2\n' >"$I/p/encode.toml"
    TEST_SOFTWARE_GPU=1 run_avet "$I" "$O" "$O/test.mkv" 900 || fail "size change: no output"
    assert_log_contains "chunk 00002 has frames of another size"
    assert_video_frames "$O/test.mkv" 170
    assert_file_not_exists "$O/.avet_test/.failed"

    # and so is that chunk when it was finished but not yet measured as avet stopped
    sed -i '/"00002"/,/}/{/"measured"/d;s/\("jod": [^,]*\),$/\1/}' "$O/.avet_test/tq.json"
    rm "$O/test.mkv"
    mv "$I/processed/test.ts" "$I/p/test.ts"
    TEST_SOFTWARE_GPU=1 run_avet "$I" "$O" "$O/test.mkv" 600 || fail "size change resumed: no output"
    assert_log_contains "chunk 00002 already done, measuring it"
    assert_log_contains "chunk 00002 has frames of another size"
    assert_log_not_contains "could not measure"
    sed -n '/"00002"/,/}/p' "$O/.avet_test/tq.json" | grep -q '"measured"' || fail "size change resumed: chunk 2 is still not measured"
}
spawn case_size_change

measured_1() { sed -n '/"00001"/,/}/p' "$O/.avet_test/tq.json" | grep -q '"measured"'; }
resume() { # NAME SOURCE [AVET_LINES]: avet stops once chunk 1 is done and starts again
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    mkdir -p "$I/p" "$O"
    cp "$2" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\n[avet]\nkeep_temp = true\n%b[scene_detection]\nextra_split = 24\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 3\n' \
        "${3:-}" >"$I/p/encode.toml"
    TEST_SOFTWARE_GPU=1 start_avet "$I" "$O" 999999
    n=0
    until grep -q '"00001"' "$O/.avet_test/done.json" 2>/dev/null || [ $n -ge 3000 ]; do
        sleep 0.1
        n=$((n + 1))
    done
    kill_avet
    grep -q '"00001"' "$O/.avet_test/done.json" || fail "$1: chunk 1 never finished"
    measured_1 && fail "$1: chunk 1 was measured before avet was stopped"
    TEST_SOFTWARE_GPU=1 run_avet "$I" "$O" "$O/test.mkv" 600 || fail "$1: no output"
    assert_log_not_contains "chunk 00001 using cached target crf"
}

# a scaled chunk finished but not yet measured when avet stops is measured against its reference on the next start
case_resume() {
    $FF -f lavfi -i "testsrc2=size=320x180:rate=24" -frames:v 48 -pix_fmt yuv420p -c:v ffv1 "$WORKDIR/sdr48.mkv"
    resume resume "$WORKDIR/sdr48.mkv" 'scale = 90\n'
    assert_log_contains "chunk 00001 already done, measuring it"
    assert_log_not_contains "under the floor"
    measured_1 || fail "resume: chunk 1 is still not measured"
}
spawn case_resume

# a deinterlaced chunk, which has no reference to be held against, is not measured on the next start either
case_resume_deinterlaced() {
    $FF -f lavfi -i "testsrc2=size=320x180:rate=50" -frames:v 48 -vf "tinterlace=mode=interleave_top,setfield=tff,format=yuv420p" \
        -c:v libx264 -qp 0 -preset ultrafast -flags +ildct+ilme -x264opts tff=1 "$WORKDIR/int48.mkv"
    resume resume_deinterlaced "$WORKDIR/int48.mkv"
    [ "$(cat "$O/.avet_test/interlace.cache" 2>/dev/null)" = tff ] || fail "resume_deinterlaced: not detected as top field first"
    assert_log_not_contains "already done, measuring it"
}
spawn case_resume_deinterlaced

# RGB reaches the encoder as 4:2:0 YUV, which costs it the floor, and is still compared as the same picture
case_rgb() {
    $FF -f lavfi -i "testsrc2=size=320x180:rate=24" -frames:v 24 -c:v libx264rgb -qp 0 -preset ultrafast "$WORKDIR/rgb.mkv"
    [ "$(stream_value "$WORKDIR/rgb.mkv" v:0 stream=pix_fmt)" = gbrp ] || fail "rgb: the source is not planar RGB"
    search rgb "$WORKDIR/rgb.mkv"
    assert_log_contains "chunk 00001 probe 1/3 crf"
    assert_log_contains "floor unreachable"
    assert_log_not_contains "two different pictures"
    assert_log_not_contains "not measured"
    grep -q '"measured"' "$O/.avet_test/tq.json" 2>/dev/null || fail "rgb: the finished chunk was not measured"
}
spawn case_rgb

# an option the encoder refuses fails the job when the probes encode from the scaled reference
case_refused() {
    I="$WORKDIR/refused/in"
    O="$WORKDIR/refused/out"
    mkdir -p "$I/p" "$O"
    cp "$WORKDIR/sdr.mkv" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\nfilm-grain = 99\n[avet]\nscale = 90\n[target_quality]\njod = 9.0\n' >"$I/p/encode.toml"
    TEST_SOFTWARE_GPU=1 run_avet_timed "$I" "$O" 120 "job failed"
    assert_file_exists "$O/.avet_test/.failed"
    assert_file_not_exists "$O/test.mkv"
}
spawn case_refused

# a disk out of inodes when a score file is due is waited out, for FFVship and for vmaf
case_score_disk_full() { # NUMBER TOOL_BEFORE_IT [TARGET_QUALITY_LINES]
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    W="$WORKDIR/$1/wrap"
    mkdir -p "$I/p" "$O" "$W"
    cp "$WORKDIR/sdr.mkv" "$I/p/test.mkv"
    printf 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 5.0\nmin_crf = 10\nmax_probes = 2\n%b' \
        "${3:-}" >"$I/p/encode.toml"
    touch "$W/fill"
    cat >"$W/$2" <<'EOF'
#!/bin/sh
"/usr/local/bin/$(basename "$0")" "$@"
rc=$?
case " $* " in *" --json "*|*" -b "*)
    if [ -e /wrap/fill ]; then
        rm /wrap/fill
        # tmpfs gives an unlinked file's inode back at its last close.
        for a; do
            if [ "$prev" = --json ]; then sleep 600 < "$a" > /dev/null 2>&1 & fi
            prev=$a
        done
        n=0
        while touch "/full/.filler$n" 2>/dev/null; do n=$((n + 1)); done
    fi ;;
esac
exit $rc
EOF
    chmod +x "$W/$2"
    TEST_SOFTWARE_GPU=1 start_avet "$I" "$O" 1 --tmpfs /full:size=64m,nr_inodes=512,mode=1777 -e OUTPUT_DIR=/full \
        -v "$W:/wrap:z" --entrypoint sh "$TEST_IMAGE" -c 'cp /usr/local/bin/avet /wrap/avet && exec /wrap/avet'
    wait_for_log "job failed" 300 || fail "$1: the score file never ran out of space"
    if docker exec "$AVET_CID" test -e /full/.avet_test/.failed; then
        kill_avet
        fail "$1: a full disk wrote a .failed marker"
        return
    fi
    assert_log_contains "job failed - retrying"
    docker exec "$AVET_CID" sh -c 'rm -f /full/.filler*'
    wait_for_log "[test] done" 300 || fail "$1: the job did not finish once there was space"
    kill_avet
    assert_log_not_contains "source kept"
}
spawn case_score_disk_full 500 SvtAv1EncApp
spawn case_score_disk_full 501 FFVship 'max_cambi = 20\n'

case_vmaf_starts() {
    docker run --rm --entrypoint vmaf "$TEST_IMAGE" --version >/dev/null 2>&1 ||
        fail "bundled vmaf does not start"
}
spawn case_vmaf_starts

# a cut whose first packets have no time keeps the size cap
case_cut() {
    $FF -f lavfi -i "testsrc2=size=320x180:rate=24" -frames:v 96 -c:v libx265 -crf 22 \
        -x265-params "log-level=error:keyint=24:min-keyint=24:bframes=4:open-gop=1:scenecut=0" "$WORKDIR/open_gop.mkv" 2>/dev/null
    $FF -ss 1.5 -i "$WORKDIR/open_gop.mkv" -c copy "$WORKDIR/cut.mkv"
    ffprobe -v error -select_streams v:0 -show_entries packet=pts -of csv=p=0 "$WORKDIR/cut.mkv" | grep -q N/A ||
        fail "cut: every packet has a time"
    TEST_SCENE_REPAIR=1
    search 892 "$WORKDIR/cut.mkv" 'max_encoded_percent = 1\n'
    unset TEST_SCENE_REPAIR
    assert_log_not_contains "size cap disabled"
    assert_log_contains "over max_encoded_percent"
}
spawn case_cut

test_done
