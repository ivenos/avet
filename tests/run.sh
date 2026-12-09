#!/bin/sh

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(dirname "$SCRIPT_DIR")"
CASES_DIR="$SCRIPT_DIR/suites"

export TEST_IMAGE="${TEST_IMAGE:-avet:test}"
export TOOLS_IMAGE="${TOOLS_IMAGE:-avet:fixture-tools}"
export VERBOSE=0

NO_BUILD=0
FILTER=""
FIXTURES_FROM=""
SHARD=""
CASE=""
JOBS=$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 2)

while [ $# -gt 0 ]; do
    case "$1" in
    --no-build) NO_BUILD=1 ;;
    --verbose) export VERBOSE=1 ;;
    --fixtures)
        FIXTURES_FROM="${2:-}"
        [ -d "$FIXTURES_FROM" ] || {
            printf "ERROR: --fixtures needs a folder, got '%s'\n" "$FIXTURES_FROM" >&2
            exit 2
        }
        shift
        ;;
    -j)
        JOBS="${2:-}"
        [ $# -lt 2 ] || shift
        ;;
    --shard)
        SHARD="${2:-}"
        [ $# -lt 2 ] || shift
        ;;
    --case)
        CASE="${2:-}"
        [ $# -lt 2 ] || shift
        ;;
    -h | --help)
        cat <<'EOF'
Builds the Docker images, generates fixtures in a temp dir, runs all test
cases. The fixtures directory is automatically removed on exit. All suites
start at once and share the slots for their cases.

Usage:
  ./tests/run.sh                    full run: build + fixtures + tests
  ./tests/run.sh --no-build         reuse existing images
  ./tests/run.sh --fixtures DIR     copy the fixtures from DIR instead of generating them
  ./tests/run.sh --verbose          print container logs on failure
  ./tests/run.sh -j 4               run at most 4 cases at once (default: one per CPU core)
  ./tests/run.sh --shard 2/4        run only the second of four equal shares of the cases
  ./tests/run.sh --case case_cut    run only case_cut, in the suites that have it
  ./tests/run.sh audio              filter: only tests matching "audio"

Environment:
  TEST_IMAGE       Docker image tag (default: avet:test)
  TOOLS_IMAGE      Fixture tools image tag (default: avet:fixture-tools)
EOF
        exit 0
        ;;
    -*)
        printf "ERROR: unknown option %s\n" "$1" >&2
        exit 2
        ;;
    *)
        [ -z "$FILTER" ] || {
            printf "ERROR: only one filter, got '%s' and '%s'\n" "$FILTER" "$1" >&2
            exit 2
        }
        FILTER="$1"
        ;;
    esac
    shift
done

case "$JOBS" in
'' | *[!0-9]* | 0)
    printf "ERROR: -j needs a number of at least 1, got '%s'\n" "$JOBS" >&2
    exit 2
    ;;
esac

case "$CASE" in
*[!A-Za-z0-9_]*)
    printf "ERROR: --case needs the name of a case function, got '%s'\n" "$CASE" >&2
    exit 2
    ;;
esac

SHARD_N=1
SHARDS=1
if [ -n "$SHARD" ]; then
    SHARD_N=${SHARD%%/*}
    SHARDS=${SHARD#*/}
    case "$SHARD_N:$SHARDS:$SHARD" in
    [1-9]*:[1-9]*:*/*) ;;
    *) SHARDS=0 ;;
    esac
    case "$SHARD_N$SHARDS" in *[!0-9]*) SHARDS=0 ;; esac
    if [ "$SHARDS" -eq 0 ] || [ "$SHARD_N" -gt "$SHARDS" ]; then
        printf "ERROR: --shard needs N/K with 1 <= N <= K, got '%s'\n" "$SHARD" >&2
        exit 2
    fi
fi

GREEN='\033[0;32m'
RED='\033[0;31m'
YELLOW='\033[0;33m'
NC='\033[0m'

if [ -n "$FILTER" ] && ! ls "$CASES_DIR" | sed -n 's/\.sh$//p' | grep -qF "$FILTER"; then
    printf "${RED}ERROR:${NC} filter '%s' matches no suite\n" "$FILTER"
    exit 2
fi

if [ -n "$CASE" ] && ! grep -q "^$CASE() {" "$CASES_DIR"/*.sh; then
    printf "${RED}ERROR:${NC} no suite has a case '%s'\n" "$CASE"
    exit 2
fi

if [ "$NO_BUILD" -eq 0 ]; then
    printf "=== Building %s and %s ===\n" "$TEST_IMAGE" "$TOOLS_IMAGE"
    docker build -t "$TEST_IMAGE" "$ROOT_DIR" || exit 1
    # From stdin: with tests/ as the context, docker would tar tests/local/ along with it.
    docker build -t "$TOOLS_IMAGE" - <"$SCRIPT_DIR/tools.Dockerfile" || exit 1
else
    for image in "$TEST_IMAGE" "$TOOLS_IMAGE"; do
        if ! docker image inspect "$image" >/dev/null 2>&1; then
            printf "${RED}ERROR:${NC} image %s not found (drop --no-build or build manually)\n" "$image"
            exit 1
        fi
    done
fi

TEST_IMAGE=$(docker image inspect -f '{{.Id}}' "$TEST_IMAGE") || exit 1
TOOLS_IMAGE=$(docker image inspect -f '{{.Id}}' "$TOOLS_IMAGE") || exit 1

FIXTURES_DIR=$(mktemp -d)
RESULTS=$(mktemp -d)
AVET_TEST_RUN=$$
trap 'rm -rf "$FIXTURES_DIR" "$RESULTS"; docker rm -f $(docker ps -aq --filter "label=avet-test-tools=$AVET_TEST_RUN") >/dev/null 2>&1' EXIT
# dash skips the EXIT trap when a signal ends the shell.
trap 'exit 130' INT TERM
export FIXTURES_DIR RESULTS CASES_DIR GREEN RED NC AVET_TEST_RUN

if [ -n "$FIXTURES_FROM" ]; then
    printf "\n=== Copying fixtures from %s ===\n" "$FIXTURES_FROM"
    cp -Rp "$FIXTURES_FROM/." "$FIXTURES_DIR" || exit 1
else
    printf "\n=== Generating fixtures ===\n"
    sh "$SCRIPT_DIR/fixtures.sh" || exit 1
fi

SKIP=0
for case_script in "$CASES_DIR"/*.sh; do
    [ -f "$case_script" ] || continue
    name=$(basename "$case_script" .sh)
    if [ -n "$FILTER" ] && ! echo "$name" | grep -qF "$FILTER"; then
        SKIP=$((SKIP + 1))
    elif [ -n "$CASE" ] && ! grep -q "^$CASE() {" "$case_script"; then
        SKIP=$((SKIP + 1))
    elif ! grep -q '^ *spawn ' "$case_script" &&
        [ $(($(printf %s "$name" | cksum | cut -d' ' -f1) % SHARDS + 1)) -ne "$SHARD_N" ]; then
        SKIP=$((SKIP + 1))
    else
        echo "$name"
    fi
done >"$RESULTS/suites"

AVET_TEST_SLOTS="$RESULTS/slots"
mkfifo "$AVET_TEST_SLOTS" || exit 1
exec 9<>"$AVET_TEST_SLOTS"
i=0
while [ "$i" -lt "$JOBS" ]; do
    echo >&9
    i=$((i + 1))
done
AVET_TEST_SHARD=$SHARD
AVET_TEST_CASE=$CASE
export AVET_TEST_SLOTS AVET_TEST_SHARD AVET_TEST_CASE

printf "\n=== avet Integration Test Suite (%s cases at once) ===\n\n" "$JOBS"

xargs -P 0 -I {} sh -c '
    trap "exit 130" INT TERM
    start=$(date +%s)
    sh "$CASES_DIR/$1.sh" > "$RESULTS/$1.out" 2>&1
    echo $? > "$RESULTS/$1.rc"
    if [ "$(cat "$RESULTS/$1.rc")" -eq 0 ]; then result="${GREEN}PASS${NC}"; else result="${RED}FAIL${NC}"; fi
    secs=$(( $(date +%s) - start ))
    printf "  %-40s%b %4ss\n" "$1" "$result" "$secs"
' _ {} <"$RESULTS/suites"

PASS=0
FAIL=0
while read -r name; do
    if [ "$(cat "$RESULTS/$name.rc" 2>/dev/null)" = 0 ]; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        printf "\n${RED}FAIL${NC} %s\n" "$name"
        while IFS= read -r line; do
            printf "    %s\n" "$line"
        done <"$RESULTS/$name.out"
    fi
done <"$RESULTS/suites"

printf "\n"
if [ "$SKIP" -gt 0 ]; then
    printf "=== Summary: ${GREEN}%d passed${NC}, ${RED}%d failed${NC}, ${YELLOW}%d skipped${NC} ===\n" \
        "$PASS" "$FAIL" "$SKIP"
else
    printf "=== Summary: ${GREEN}%d passed${NC}, ${RED}%d failed${NC} ===\n" "$PASS" "$FAIL"
fi
printf "\n"

# A run that executed nothing is not a passing run.
if [ "$((PASS + FAIL))" -eq 0 ]; then
    printf "${RED}ERROR:${NC} no test case ran\n"
    exit 2
fi

[ "$FAIL" -eq 0 ] && exit 0 || exit 1
