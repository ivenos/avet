//! What avet reads off its tools: a release that words one of these differently fails here.

use std::collections::BTreeSet;

use avet_tests::number;
use avet_tests::{T, copy, nonempty, read};
use regex::Regex;
use rstest::rstest;

use crate::t;

const ENCODERS: [&str; 3] = ["SvtAv1EncApp", "SvtAv1EncApp-hdr", "SvtAv1EncApp-essential"];

const MODEL: &str = r#"{"avet":{"name":"avet","resolution":[320,240],"colorspace":"sRGB","viewing_distance_meters":0.7472,"diagonal_size_inches":30.000,"max_luminance":200,"contrast":1000000,"E_ambient":10,"k_refl":0.005}}"#;

fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(pattern)
        .unwrap_or_else(|error| panic!("pattern {pattern}: {error}"))
        .is_match(text)
}

fn cvvdp(t: &T, model_key: &str, gpu_id: &str) -> String {
    let dir = &t.dir;
    t.tool("FFVship")
        .arg("-s")
        .arg(dir.join("src.mkv"))
        .arg("-e")
        .arg(dir.join("SvtAv1EncApp.ivf"))
        .arg("--source-index")
        .arg(dir.join("src.ffindex"))
        .args("-m CVVDP --start 0 --encoded-offset -0 --displayModel")
        .arg(model_key)
        .arg("--displayConfig")
        .arg(MODEL)
        .arg("--gpu-id")
        .arg(gpu_id)
        .arg("--json")
        .arg(dir.join("cvvdp.json"))
        .output()
        .stderr
}

fn type_after_exception(report: &str) -> String {
    let mut previous = "";
    for line in report.split('\n') {
        if previous == "VshipException" {
            return line.split(':').next().unwrap_or_default().to_string();
        }
        previous = line;
    }
    String::new()
}

#[rstest]
fn shared_source(t: T) {
    let w = |name: &str| t.dir.join(name);
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x240:rate=24 -frames:v 12 -pix_fmt yuv420p -c:v ffv1")
        .arg(w("src.mkv"))
        .output();
    t.ff()
        .arg("-i")
        .arg(w("src.mkv"))
        .args("-f yuv4mpegpipe")
        .arg(w("src.y4m"))
        .output();
    if !nonempty(&w("src.y4m")) {
        t.fail("tools: could not build the source");
        return;
    }

    // the encoders say "Encoding" once they took their arguments, which names the one to blame
    for encoder in ENCODERS {
        let says_encoding = |preset: &str, file: &str| {
            t.tool(encoder)
                .arg(preset)
                .args("12 --crf 45 -i")
                .arg(w("src.y4m"))
                .arg("-b")
                .arg(w(file))
                .both()
                .lines()
                .any(|line| line.starts_with("Encoding"))
        };
        if !says_encoding("--preset", &format!("{encoder}.ivf")) {
            t.fail(format!("{encoder}: no 'Encoding' line on a good run"));
        }
        if says_encoding("--prest", "refused.ivf") {
            t.fail(format!(
                "{encoder}: an 'Encoding' line although it refused its arguments"
            ));
        }
    }
    if !nonempty(&w("SvtAv1EncApp.ivf")) {
        t.fail("tools: could not build the encode");
        return;
    }

    // ffmpeg: a reader gone is "Broken pipe", and the summaries of idet and cropdetect
    if !t
        .tool("sh")
        .arg("-c")
        .arg("exec 3>&1; ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i testsrc2=size=320x240:rate=24 \\\n    -frames:v 100 -f yuv4mpegpipe pipe:1 2>&3 | head -c 100 >/dev/null")
        .stdout()
        .contains("Broken pipe")
    {
        t.fail("ffmpeg: no 'Broken pipe' once its reader is gone");
    }
    if !matches(
        "Multi frame detection: TFF: *[0-9]+ BFF: *[0-9]+ Progressive: *[0-9]+",
        &t.ffmpeg()
            .args("-nostdin -hide_banner -i")
            .arg(w("src.mkv"))
            .args("-map 0:v:0 -vf idet -f null -")
            .both(),
    ) {
        t.fail("ffmpeg idet: no 'Multi frame detection: TFF: <n> BFF: <n> Progressive: <n>' line");
    }
    if !t
        .ffmpeg()
        .args("-nostdin -hide_banner -i")
        .arg(w("src.mkv"))
        .args("-map 0:v:0 -vf cropdetect=0.094:2:0 -f null -")
        .both()
        .split('\n')
        .any(|line| line.ends_with(" crop=320:240:0:0"))
    {
        t.fail("ffmpeg cropdetect: no 'crop=W:H:X:Y' at the end of a line");
    }

    // ffmpeg bwdif: enable decides at the frame it takes in, while it puts out the one before
    let untouched: String = t
        .ffmpeg()
        .args("-nostdin -hide_banner -loglevel error -f yuv4mpegpipe -i")
        .arg(w("src.y4m"))
        .args("-f yuv4mpegpipe -i")
        .arg(w("src.y4m"))
        .args("-lavfi [0:v]bwdif=mode=send_frame:parity=tff:deint=all:enable='not(between(n,4,6))',settb=1,setpts=N[a];[1:v]settb=1,setpts=N[b];[a][b]psnr=stats_file=-")
        .args("-fps_mode passthrough -f null -")
        .stdout()
        .lines()
        .filter(|line| line.contains("psnr_y:inf"))
        .map(|line| {
            let first = line.split_whitespace().next().unwrap_or_default();
            format!(
                "{} ",
                number(first.split(':').nth(1).unwrap_or_default()) as i64 - 1
            )
        })
        .collect();
    if untouched != "3 4 5 " {
        t.fail(format!(
            "ffmpeg bwdif: enable='not(between(n,4,6))' left the frames '{untouched}' alone, expected 3 4 5"
        ));
    }

    // ffmpeg and mkvmerge on a full disk
    if !t
        .ffmpeg()
        .args("-nostdin -hide_banner -loglevel error -y -i")
        .arg(w("src.mkv"))
        .args("-map 0:v:0 -c copy -f matroska /dev/full")
        .both()
        .contains("No space left")
    {
        t.fail("ffmpeg: no 'No space left' on a full disk");
    }
    if !t
        .mkvmerge()
        .args("--ui-language en_US -o /dev/full")
        .arg(w("src.mkv"))
        .both()
        .contains("No space left")
    {
        t.fail("mkvmerge: no 'No space left' on a full disk");
    }
    // FFVship: one cumulative CVVDP score per frame, for the display config target_quality.rs writes
    let _ = std::fs::remove_file(w("cvvdp.json"));
    cvvdp(&t, "avet", "0");
    let scores: String = read(&w("cvvdp.json"))
        .chars()
        .filter(|c| *c != ' ' && *c != '\n')
        .collect();
    let rows = Regex::new(r"\[[0-9]+(\.[0-9]+)?\]")
        .unwrap()
        .find_iter(&scores)
        .count();
    if rows != 12 {
        t.fail(format!(
            "FFVship CVVDP json: expected 12 rows of one score, got {rows} in: {}",
            read(&w("cvvdp.json")).trim_end_matches('\n')
        ));
    }
    let last = Regex::new(r"[0-9]+(\.[0-9]+)?\]\]$")
        .unwrap()
        .find(&scores)
        .map(|found| found.as_str().replace(']', ""))
        .unwrap_or_default();
    if !last
        .parse::<f64>()
        .is_ok_and(|jod| jod > 0.0 && jod <= 10.0)
    {
        t.fail(format!(
            "FFVship CVVDP json: the last score '{last}' is no JOD"
        ));
    }

    // Vship's errors: the type on the line after VshipException
    let got = type_after_exception(&cvvdp(&t, "nope", "0"));
    if got != "BadDisplayModel" {
        t.fail(format!(
            "FFVship: an unknown display model reports '{got}', expected BadDisplayModel"
        ));
    }
    let got = type_after_exception(&cvvdp(&t, "avet", "99"));
    if got != "BadDeviceArgument" {
        t.fail(format!(
            "FFVship: a GPU that is not there reports '{got}', expected BadDeviceArgument"
        ));
    }
    let got = type_after_exception(
        &avet_tests::docker()
            .args("exec -e VK_DRIVER_FILES=/nonexistent.json -e VK_ICD_FILENAMES=/nonexistent.json")
            .arg(t.tools_container())
            .args("FFVship --list-gpu")
            .both(),
    );
    if got != "InternalError" {
        t.fail(format!(
            "FFVship: no Vulkan driver reports '{got}', expected InternalError"
        ));
    }
    for kind in [
        "OutOfVRAM",
        "OutOfRAM",
        "InternalError",
        "DeviceCountError",
        "NoDeviceDetected",
        "BadDeviceArgument",
        "BadDeviceCode",
    ] {
        if !t
            .tool("grep")
            .arg("-qaF")
            .arg(format!("{kind}: "))
            .arg("/usr/local/lib/libvship.so")
            .ok()
        {
            t.fail(format!("libvship: no error type {kind}"));
        }
    }
    if !t
        .tool("grep")
        .arg("-qaF")
        .arg("Pinned buffer allocation failed")
        .arg("/usr/local/bin/FFVship")
        .ok()
    {
        t.fail("FFVship: no message about a failed pinned buffer");
    }

    // vmaf: the three CAMBI scores per frame, the encode's own under a name that takes the options
    t.ff()
        .arg("-i")
        .arg(w("SvtAv1EncApp.ivf"))
        .args("-pix_fmt yuv420p -f yuv4mpegpipe")
        .arg(w("enc.y4m"))
        .output();
    for feature in ["cambi=full_ref=true", "cambi=full_ref=true:eotf=pq"] {
        let _ = std::fs::remove_file(w("cambi.json"));
        t.tool("vmaf")
            .arg("--reference")
            .arg(w("src.y4m"))
            .arg("--distorted")
            .arg(w("enc.y4m"))
            .args("--no_prediction --feature")
            .arg(feature)
            .args("--json --output")
            .arg(w("cambi.json"))
            .output();
        let scores = read(&w("cambi.json"));
        let frames = scores.matches("\"frameNum\"").count();
        if frames != 12 {
            t.fail(format!("vmaf {feature}: expected 12 frames, got {frames}"));
        }
        let keys: BTreeSet<&str> = Regex::new(r#""(cambi[a-z_]*)""#)
            .unwrap()
            .captures_iter(&scores)
            .filter_map(|found| found.get(1).map(|key| key.as_str()))
            .collect();
        let listed: String = keys.iter().map(|key| format!("{key} ")).collect();
        if !keys.contains("cambi_full_reference") {
            t.fail(format!(
                "vmaf {feature}: no cambi_full_reference among: {listed}"
            ));
        }
        let own = keys
            .iter()
            .filter(|key| {
                !key.starts_with("cambi_source") && !key.starts_with("cambi_full_reference")
            })
            .count();
        if own != 1 {
            t.fail(format!(
                "vmaf {feature}: expected one score of the encode itself among: {listed}"
            ));
        }
    }
}

// ffmpeg: the flag columns of -codecs and -encoders, which avet reads by position
#[rstest]
fn ffmpeg_flag_columns(t: T) {
    let codecs = t.ffmpeg().args("-hide_banner -codecs").stdout();
    let encoders = t.ffmpeg().args("-hide_banner -encoders").stdout();
    let flags_of = |listing: &str, name: &str| {
        listing
            .lines()
            .map(|line| line.split_whitespace())
            .find_map(|mut fields| {
                let flags = fields.next();
                flags.filter(|_| fields.next() == Some(name))
            })
            .unwrap_or_default()
            .to_string()
    };
    let flags = flags_of(&codecs, "flac");
    if !matches("^D.A..S$", &flags) {
        t.fail(format!(
            "ffmpeg -codecs: flac has the flags '{flags}', expected D?A??S"
        ));
    }
    let flags = flags_of(&codecs, "aac");
    if !matches("^D.A..[^S]$", &flags) {
        t.fail(format!(
            "ffmpeg -codecs: aac has the flags '{flags}', expected D?A?? without S"
        ));
    }
    let flags = flags_of(&encoders, "libopus");
    if !matches("^A.....$", &flags) {
        t.fail(format!(
            "ffmpeg -encoders: libopus has the flags '{flags}', expected A and five more"
        ));
    }
}

// ffprobe: the layout ffmpeg mixes 7.1 down to for E-AC-3, and none for PCM in Matroska
#[rstest]
fn ffprobe_channel_layouts(t: T) {
    let w = |name: &str| t.dir.join(name);
    t.ff()
        .args("-f lavfi -i sine=frequency=440:duration=1 -af aformat=channel_layouts=7.1 -c:a pcm_s16le")
        .arg(w("pcm.mkv"))
        .output();
    t.ff()
        .arg("-i")
        .arg(w("pcm.mkv"))
        .args("-map 0:a:0 -c:a eac3")
        .arg(w("eac3.mkv"))
        .output();
    for (file, want) in [
        ("pcm.mkv", r#"{"channels":8}"#),
        ("eac3.mkv", r#"{"channels":6,"channel_layout":"5.1(side)"}"#),
    ] {
        let got = t
            .ffprobe()
            .args("-v error -select_streams a:0 -show_entries stream=channels,channel_layout -of json")
            .arg(w(file))
            .stdout()
            .replace([' ', '\n'], "");
        if !got.contains(want) {
            t.fail(format!("ffprobe: {file} has '{got}', expected {want}"));
        }
    }
}

// ffprobe: the packets an MP4 edit list cuts off carry the flag D
#[rstest]
fn ffprobe_edit_list_flag(t: T) {
    let flag = Regex::new(r#""flags": "[^"]*D"#).unwrap();
    let dropped = t
        .ffprobe()
        .args("-v error -select_streams v:0 -show_entries packet=pts,flags -of json")
        .arg(t.fixture("gop_cut.mp4"))
        .stdout()
        .lines()
        .filter(|line| flag.is_match(line))
        .count();
    if dropped != 8 {
        t.fail(format!(
            "ffprobe: {dropped} packets of gop_cut.mp4 carry the flag D, expected 8"
        ));
    }
}

// ffprobe: an MP4 track name comes as the tag name, not title
#[rstest]
fn ffprobe_mp4_track_name(t: T) {
    let mp4 = t.dir.join("named.mp4");
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("pattern.mkv"))
        .args("-t 1 -map 0:a:0 -c:a aac -metadata:s:a:0")
        .arg("title=English Stereo")
        .arg(&mp4)
        .ok()
    {
        t.fail("could not build the MP4");
    }
    let tags = t
        .ffprobe()
        .args("-v error -select_streams a:0 -show_entries stream_tags=name,title -of default=nw=1")
        .arg(&mp4)
        .stdout();
    if tags.trim() != "TAG:name=English Stereo" {
        t.fail(format!(
            "ffprobe: the MP4 track name reads '{}', expected 'TAG:name=English Stereo'",
            tags.trim()
        ));
    }
}

// ffprobe: an M2TS track that starts after what ffprobe reads by default has no channels until a deeper probe
#[rstest]
fn ffprobe_late_m2ts_track(t: T) {
    let source = t.dir.join("late.m2ts");
    if !t
        .ffmpeg()
        .args("-y -hide_banner -loglevel error -i")
        .arg(t.fixture("pattern.mkv"))
        .args("-itsoffset 8 -i")
        .arg(t.fixture("pattern.mkv"))
        .args("-map 0:v -map 0:a:0 -map 1:a:0 -t 10 -c:v copy -c:a:0 ac3 -c:a:1 eac3")
        .args("-mpegts_m2ts_mode 1")
        .arg(&source)
        .ok()
    {
        t.fail("could not build the M2TS");
    }
    let channels = |options: &str| {
        t.ffprobe()
            .args("-v error")
            .args(options)
            .args("-select_streams a:1 -show_entries stream=channels -of csv=p=0")
            .arg(&source)
            .stdout()
            .trim()
            .to_string()
    };
    let got = channels("");
    if got != "0" {
        t.fail(format!(
            "ffprobe: the late track has '{got}' channels by default, expected '0'"
        ));
    }
    let got = channels("-analyzeduration 300M -probesize 1G");
    if got != "2" {
        t.fail(format!(
            "ffprobe: the deeper probe gives the late track '{got}' channels, expected '2'"
        ));
    }
}

// ffmpeg: an AV1 track's first packet with dump_extra, an av1C or an OBU first, where avet finds the sequence header
#[rstest]
fn ffmpeg_av1_first_packet(t: T) {
    let data = t
        .ffmpeg()
        .args("-hide_banner -loglevel error -nostdin -i")
        .arg(t.fixture("av1_grain.mkv"))
        .args("-map 0:v:0 -c copy -frames:v 1 -bsf:v dump_extra=freq=all -f data pipe:1")
        .bytes();
    let first_obu = if data.first().is_some_and(|byte| byte & 0x80 != 0) {
        data.get(4)
    } else {
        data.first()
    };
    if first_obu != Some(&0x0a) {
        t.fail(format!(
            "ffmpeg: the first packet of av1_grain.mkv starts {:02x?}, expected a sequence header OBU first or after an av1C",
            &data[..data.len().min(8)]
        ));
    }
}

// ffmpeg: AV1 film grain lands in the picture, and with -export_side_data film_grain stays out of it as frame side data of the type avet looks for
#[rstest]
fn ffmpeg_av1_film_grain(t: T) {
    let source = t.fixture("av1_grain.mkv");
    let frames = t
        .ffprobe()
        .args("-v error -export_side_data film_grain -select_streams v:0 -show_entries frame=media_type:frame_side_data=side_data_type -of compact=p=0:nk=1")
        .arg(&source)
        .stdout();
    let exported: String = frames
        .lines()
        .map(|frame| match frame {
            "video" => '-',
            "video|Film grain parameters" => 'g',
            _ => '?',
        })
        .collect();
    let md5 = |input: &str| -> Vec<String> {
        t.ffmpeg()
            .args("-nostdin -hide_banner -loglevel error")
            .args(input)
            .arg("-i")
            .arg(&source)
            .args("-map 0:v:0 -f framemd5 -")
            .stdout()
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(str::to_string)
            .collect()
    };
    let (applied, left_out) = (md5(""), md5("-export_side_data film_grain"));
    let changed: String = (0..applied.len().max(left_out.len()))
        .map(|n| {
            if applied.get(n) == left_out.get(n) {
                '-'
            } else {
                'g'
            }
        })
        .collect();
    let expected = format!("{}{}", "g".repeat(36), "-".repeat(12));
    if exported != expected || changed != expected {
        t.fail(format!(
            "ffmpeg: frames of av1_grain.mkv with exported film grain '{exported}', changed by it '{changed}', expected '{expected}'"
        ));
    }
}

// ffprobe: the side data the HDR detection reads, by type, field and form of the value
#[rstest]
fn ffprobe_hdr_side_data(t: T) {
    let dv = t.fixture("dv81_hdr10plus.mkv");
    let frame_side = t
        .ffprobe()
        .args("-v error -select_streams v:0 -read_intervals %+#1 -show_frames -show_entries frame=side_data_list -of json")
        .arg(&dv)
        .stdout();
    let stream_side = t
        .ffprobe()
        .args("-v error -select_streams v:0 -show_entries stream_side_data=dv_profile,dv_bl_signal_compatibility_id -of json")
        .arg(&dv)
        .stdout();
    for field in [
        "red_x",
        "red_y",
        "green_x",
        "green_y",
        "blue_x",
        "blue_y",
        "white_point_x",
        "white_point_y",
        "min_luminance",
        "max_luminance",
    ] {
        if !matches(&format!(r#""{field}": "[0-9]+/[0-9]+""#), &frame_side) {
            t.fail(format!(
                "ffprobe: no fraction {field} in the frame side data"
            ));
        }
    }
    for field in ["max_content", "max_average", "vdr_rpu_profile"] {
        if !matches(&format!(r#""{field}": [0-9]+"#), &frame_side) {
            t.fail(format!("ffprobe: no number {field} in the frame side data"));
        }
    }
    for field in ["dv_profile", "dv_bl_signal_compatibility_id"] {
        if !matches(&format!(r#""{field}": [0-9]+"#), &stream_side) {
            t.fail(format!(
                "ffprobe: no number {field} in the stream side data"
            ));
        }
    }
    for kind in ["hdr10+", "dolby"] {
        if !frame_side
            .lines()
            .filter(|line| line.contains("\"side_data_type\": "))
            .any(|line| line.to_ascii_lowercase().contains(kind))
        {
            t.fail(format!(
                "ffprobe: no frame side data type that names {kind}"
            ));
        }
    }
}

// FFVship: the device list and its own verdict on a device
#[rstest]
fn ffvship_device_list(t: T) {
    let gpus = t.tool("FFVship").arg("--list-gpu").both();
    if !matches("(?m)^GPU [0-9]+: .+", &gpus) {
        t.fail(format!(
            "FFVship --list-gpu: no 'GPU <n>: <name>' line in: {gpus}"
        ));
    }
    if !gpus.contains("llvmpipe") {
        t.fail(format!(
            "FFVship --list-gpu: the image's software device is not named llvmpipe in: {gpus}"
        ));
    }
    if !matches(
        "(?m)^Passes Kernel Check: [01]$",
        &t.tool("FFVship").args("--gpu-info --gpu-id 0").both(),
    ) {
        t.fail("FFVship --gpu-info: no 'Passes Kernel Check: <0|1>' line");
    }
}

// ffmpeg: the Vulkan device listing scene detection picks a GPU from, and what it runs there
#[rstest]
fn ffmpeg_vulkan_devices(t: T) {
    let listing = t
        .ffmpeg()
        .args("-nostdin -hide_banner -loglevel verbose -init_hw_device vulkan -f lavfi -i nullsrc -frames:v 1 -f null -")
        .both();
    if !matches(r"(?m)^\[Vulkan @ 0x[0-9a-f]+\] GPU listing:$", &listing) {
        t.fail(format!("ffmpeg: no 'GPU listing:' line in: {listing}"));
    }
    if !matches(
        r"(?m)^\[Vulkan @ 0x[0-9a-f]+\] +0: llvmpipe .+ \(software\) \(0x[0-9a-f]+\)$",
        &listing,
    ) {
        t.fail(format!(
            "ffmpeg: the software device is not listed as '0: llvmpipe ... (software) (0x<id>)' in: {listing}"
        ));
    }
    if !t
        .ffmpeg()
        .args("-hide_banner -hwaccels")
        .stdout()
        .split('\n')
        .any(|line| line == "vulkan")
    {
        t.fail("ffmpeg: no vulkan hwaccel");
    }
    if !matches(
        r"(?m)^ [.A-Z|]+ scale_vulkan ",
        &t.ffmpeg().args("-hide_banner -filters").stdout(),
    ) {
        t.fail("ffmpeg: no scale_vulkan filter");
    }
}

// FFVship: how it read each of the two files, which avet compares and picks the display by
#[rstest]
fn ffvship_verbose_colorspaces(t: T) {
    let w = |name: &str| t.dir.join(name);
    t.ff()
        .args("-f lavfi -i testsrc2=size=320x240:rate=24 -frames:v 2")
        .args("-vf format=yuv420p10le,setparams=colorspace=bt2020nc:color_trc=smpte2084:color_primaries=bt2020")
        .args("-c:v ffv1")
        .arg(w("pq.mkv"))
        .output();
    t.ff()
        .arg("-i")
        .arg(w("pq.mkv"))
        .args("-strict -1 -f yuv4mpegpipe")
        .arg(w("pq.y4m"))
        .output();
    t.tool("SvtAv1EncApp")
        .args("--preset 12 --crf 45 --color-primaries 9 --transfer-characteristics 16")
        .args("--matrix-coefficients 9 -i")
        .arg(w("pq.y4m"))
        .arg("-b")
        .arg(w("pq.ivf"))
        .output();
    let read = t
        .tool("FFVship")
        .arg("-s")
        .arg(w("pq.mkv"))
        .arg("-e")
        .arg(w("pq.ivf"))
        .arg("--source-index")
        .arg(w("pq.ffindex"))
        .args("-m CVVDP --start 0 --encoded-offset -0 --displayModel avet --displayConfig")
        .arg(MODEL)
        .args("--gpu-id 0 --json")
        .arg(w("pq.json"))
        .arg("--verbose")
        .stdout();
    let property =
        Regex::new("^(Color Family|Range|YUV Matrix|Transfer Function|Primaries): ").unwrap();
    let mut side = "";
    let mut blocks = Vec::new();
    for line in read.split('\n') {
        if line.contains("Source-Colorspace") {
            side = "source";
        }
        if line.contains("Encoded-Colorspace") {
            side = "encoded";
        }
        if !side.is_empty() && property.is_match(line) {
            blocks.push(format!("{side} {line}"));
        }
    }
    for side in ["source", "encoded"] {
        for line in [
            "Color Family: YUV",
            "Range: Limited",
            "YUV Matrix: BT2020_NCL",
            "Transfer Function: PQ",
            "Primaries: BT2020",
        ] {
            if !blocks.contains(&format!("{side} {line}")) {
                t.fail(format!(
                    "FFVship --verbose: no '{line}' for the {side} in: {}",
                    blocks
                        .join(" ")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
            }
        }
    }
}

// mkvmerge: English on request, and the track properties avet joins the tools by
#[rstest]
fn mkvmerge_english_and_track_properties(t: T) {
    if !t
        .mkvmerge()
        .args("--ui-language en_US -o")
        .arg(t.dir.join("none.mkv"))
        .arg(t.dir.join("missing.mkv"))
        .both()
        .lines()
        .any(|line| line.starts_with("Error: "))
    {
        t.fail("mkvmerge --ui-language en_US: no 'Error: ' line for a missing file");
    }
    let identified = t
        .mkvmerge()
        .args("--ui-language en_US --identify --identification-format json")
        .arg(t.fixture("pattern.mkv"))
        .stdout();
    for property in ["\"number\":", "\"language\":", "\"language_ietf\":"] {
        if !identified.contains(property) {
            t.fail(format!("mkvmerge --identify: no {property} property"));
        }
    }
}

#[rstest]
fn ffmpeg_exit_code_after_sigterm(t: T) {
    let code = t
        .tool("sh")
        .arg("-c")
        .arg("ffmpeg -nostdin -hide_banner -loglevel quiet -re -f lavfi -i testsrc2=size=64x64:rate=24 -f null - & p=$!; sleep 1; kill -TERM $p; wait $p; echo $?")
        .stdout();
    if code != "255" {
        t.fail(format!(
            "ffmpeg after SIGTERM: exit code {code}, avet reads 255 as stopped from outside"
        ));
    }
}

#[rstest]
fn mov_text_empty_sample(t: T) {
    let empty = t
        .ffprobe()
        .args("-v error -select_streams s:0 -show_entries packet=size -of csv=p=0")
        .arg(t.fixture("subs_text.mp4"))
        .stdout()
        .lines()
        .next()
        .unwrap_or_default()
        .replace(',', "");
    if empty != "2" {
        t.fail(format!(
            "mov_text: the empty sample has {empty} bytes, avet reads 2"
        ));
    }
}

// the encoders: the first line of --version, which provenance names the encoder by
#[rstest]
fn encoder_version_lines(t: T) {
    for encoder in ENCODERS {
        let version = t.tool(encoder).arg("--version").stdout();
        let line = version.split('\n').next().unwrap_or_default();
        if !matches(r"^SVT-AV1[^ ]* v[^ ]+ \([a-z]+\)$", line) {
            t.fail(format!(
                "{encoder} --version: the first line '{line}' is not '<name> v<version> (<build>)'"
            ));
        }
    }
}

// mkvpropedit: track:aN counts audio tracks in ffprobe's order, and an argument with @ in front names an option file
#[rstest]
fn mkvpropedit_tracks_and_option_files(t: T) {
    let titles = t.dir.join("titles.mkv");
    t.ff()
        .args("-f lavfi -i testsrc2=size=64x64:rate=24 -f lavfi -i sine=frequency=440")
        .args("-f lavfi -i sine=frequency=880 -t 1 -map 0:v -map 1:a -map 2:a -c:v ffv1 -c:a flac")
        .args("-metadata:s:a:0 title=First")
        .arg(&titles)
        .output();
    if !t
        .tool("mkvpropedit")
        .args("--ui-language en_US")
        .arg(&titles)
        .args("--edit track:a2 --set name=Second --edit track:a1 --delete name")
        .ok()
    {
        t.fail("mkvpropedit: could not edit the titles");
    }
    if t.stream_value(&titles, "a:0", "stream_tags=title") != "-" {
        t.fail("mkvpropedit: --delete name kept the first title");
    }
    if t.stream_value(&titles, "a:1", "stream_tags=title") != "Second" {
        t.fail("mkvpropedit: track:a2 is not the second audio track");
    }
    copy(&titles, &t.dir.join("@titles.mkv"));
    let edit = |file: &str| {
        t.tool("sh")
            .arg("-c")
            .arg(format!(
                "cd '{}' && mkvpropedit {file} --edit track:a1 --set name=X",
                t.dir.display()
            ))
            .ok()
    };
    if edit("@titles.mkv") {
        t.fail("mkvpropedit: @titles.mkv was read as a file to edit");
    }
    if !edit("./@titles.mkv") {
        t.fail("mkvpropedit: ./@titles.mkv was not read as a file to edit");
    }
}
