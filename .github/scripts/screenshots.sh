#!/bin/sh
# Rebuilds the status view animation in the README from a throwaway avet encoding generated sample clips.
set -eu

NAME=avet-screenshots
WORK="${AVET_SCREENSHOTS_DIR:-$HOME/.cache/avet-screenshots}"
ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
GPUS="${GPUS-all}"
COLS=80
# The tags latest and noble have stood still since August 2024.
BROWSER_IMAGE="${PLAYWRIGHT_IMAGE:-mcr.microsoft.com/playwright:v$(curl -fsS https://registry.npmjs.org/-/package/playwright/dist-tags | sed -n 's/.*"latest":"\([0-9.]*\)".*/\1/p')-noble}"
# The image carries the browsers but not the library, and the two have to be the same release.
BROWSER_VERSION=$(printf '%s' "$BROWSER_IMAGE" | sed -n 's/.*:v\([0-9.]*\).*/\1/p')
: "${BROWSER_VERSION:?no Playwright version in $BROWSER_IMAGE}"
FONT_VERSION="${FONT_VERSION:-$(curl -fsS https://download.gnome.org/sources/adwaita-fonts/cache.json | python3 -c '
import json, sys
versions = [v for v in json.load(sys.stdin)[2]["adwaita-fonts"] if v.replace(".", "").isdigit()]
print(max(versions, key=lambda v: [int(p) for p in v.split(".")]))')}"

cleanup() {
    docker rm -fv "$NAME" >/dev/null 2>&1 || true
    docker rmi "$NAME" >/dev/null 2>&1 || true
    rm -rf "$WORK/input" "$WORK/output" "$WORK/frames"
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT TERM

echo "== image =="
cleanup
docker build -t "$NAME" "$ROOT"

echo "== clips =="
mkdir -p "$WORK/input/movies" "$WORK/input/shows" "$WORK/output" "$WORK/frames" "$WORK/browser"
cat >"$WORK/input/movies/encode.toml" <<'EOF'
encoder = "svt-av1"

[encoder_params]
preset = 6
lp = 3

[target_quality]
jod = 9.5
max_cambi = 5
probe_preset = 6

[scene_detection]
extra_split = 96
EOF
cat >"$WORK/input/shows/encode.toml" <<'EOF'
encoder = "svt-av1"

[encoder_params]
preset = 6
crf = 30
lp = 3
EOF
# x265 calls set_mempolicy, which Docker's seccomp profile allows only with CAP_SYS_NICE.
docker run --rm --security-opt label=disable --cap-add SYS_NICE --user "$(id -u):$(id -g)" \
    -v "$WORK/input:/input" --entrypoint sh "$NAME" -c '
set -e
hdr="colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400:hdr10=1:log-level=error"
clip() {
    ffmpeg -nostdin -y -hide_banner -loglevel error \
        -f lavfi -i "$3,noise=alls=10:allf=t:all_seed=1,format=yuv420p10le" -t "$2" \
        -f lavfi -i "sine=frequency=440:sample_rate=48000" -t "$2" -ac 2 \
        -c:v libx265 -preset ultrafast -crf 14 -x265-params "$hdr" \
        -color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc -c:a flac "$1"
}
cut() {
    ffmpeg -nostdin -y -hide_banner -loglevel error -i "$1" -map 0 -c copy -t "$2" "$3"
}
clip "/input/movies/Aurora (2021).mkv" 12 "testsrc2=s=1920x1080:r=24"
clip "/input/movies/Coastline (2023).mkv" 150 "testsrc2=s=1920x1080:r=24"
clip "/input/movies/Harbor Lights (2020).mkv" 40 "smptehdbars=s=1920x1080:r=24"
cut "/input/movies/Coastline (2023).mkv" 95 "/input/shows/Ridgeline S01E01.mkv"
cut "/input/movies/Coastline (2023).mkv" 110 "/input/shows/Ridgeline S01E02.mkv"'

echo "== avet =="
docker run -d --name "$NAME" --security-opt label=disable --user "$(id -u):$(id -g)" --cpus 12 \
    ${GPUS:+--gpus "$GPUS"} -v "$WORK/input:/input" -v "$WORK/output:/output" -e POLL_INTERVAL=5 "$NAME" >/dev/null

printf 'waiting until a third of the second film is done'
i=0
until docker exec "$NAME" status 2>/dev/null | awk '
    /Coastline/ { film = 1 }
    film && match($0, /chunk +[0-9]+\/[0-9]+/) { split(substr($0, RSTART + 5, RLENGTH - 5), chunks, "/"); exit }
    END { exit !(chunks[2] && chunks[1] * 3 >= chunks[2]) }'; do
    i=$((i + 1))
    if [ "$i" -gt 600 ] || [ "$(docker inspect -f '{{.State.Running}}' "$NAME")" != true ]; then
        echo
        docker logs --tail 20 "$NAME" >&2
        echo "avet did not encode a third of the second film" >&2
        exit 1
    fi
    printf '.'
    sleep 2
done
echo

echo "== recording =="
script -q -c "stty rows 40 cols $COLS; timeout 45 docker exec -it $NAME status" "$WORK/status.raw" >/dev/null
docker rm -fv "$NAME" >/dev/null

echo "== animation =="
if [ ! -f "$WORK/fonts/$FONT_VERSION" ]; then
    rm -rf "$WORK/fonts"
    mkdir -p "$WORK/fonts"
    curl -fsSL "https://download.gnome.org/sources/adwaita-fonts/${FONT_VERSION%%.*}/adwaita-fonts-$FONT_VERSION.tar.xz" |
        tar -xJ -C "$WORK/fonts" --strip-components=2 \
            "adwaita-fonts-$FONT_VERSION/mono/AdwaitaMono-Regular.ttf" "adwaita-fonts-$FONT_VERSION/mono/AdwaitaMono-Bold.ttf"
    touch "$WORK/fonts/$FONT_VERSION"
fi

cat >"$WORK/browser/shot.mjs" <<'EOF'
import { chromium } from 'playwright';
import fs from 'node:fs';

const [raw, outDir, cols] = process.argv.slice(2);
const withoutKeyHint = frame => frame.slice(0, frame.lastIndexOf('\r\n'));
const frames = fs.readFileSync(raw, 'utf8').split('\x1b[H').slice(1)
    .map(frame => withoutKeyHint(frame.replace(/\x1b\[\?[0-9;]*[hl]/g, '')));
const rows = Math.max(...frames.map(frame => frame.split('\n').length));
const font = (file, weight) =>
    `@font-face{font-family:Term;font-weight:${weight};src:url(data:font/ttf;base64,${fs.readFileSync(file).toString('base64')})}`;

// SwiftShader gives headless Chromium WebGL, and the WebGL renderer draws box-drawing characters as joined lines.
const browser = await chromium.launch({ args: ['--use-angle=swiftshader', '--enable-unsafe-swiftshader'] });
// The WebGL renderer scales a second time at a deviceScaleFactor above 1.
const page = await browser.newPage({ deviceScaleFactor: 1, viewport: { width: 2200, height: 1200 }, locale: 'en-US' });
await page.setContent(`<!doctype html><meta charset=utf-8><style>
    ${font('/w/fonts/AdwaitaMono-Regular.ttf', 400)}${font('/w/fonts/AdwaitaMono-Bold.ttf', 700)}
    ${fs.readFileSync('node_modules/@xterm/xterm/css/xterm.css', 'utf8')}
    body{margin:0;background:transparent}
    #shot{display:inline-block;padding:40px 56px 72px}
    #win{border-radius:22px;overflow:hidden;background:#1e1e1e;padding:30px 40px 34px;box-shadow:0 0 0 2px #34343a,0 24px 60px rgba(0,0,0,.45)}
    </style>
    <div id=shot><div id=win><div id=t></div></div></div>`);
await page.addScriptTag({ path: 'node_modules/@xterm/xterm/lib/xterm.js' });
await page.addScriptTag({ path: 'node_modules/@xterm/addon-webgl/lib/addon-webgl.js' });
await page.evaluate(async ({ cols, rows }) => {
    await document.fonts.load('30px Term');
    await document.fonts.load('bold 30px Term');
    window.term = new Terminal({
        cols, rows, fontFamily: 'Term', fontSize: 30,
        theme: { background: '#1e1e1e', foreground: '#deddda' }, cursorInactiveStyle: 'none',
    });
    term.open(document.getElementById('t'));
    term.loadAddon(new WebglAddon.WebglAddon());
    await new Promise(done => term.write('\x1b[?25l', done));
}, { cols: +cols, rows });
for (const [i, frame] of frames.entries()) {
    await page.evaluate(frame => new Promise(done => term.write('\x1b[H' + frame, done)), frame);
    await page.waitForTimeout(50);
    await page.locator('#shot').screenshot({ path: `${outDir}/${String(i).padStart(4, '0')}.png`, omitBackground: true });
}
await browser.close();
console.log(`${frames.length} frames`);
EOF

docker run --rm --security-opt label=disable --ipc=host -e DEBIAN_FRONTEND=noninteractive -e DEBCONF_NOWARNINGS=yes \
    -e USER_ID="$(id -u)" -e GROUP_ID="$(id -g)" -e BROWSER_VERSION="$BROWSER_VERSION" -e COLS="$COLS" \
    -v "$WORK:/w" -v "$ROOT/.github/assets:/out" -w /w/browser "$BROWSER_IMAGE" sh -c '
set -e
apt-get update -qq >/dev/null
apt-get install -qq -y --no-install-recommends libavif-bin >/dev/null
as_user() { setpriv --reuid="$USER_ID" --regid="$GROUP_ID" --clear-groups env HOME=/tmp "$@"; }
[ -f "node_modules/.playwright-$BROWSER_VERSION" ] || {
    rm -rf node_modules
    as_user npm install --no-audit --no-fund --silent "playwright@$BROWSER_VERSION" @xterm/xterm @xterm/addon-webgl
    as_user touch "node_modules/.playwright-$BROWSER_VERSION"
}
as_user node shot.mjs /w/status.raw /w/frames "$COLS"
echo "encoding the animation, this takes a few minutes"
as_user avifenc -q 80 -s 0 -d 10 -y 444 --cicp 1/13/6 --ignore-exif --ignore-xmp --fps 4 /w/frames/*.png /out/status.avif >/dev/null'

ls -l "$ROOT/.github/assets/status.avif"
