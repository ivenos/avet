#!/bin/sh
# What a user sees of a running avet: the log at its default level and `status`.
. "$(dirname "$0")/../lib.sh"

WORKDIR=$(test_workdir)

setup() { # NAME PROFILE
    I="$WORKDIR/$1/in"
    O="$WORKDIR/$1/out"
    mkdir -p "$I/p" "$O"
    printf '%b' "$2" >"$I/p/encode.toml"
}

# a file queued by the rescan during a job and gone when the job ends leaves the queue once avet is idle
case_gone_from_queue() {
    setup gone 'encoder = "svt-av1"\n[encoder_params]\npreset = 2\ncrf = 40\n[scene_detection]\nextra_split = 24\n'
    cp "$FIXTURES_DIR/pattern.mkv" "$I/p/first.mkv"
    TEST_CPUS=0.25 start_avet "$I" "$O" 6
    wait_for_log "[first] starting" 120 || fail "gone: the job did not start"
    cp "$FIXTURES_DIR/sdr_simple.mkv" "$I/p/late.mkv"
    waited=0
    while :; do
        frame=$(docker exec "$AVET_CID" status 2>&1)
        case $frame in *"─ next ─"*"│ late.mkv "*) break ;; esac
        if [ "$waited" -ge 60 ] || docker logs "$AVET_CID" 2>&1 | grep -qF "[first] done:"; then
            fail "gone: late.mkv was not queued while the job ran"
            break
        fi
        sleep 1
        waited=$((waited + 1))
    done
    wait_for_log "[first] done:" 600 || fail "gone: the job did not finish"
    rm -f "$I/p/late.mkv"
    sleep 10
    frame=$(docker exec "$AVET_CID" status 2>&1)
    case $frame in
    *"waiting for files"*) ;;
    *) fail "gone: avet is not idle: $frame" ;;
    esac
    case $frame in *"late.mkv"* | *"queued"*) fail "gone: a file that is gone stays queued: $frame" ;; esac
    kill_avet
    assert_log_not_contains "[late] starting"
}
spawn case_gone_from_queue

# at the default level the log holds what avet found and decided, not its steps and probes
case_short_log() {
    setup short 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 9.0\nmin_crf = 10\nmax_probes = 3\n'
    ffmpeg -nostdin -y -hide_banner -loglevel error -f lavfi -i "testsrc2=size=320x180:rate=24" \
        -frames:v 24 -pix_fmt yuv420p -c:v ffv1 "$I/p/test.mkv"
    TEST_RUST_LOG=info TEST_SOFTWARE_GPU=1 run_avet "$I" "$O" "$O/test.mkv" 600 || fail "short log: no output"
    assert_log_contains " INFO avet started "
    assert_log_contains " INFO [test] starting /input/p/test.mkv"
    assert_log_contains " INFO [test] 1 chunk"
    assert_log_contains " INFO [test] workers: "
    assert_log_contains " INFO [test] encoder args: "
    assert_log_contains " INFO [test] target quality: JOD 9 floor"
    assert_log_contains " INFO [test] encoding: 1 chunk, "
    assert_log_contains " INFO [test] chunk 00001 target crf "
    assert_log_contains " INFO [test] done: "
    assert_log_not_contains "] indexing"
    assert_log_not_contains "] scene detection"
    assert_log_not_contains "probe 1/"
    assert_log_not_contains "] chunk 1/1 - "
    assert_log_not_contains "] merging chunks"
    assert_log_not_contains "] processing audio"
    assert_log_not_contains "] muxing to"
    assert_log_not_contains "] validating output"
    assert_log_not_contains "job(s) queued"
    assert_log_not_contains "DEBUG"
}
spawn case_short_log

# status prints one frame of the job at work and of the file behind it, and fails where no avet runs
case_status() {
    setup status 'encoder = "svt-av1"\n[encoder_params]\npreset = 4\ncrf = 40\n[scene_detection]\nextra_split = 24\n'
    cp "$FIXTURES_DIR/pattern.mkv" "$I/p/first.mkv"
    cp "$FIXTURES_DIR/sdr_simple.mkv" "$I/p/second.mkv"
    TEST_CPUS=0.5 start_avet "$I" "$O" 2
    wait_for_log "[first] encoding:" 240 || fail "status: the job did not get to the encode"
    waited=0
    while [ "$waited" -lt 30 ]; do
        frame=$(docker exec "$AVET_CID" status 2>&1)
        rc=$?
        case $frame in *"worker 1   chunk"*) break ;; esac
        sleep 1
        waited=$((waited + 1))
    done
    [ "$rc" = 0 ] || fail "status: exited with $rc beside a running avet"
    for part in "▶▶ avet" "watching /input · 1 queued" "│ first.mkv " "AV1 " "● encode" "worker 1   chunk" "─ next ─" "│ second.mkv "; do
        case $frame in
        *"$part"*) ;;
        *) fail "status: the frame does not show: $part" ;;
        esac
    done
    case $frame in *"$_ESC"*) fail "status: the frame for a pipe holds escape codes" ;; esac

    elsewhere=$(docker exec -e OUTPUT_DIR=/tmp "$AVET_CID" status 2>&1)
    rc=$?
    [ "$rc" != 0 ] || fail "status: exited with 0 for a folder no avet works on"
    case $elsewhere in
    *"no avet is running for /tmp"*) ;;
    *) fail "status: a folder no avet works on is answered with: $elsewhere" ;;
    esac
    kill_avet

    alone=$(docker run --rm --label "avet-test-tools=${AVET_TEST_RUN:-$$}" "$TEST_IMAGE" status 2>&1)
    rc=$?
    [ "$rc" != 0 ] || fail "status: exited with 0 without a running avet"
    case $alone in
    *"no avet is running for /output"*) ;;
    *) fail "status: without a running avet the answer is: $alone" ;;
    esac
}
spawn case_status

# target quality probes leave the job's progress alone: while its only chunk is probed, the job stays at 0 %
case_probes_no_progress() {
    setup probes 'encoder = "svt-av1"\n[encoder_params]\npreset = 12\n[target_quality]\njod = 9.0\nmax_probes = 3\n'
    ffmpeg -nostdin -y -hide_banner -loglevel error -f lavfi -i "testsrc2=size=320x180:rate=24" \
        -frames:v 24 -pix_fmt yuv420p -c:v ffv1 "$I/p/test.mkv"
    TEST_SOFTWARE_GPU=1 start_avet "$I" "$O" 2
    seen=0
    waited=0
    while [ "$waited" -lt 600 ]; do
        frame=$(docker exec "$AVET_CID" status 2>&1)
        docker logs "$AVET_CID" 2>&1 | grep -qF "] chunk 00001 target crf " && break
        case $frame in
        *"probing"* | *"measuring"*)
            seen=1
            case $frame in
            *" 0 %"*) ;;
            *)
                fail "probes: the job moves on while its chunk is probed: $frame"
                break
                ;;
            esac
            ;;
        esac
        sleep 0.5
        waited=$((waited + 1))
    done
    [ "$seen" = 1 ] || fail "probes: no frame showed a probe"
    kill_avet
}
spawn case_probes_no_progress

test_done
