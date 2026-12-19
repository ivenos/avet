use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::case::{T, mkdirs, nonempty, read};

static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?").unwrap());
static FRAME_RANGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""start_frame":(\d+),"end_frame":(\d+)"#).unwrap());
static START_FRAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""start_frame":(\d+)"#).unwrap());
static FIELD_GAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(", *").unwrap());
static ATTACHMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Attachment ID (\d+):.*file name '(.*)'$").unwrap());

pub const HDR_STATIC_FIELDS: &str = "red_x,red_y,green_x,green_y,blue_x,blue_y,white_point_x,white_point_y,min_luminance,max_luminance,max_content,max_average";

/// The number TEXT starts with, 0 for none.
pub fn number(text: &str) -> f64 {
    NUMBER
        .find(text.trim_start())
        .and_then(|found| found.as_str().parse().ok())
        .unwrap_or(0.0)
}

fn round(value: f64, decimals: i32) -> f64 {
    let scale = 10f64.powi(decimals);
    (value * scale).round() / scale
}

fn words(lines: &[String]) -> String {
    lines.join(" ")
}

/// The frame ranges of a scenes.json, as (start, end).
pub fn frame_ranges(file: &Path) -> Vec<(u64, u64)> {
    let text: String = read(file)
        .chars()
        .filter(|c| *c != ' ' && *c != '\n')
        .collect();
    FRAME_RANGE
        .captures_iter(&text)
        .map(|found| (found[1].parse().unwrap_or(0), found[2].parse().unwrap_or(0)))
        .collect()
}

impl T {
    fn probe(&self, args: &str, file: &Path) -> String {
        self.ffprobe().args(args).arg(file).stdout()
    }

    fn probe_lines(&self, args: &str, file: &Path) -> Vec<String> {
        self.probe(args, file).lines().map(str::to_string).collect()
    }

    fn stream_entry(&self, file: &Path, spec: &str, entry: &str, format: &str) -> String {
        self.ffprobe()
            .args("-v quiet -select_streams")
            .arg(spec)
            .arg("-show_entries")
            .arg(entry)
            .arg("-of")
            .arg(format)
            .arg(file)
            .stdout()
            .replace('\n', "")
    }

    pub fn assert_file_exists(&self, file: &Path) {
        if !file.is_file() {
            self.fail(format!("expected file to exist: {}", file.display()));
        }
    }

    pub fn assert_file_nonempty(&self, file: &Path) {
        if !nonempty(file) {
            self.fail(format!("expected non-empty file: {}", file.display()));
        }
    }

    pub fn assert_file_not_exists(&self, file: &Path) {
        if file.is_file() {
            self.fail(format!("expected file NOT to exist: {}", file.display()));
        }
    }

    pub fn assert_dir_exists(&self, dir: &Path) {
        if !dir.is_dir() {
            self.fail(format!("expected directory to exist: {}", dir.display()));
        }
    }

    pub fn assert_dir_not_exists(&self, dir: &Path) {
        if dir.is_dir() {
            self.fail(format!(
                "expected directory NOT to exist: {}",
                dir.display()
            ));
        }
    }

    /// An unreadable file counts 0 tracks as convincingly as a correct one.
    pub fn assert_probeable(&self, file: &Path) -> bool {
        if !nonempty(file) {
            self.fail(format!(
                "expected a non-empty file to probe: {}",
                file.display()
            ));
            return false;
        }
        if !self.ffprobe().args("-v error -i").arg(file).ok() {
            self.fail(format!("ffprobe cannot read {}", file.display()));
            return false;
        }
        true
    }

    fn track_count(&self, file: &Path, spec: &str, kind: &str) -> usize {
        let args =
            format!("-v quiet -select_streams {spec} -show_entries stream=codec_type -of csv=p=0");
        self.probe(&args, file)
            .lines()
            .filter(|line| line.contains(kind))
            .count()
    }

    pub fn assert_audio_track_count(&self, file: &Path, expected: usize) {
        if !self.assert_probeable(file) {
            return;
        }
        let actual = self.track_count(file, "a", "audio");
        if actual != expected {
            self.fail(format!(
                "audio track count: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    pub fn assert_subtitle_track_count(&self, file: &Path, expected: usize) {
        if !self.assert_probeable(file) {
            return;
        }
        let actual = self.track_count(file, "s", "subtitle");
        if actual != expected {
            self.fail(format!(
                "subtitle track count: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    pub fn assert_audio_codec(&self, file: &Path, index: usize, expected: &str) {
        let actual = self.stream_entry(file, &format!("a:{index}"), "stream=codec_name", "csv=p=0");
        if actual != expected {
            self.fail(format!(
                "audio track {index} codec: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    /// EXPECTED is the BCP 47 language of every track in track order, "-" for none.
    pub fn assert_bcp47_languages(&self, file: &Path, expected: &str) {
        if !self.assert_probeable(file) {
            return;
        }
        let mut languages: Vec<String> = Vec::new();
        for line in self.tool("mkvinfo").arg(file).stdout().lines() {
            if line == "| + Track" {
                languages.push("-".to_string());
            } else if line.contains("Language (IETF BCP 47):")
                && let (Some(language), Some(last)) =
                    (languages.last_mut(), line.split_whitespace().last())
            {
                *language = last.to_string();
            }
        }
        let actual = words(&languages);
        if actual != expected {
            self.fail(format!(
                "BCP 47 languages: expected '{expected}', got '{actual}' ({})",
                file.display()
            ));
        }
    }

    pub fn assert_subtitle_language(&self, file: &Path, index: usize, expected: &str) {
        let actual = self.stream_entry(
            file,
            &format!("s:{index}"),
            "stream_tags=language",
            "csv=p=0",
        );
        if actual != expected {
            self.fail(format!(
                "subtitle track {index} language: expected {expected}, got '{actual}' ({})",
                file.display()
            ));
        }
    }

    pub fn assert_audio_language(&self, file: &Path, index: usize, expected: &str) {
        let actual = self.stream_entry(
            file,
            &format!("a:{index}"),
            "stream_tags=language",
            "csv=p=0",
        );
        if actual != expected {
            self.fail(format!(
                "audio track {index} language: expected {expected}, got '{actual}' ({})",
                file.display()
            ));
        }
    }

    pub fn assert_video_height(&self, file: &Path, expected: u32) {
        let actual = self.stream_entry(file, "v:0", "stream=height", "default=nw=1:nk=1");
        if actual != expected.to_string() {
            self.fail(format!(
                "video height: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    pub fn assert_video_codec(&self, file: &Path, expected: &str) {
        let actual = self.stream_entry(file, "v:0", "stream=codec_name", "default=nw=1:nk=1");
        if actual != expected {
            self.fail(format!(
                "video codec: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    pub fn assert_audio_channels(&self, file: &Path, index: usize, expected: u32) {
        let actual = self.stream_entry(file, &format!("a:{index}"), "stream=channels", "csv=p=0");
        if actual != expected.to_string() {
            self.fail(format!(
                "audio track {index} channels: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    pub fn assert_audio_title(&self, file: &Path, index: usize, expected: &str) {
        let actual = self.stream_entry(file, &format!("a:{index}"), "stream_tags=title", "csv=p=0");
        if actual != expected {
            self.fail(format!(
                "audio track {index} title: expected '{expected}', got '{actual}' ({})",
                file.display()
            ));
        }
    }

    /// The video of FILE as bare OBUs, nothing for another codec than AV1.
    pub fn av1_bitstream(&self, file: &Path) -> Option<PathBuf> {
        if self.stream_value(file, "v:0", "stream=codec_name") != "av1" {
            return None;
        }
        let obu = self.tmp();
        if self.bitstreams_lost() {
            return Some(obu);
        }
        self.ffmpeg()
            .args("-v error -y -i")
            .arg(file)
            .args("-map 0:v:0 -c copy -f obu")
            .arg(&obu)
            .output();
        Some(obu)
    }

    // Since FFmpeg 9.1 ffprobe fills the color fields the container leaves unset from the bitstream, unless -nofind_stream_info.
    pub fn assert_color_value(&self, file: &Path, entry: &str, expected: &str) {
        let args = format!(
            "-v quiet -nofind_stream_info -select_streams v:0 -show_entries stream={entry} -of default=nw=1:nk=1"
        );
        let actual = self.probe(&args, file).replace('\n', "");
        if actual != expected {
            self.fail(format!(
                "{entry} in the container: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
        let Some(obu) = self.av1_bitstream(file) else {
            return;
        };
        let args = format!("-v quiet -f obu -show_entries stream={entry} -of default=nw=1:nk=1");
        let actual = self.probe(&args, &obu).replace('\n', "");
        if actual != expected {
            self.fail(format!(
                "{entry} in the AV1 bitstream: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    pub fn assert_color_transfer(&self, file: &Path, expected: &str) {
        self.assert_color_value(file, "color_transfer", expected);
    }

    pub fn assert_color_primaries(&self, file: &Path, expected: &str) {
        self.assert_color_value(file, "color_primaries", expected);
    }

    pub fn assert_video_pix_fmt(&self, file: &Path, expected: &str) {
        let actual = self.stream_entry(file, "v:0", "stream=pix_fmt", "default=nw=1:nk=1");
        if actual != expected {
            self.fail(format!(
                "pix_fmt: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    /// The scene list starts at frame 0 and has no gap. Its end is left to `assert_video_frames`.
    pub fn assert_scenes_cover(&self, file: &Path) {
        if !file.is_file() {
            self.fail(format!("scenes.json missing: {}", file.display()));
            return;
        }
        let ranges = frame_ranges(file);
        let mut problem = if ranges.is_empty() {
            Some("no frame ranges found".to_string())
        } else {
            None
        };
        let mut previous = 0;
        for (index, &(start, end)) in ranges.iter().enumerate() {
            if index == 0 && start != 0 {
                problem = Some(format!("first chunk starts at {start}, expected 0"));
            } else if index > 0 && start != previous + 1 {
                problem = Some(format!(
                    "chunk starts at {start} but the previous one ended at {previous}"
                ));
            } else if end < start {
                problem = Some(format!("chunk {start}..{end} ends before it starts"));
            }
            if problem.is_some() {
                break;
            }
            previous = end;
        }
        if let Some(problem) = problem {
            self.fail(format!("scene list: {problem} ({})", file.display()));
        }
    }

    /// A truncated file still muxes and probes, and only its frame count shows the short encode.
    pub fn assert_video_frames(&self, file: &Path, expected: u64) {
        if !self.assert_probeable(file) {
            return;
        }
        let actual = self.probe("-v quiet -select_streams v:0 -count_packets -show_entries stream=nb_read_packets -of default=nw=1:nk=1", file).replace('\n', "");
        if actual.is_empty() || !actual.bytes().all(|byte| byte.is_ascii_digit()) {
            self.fail(format!(
                "frame count: could not read one from {}",
                file.display()
            ));
        } else if actual != expected.to_string() {
            self.fail(format!(
                "frame count: expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    pub fn assert_log_contains(&self, text: &str) {
        if !self.logs().contains(text) {
            self.fail(format!("log does not contain: {text}"));
        }
    }

    pub fn assert_log_not_contains(&self, text: &str) {
        if self.logs().contains(text) {
            self.fail(format!("log should NOT contain: {text}"));
        }
    }

    // MPEG-TS lists the stream a second time under its program.
    pub fn packet_count(&self, file: &Path) -> String {
        let args = "-v error -select_streams v:0 -count_packets -show_entries stream=nb_read_packets -of default=nw=1:nk=1";
        self.probe(args, file)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string()
    }

    pub fn assert_frames_match(&self, out: &Path, reference: &Path) {
        self.assert_frames_match_with(out, reference, "null", 26.0);
    }

    /// Frame by frame against REFERENCE after FILTER, by index: every plane of every frame reaches MIN_DB.
    pub fn assert_frames_match_with(
        &self,
        out: &Path,
        reference: &Path,
        filter: &str,
        min_db: f64,
    ) {
        let frames = self.packet_count(out);
        let wanted = self.packet_count(reference);
        if frames.is_empty() || frames != wanted {
            self.fail(format!(
                "frames: {} holds '{frames}' frames, the reference '{wanted}'",
                out.display()
            ));
            return;
        }
        let format = self
            .probe(
                "-v error -select_streams v:0 -show_entries stream=pix_fmt -of default=nw=1:nk=1",
                out,
            )
            .replace('\n', "");
        let graph = format!(
            "[0:v:0]settb=1,setpts=N,format={format}[a];[1:v:0]{filter},settb=1,setpts=N,format={format}[b];[a][b]psnr=stats_file=-"
        );
        let stats = self
            .ffmpeg()
            .args("-hide_banner -loglevel fatal -i")
            .arg(out)
            .arg("-i")
            .arg(reference)
            .arg("-filter_complex")
            .arg(graph)
            .args("-fps_mode passthrough -f null -")
            .stdout();
        let mut count = 0;
        let mut worst = None;
        for line in stats.lines().filter(|line| line.contains("psnr_y:")) {
            let mut db = 99.0;
            for field in line.split_whitespace() {
                if let Some((key, value)) = field.split_once(':')
                    && matches!(key, "psnr_y" | "psnr_u" | "psnr_v")
                    && value != "inf"
                    && number(value) < db
                {
                    db = number(value);
                }
            }
            if db < min_db && worst.is_none() {
                worst = Some((count, db));
            }
            count += 1;
        }
        let report = match worst {
            Some((frame, db)) => format!("frame {frame} is {db:.2} dB"),
            None => count.to_string(),
        };
        if report != frames {
            self.fail(format!(
                "frames: {} against {}: {report} (all {frames} frames must reach {min_db} dB)",
                out.display(),
                reference.display()
            ));
        }
    }

    pub fn frame_times_abs(&self, file: &Path) -> Vec<f64> {
        let mut times = self.packet_times(file, "v:0");
        times.sort_by(f64::total_cmp);
        times
    }

    fn packet_times(&self, file: &Path, spec: &str) -> Vec<f64> {
        let args = format!(
            "-v error -select_streams {spec} -show_entries packet=pts_time -of default=nw=1:nk=1"
        );
        self.probe(&args, file)
            .lines()
            .filter(|line| !line.contains("N/A"))
            .map(number)
            .collect()
    }

    /// Milliseconds from the first video frame, sorted.
    pub fn frame_times(&self, file: &Path) -> Vec<f64> {
        let times = self.frame_times_abs(file);
        let base = times.first().copied().unwrap_or(0.0);
        times
            .iter()
            .map(|time| round((time - base) * 1000.0, 3))
            .collect()
    }

    // Tolerance 1 ms: Matroska stores milliseconds, the source may be finer.
    pub fn assert_frame_times_match(&self, out: &Path, reference: &Path) {
        let got = self.frame_times(out);
        let wanted = self.frame_times(reference);
        let mut problem = if got.is_empty() && wanted.is_empty() {
            Some("neither file has readable frame times".to_string())
        } else {
            None
        };
        for index in 0..got.len().max(wanted.len()) {
            match (got.get(index), wanted.get(index)) {
                (Some(a), Some(b)) if (a - b).abs() > 1.001 => {
                    problem = Some(format!("frame {index} at {a:.3} ms, expected {b:.3} ms"))
                }
                (Some(_), Some(_)) => continue,
                _ => problem = Some(format!("frame {index} exists on one side only")),
            }
            break;
        }
        if let Some(problem) = problem {
            self.fail(format!("frame times: {}: {problem}", out.display()));
        }
    }

    /// Times of the frames the fixtures flash white, in seconds on the file's own timeline.
    pub fn flash_times(&self, file: &Path) -> Vec<f64> {
        let stats = self
            .ffmpeg()
            .args("-hide_banner -v error -copyts -i")
            .arg(file)
            .args("-map 0:v:0 -vf signalstats,metadata=mode=print:key=lavfi.signalstats.YAVG:file=- -enc_time_base:v 1/1000 -f null -")
            .stdout();
        let mut time = 0.0;
        let mut frames = Vec::new();
        for line in stats.lines() {
            if let Some((_, rest)) = line.rsplit_once("pts_time:") {
                time = number(rest);
            }
            if line.contains("YAVG=") {
                frames.push((time, number(line.split('=').nth(1).unwrap_or_default())));
            }
        }
        let brightest = frames.iter().map(|frame| frame.1).fold(0.0, f64::max);
        frames
            .iter()
            .filter(|frame| frame.1 > brightest * 0.9)
            .map(|frame| round(frame.0, 4))
            .collect()
    }

    /// Times of the beeps of audio track INDEX. A beep counts once silence follows it.
    pub fn beep_times(&self, file: &Path, index: usize) -> Vec<f64> {
        let report = self
            .ffmpeg()
            .args("-hide_banner -v info -copyts -i")
            .arg(file)
            .arg("-map")
            .arg(format!("0:a:{index}"))
            .args("-af silencedetect=noise=-30dB:duration=0.02 -f null -")
            .both();
        let mut onset: Option<f64> = None;
        let mut beeps = Vec::new();
        for line in report.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            for pair in fields.windows(2) {
                if pair[0] == "silence_end:" {
                    onset = Some(number(pair[1]));
                }
                if pair[0] == "silence_start:"
                    && let Some(start) = onset.take()
                {
                    beeps.push(round(start, 4));
                }
            }
        }
        beeps
    }

    /// Beep minus flash for every pair, in milliseconds, None for a flash or a beep without the other.
    pub fn av_offsets(&self, file: &Path, index: usize) -> Vec<Option<f64>> {
        let flashes = self.flash_times(file);
        let beeps = self.beep_times(file, index);
        (0..flashes.len().max(beeps.len()))
            .map(|pair| match (flashes.get(pair), beeps.get(pair)) {
                (Some(flash), Some(beep)) => Some(round((beep - flash) * 1000.0, 1)),
                _ => None,
            })
            .collect()
    }

    pub fn assert_av_sync(&self, out: &Path, source: &Path, index: usize) {
        self.assert_av_sync_with(out, source, index, index);
    }

    // Within 12 ms: half a frame at 24 fps is 21 ms, and codec frame edges move a beep by a few.
    pub fn assert_av_sync_with(
        &self,
        out: &Path,
        source: &Path,
        index: usize,
        source_index: usize,
    ) {
        let got = self.av_offsets(out, index);
        let wanted = self.av_offsets(source, source_index);
        if wanted.is_empty() || wanted.contains(&None) {
            let listed: Vec<String> = wanted
                .iter()
                .map(|offset| offset.map_or("unpaired".to_string(), |ms| format!("{ms:.1}")))
                .collect();
            self.fail(format!(
                "sync: the source {} has no clean flash/beep pairs: {}",
                source.display(),
                words(&listed)
            ));
            return;
        }
        for pair in 0..got.len().max(wanted.len()) {
            let problem = match (
                got.get(pair).copied().flatten(),
                wanted.get(pair).copied().flatten(),
            ) {
                (Some(a), Some(b)) if (a - b).abs() > 12.0 => format!(
                    "pair {}: audio {a:.1} ms from the flash, source {b:.1} ms",
                    pair + 1
                ),
                (Some(_), Some(_)) => continue,
                _ => format!("pair {} missing", pair + 1),
            };
            self.fail(format!("sync: {} audio {index}: {problem}", out.display()));
            return;
        }
    }

    /// Size and MD5 of every packet of one stream, in order, without timestamps.
    pub fn packet_hashes(&self, file: &Path, spec: &str) -> Vec<String> {
        let listing = self
            .ffmpeg()
            .args("-hide_banner -v error -i")
            .arg(file)
            .arg("-map")
            .arg(format!("0:{spec}"))
            .args("-c copy -f framemd5 -")
            .stdout();
        listing
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| {
                let fields: Vec<&str> = FIELD_GAP.split(line).collect();
                (fields.len() >= 6).then(|| format!("{} {}", fields[4], fields[5]))
            })
            .collect()
    }

    pub fn assert_packets_identical(
        &self,
        out: &Path,
        out_spec: &str,
        source: &Path,
        source_spec: &str,
    ) {
        let got = self.packet_hashes(out, out_spec);
        let wanted = self.packet_hashes(source, source_spec);
        if wanted.is_empty() {
            self.fail(format!(
                "packets: the source {} has nothing in {source_spec}",
                source.display()
            ));
        } else if got != wanted {
            self.fail(format!(
                "packets: {} {out_spec} differs from {} {source_spec} ({} against {} packets)",
                out.display(),
                source.display(),
                got.len(),
                wanted.len()
            ));
        }
    }

    /// Packet times of the stream relative to the first video frame, in milliseconds.
    pub fn stream_times(&self, file: &Path, spec: &str) -> Vec<f64> {
        let base = self.frame_times_abs(file).first().copied().unwrap_or(0.0);
        self.packet_times(file, spec)
            .iter()
            .map(|time| round((time - base) * 1000.0, 1))
            .collect()
    }

    pub fn assert_stream_times_match(
        &self,
        out: &Path,
        out_spec: &str,
        source: &Path,
        source_spec: &str,
    ) {
        let got = self.stream_times(out, out_spec);
        let wanted = self.stream_times(source, source_spec);
        let mut problem = if got.is_empty() && wanted.is_empty() {
            Some("neither stream has readable packet times".to_string())
        } else {
            None
        };
        for index in 0..got.len().max(wanted.len()) {
            match (got.get(index), wanted.get(index)) {
                (Some(a), Some(b)) if (a - b).abs() > 2.0 => {
                    problem = Some(format!(
                        "packet {index} at {a:.1} ms from the first frame, source {b:.1} ms"
                    ))
                }
                (Some(_), Some(_)) => continue,
                _ => problem = Some(format!("packet {index} exists on one side only")),
            }
            break;
        }
        if let Some(problem) = problem {
            self.fail(format!(
                "stream times: {} {out_spec}: {problem}",
                out.display()
            ));
        }
    }

    /// Start and end relative to the first video frame, and the whole title, of every chapter.
    pub fn chapter_list(&self, file: &Path) -> Vec<(f64, f64, String)> {
        let base = self.frame_times_abs(file).first().copied().unwrap_or(0.0);
        self.probe_lines(
            "-v error -show_entries chapter=start_time,end_time:chapter_tags=title -of csv=p=0",
            file,
        )
        .iter()
        .map(|line| {
            let mut fields = line.splitn(3, ',');
            let start = number(fields.next().unwrap_or_default()) - base;
            let end = number(fields.next().unwrap_or_default()) - base;
            (
                round(start, 3),
                round(end, 3),
                fields.next().unwrap_or_default().to_string(),
            )
        })
        .collect()
    }

    // Within 2 ms: the last chapter ends with the file, which each muxer rounds on its own.
    pub fn assert_chapters_match(&self, out: &Path, source: &Path) {
        let got = self.chapter_list(out);
        let wanted = self.chapter_list(source);
        if wanted.is_empty() {
            self.fail(format!(
                "chapters: the source {} has none",
                source.display()
            ));
            return;
        }
        let same = got.len() == wanted.len()
            && got.iter().zip(&wanted).all(|(a, b)| {
                a.2 == b.2 && (a.0 - b.0).abs() <= 0.002 && (a.1 - b.1).abs() <= 0.002
            });
        if !same {
            let list = |chapters: &[(f64, f64, String)]| {
                chapters
                    .iter()
                    .map(|chapter| format!("{:.3} {:.3} {}", chapter.0, chapter.1, chapter.2))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            self.fail(format!(
                "chapters: {} has [{}], the source [{}]",
                out.display(),
                list(&got),
                list(&wanted)
            ));
        }
    }

    fn track_entries(&self, file: &Path, spec: &str, tags: &str) -> Vec<String> {
        let entries = format!(
            "stream=codec_type:stream_tags={tags}:stream_disposition=default,forced,comment,hearing_impaired,visual_impaired,original"
        );
        let args =
            format!("-v error -select_streams {spec} -show_entries {entries} -of compact=nk=1");
        self.probe_lines(&args, file)
            .into_iter()
            .filter(|line| line.split('|').count() > 2 && !line.starts_with("program|"))
            .collect()
    }

    /// Language, title and every disposition flag of the streams matching SPEC.
    pub fn track_list(&self, file: &Path, spec: &str) -> Vec<String> {
        self.track_entries(file, spec, "language,title")
    }

    /// Language and every disposition flag, without the title an encode marks with its codec.
    pub fn track_flags(&self, file: &Path, spec: &str) -> Vec<String> {
        self.track_entries(file, spec, "language")
    }

    pub fn assert_track_flags_match(&self, out: &Path, source: &Path, spec: &str) {
        let got = self.track_flags(out, spec);
        let wanted = self.track_flags(source, spec);
        if wanted.is_empty() || got != wanted {
            self.fail(format!(
                "track flags {spec}: {} has [{}], the source [{}]",
                out.display(),
                words(&got),
                words(&wanted)
            ));
        }
    }

    pub fn assert_tracks_match(&self, out: &Path, source: &Path, spec: &str) {
        let got = self.track_list(out, spec);
        let wanted = self.track_list(source, spec);
        if wanted.is_empty() || got != wanted {
            self.fail(format!(
                "tracks {spec}: {} has [{}], the source [{}]",
                out.display(),
                words(&got),
                words(&wanted)
            ));
        }
    }

    /// Payload bytes of one stream.
    pub fn track_bytes(&self, file: &Path, spec: &str) -> u64 {
        let args = format!("-v error -select_streams {spec} -show_entries packet=size -of csv=p=0");
        self.probe(&args, file)
            .lines()
            .map(|line| number(line) as u64)
            .sum()
    }

    /// Name and content of every attachment.
    pub fn attachment_list(&self, file: &Path) -> Vec<(String, Vec<u8>)> {
        let dir = self.tmp();
        mkdirs(&dir);
        let listing = self.mkvmerge().arg("-i").arg(file).stdout();
        let attachments = listing
            .lines()
            .filter_map(|line| ATTACHMENT.captures(line))
            .map(|found| {
                let target = dir.join(&found[1]);
                self.tool("mkvextract")
                    .arg(file)
                    .arg("attachments")
                    .arg(format!("{}:{}", &found[1], target.display()))
                    .output();
                (
                    found[2].to_string(),
                    std::fs::read(&target).unwrap_or_default(),
                )
            })
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        attachments
    }

    pub fn assert_attachments_match(&self, out: &Path, source: &Path) {
        let got = self.attachment_list(out);
        let wanted = self.attachment_list(source);
        if wanted.is_empty() {
            self.fail(format!(
                "attachments: the source {} has none",
                source.display()
            ));
        } else if got != wanted {
            let list = |attachments: &[(String, Vec<u8>)]| {
                attachments
                    .iter()
                    .map(|(name, content)| format!("{name} ({} bytes)", content.len()))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            self.fail(format!(
                "attachments: {} has [{}], the source [{}]",
                out.display(),
                list(&got),
                list(&wanted)
            ));
        }
    }

    // A millisecond time base, or the null muxer reports frames half a frame off the grid as out of order.
    pub fn assert_decodes_cleanly(&self, file: &Path) {
        let report = self
            .ffmpeg()
            .args("-hide_banner -v error -xerror -i")
            .arg(file)
            .args("-map 0:v -map 0:a? -enc_time_base:v 1/1000 -f null -")
            .merged();
        if !report.ok {
            self.fail(format!(
                "decode: {} fails: {}",
                file.display(),
                report.text()
            ));
        } else if !report.text().is_empty() {
            self.fail(format!(
                "decode: {} reports errors: {}",
                file.display(),
                report.text()
            ));
        }
    }

    pub fn assert_audio_samples_identical(&self, out: &Path, source: &Path, index: usize) {
        self.assert_audio_samples_identical_with(out, source, index, index, 0);
    }

    /// Decoded samples bit for bit, the output at most EXTRA samples longer at the end.
    pub fn assert_audio_samples_identical_with(
        &self,
        out: &Path,
        source: &Path,
        index: usize,
        source_index: usize,
        extra: u64,
    ) {
        let samples = |file: &Path, track: usize| {
            self.ffmpeg()
                .args("-hide_banner -v error -i")
                .arg(file)
                .arg("-map")
                .arg(format!("0:a:{track}"))
                .args("-c:a pcm_s32le -f s32le -")
                .bytes()
        };
        let got = samples(out, index);
        let wanted = samples(source, source_index);
        let args = format!(
            "-v error -select_streams a:{source_index} -show_entries stream=channels -of csv=p=0"
        );
        let channels =
            number(self.probe(&args, source).lines().next().unwrap_or_default()) as usize;
        if wanted.is_empty() {
            self.fail(format!(
                "samples: the source {} has no audio {source_index}",
                source.display()
            ));
        } else if got.len() < wanted.len()
            || got[..wanted.len()] != wanted[..]
            || ((got.len() - wanted.len()) / 4 / channels.max(1)) as u64 > extra
        {
            self.fail(format!(
                "samples: {} audio {index} is not bit-exact against source audio {source_index} ({} against {} bytes)",
                out.display(),
                got.len(),
                wanted.len()
            ));
        }
    }

    fn picture_hashes(&self, file: &Path) -> Vec<String> {
        let listing = self
            .ffmpeg()
            .args("-hide_banner -v error -i")
            .arg(file)
            .args("-map 0:v:0 -f framemd5 -")
            .stdout();
        listing
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| FIELD_GAP.split(line).nth(5).unwrap_or_default().to_string())
            .collect()
    }

    /// Decoded pictures, bit for bit and in order.
    pub fn assert_frames_identical(&self, out: &Path, reference: &Path) {
        let got = self.picture_hashes(out);
        let wanted = self.picture_hashes(reference);
        if wanted.is_empty() || got != wanted {
            self.fail(format!(
                "pictures: {} is not bit-exact ({} against {} frames of {})",
                out.display(),
                got.len(),
                wanted.len(),
                reference.display()
            ));
        }
    }

    /// Decoded subtitle events: start from the first decoded video frame, duration, "show" or "clear".
    pub fn subtitle_events(&self, file: &Path, spec: &str) -> Vec<(f64, String, &'static str)> {
        let first = self.ffprobe().args("-v error -select_streams v:0 -read_intervals %+#1 -show_entries frame=pts_time -of default=nw=1:nk=1").arg(file).stdout();
        let base = number(first.lines().next().unwrap_or_default());
        let args = format!(
            "-v error -select_streams {spec} -show_frames -show_entries subtitle=pts_time,end_display_time,num_rects -of csv=p=0"
        );
        self.probe_lines(&args, file)
            .iter()
            .map(|line| {
                let fields: Vec<&str> = line.split(',').collect();
                let field = |at: usize| fields.get(at).copied().unwrap_or_default();
                (
                    round(number(field(0)) - base, 3),
                    field(1).to_string(),
                    if number(field(2)) > 0.0 {
                        "show"
                    } else {
                        "clear"
                    },
                )
            })
            .collect()
    }

    /// The text of every event without its styling, one event per entry.
    pub fn subtitle_text(&self, file: &Path, spec: &str) -> Vec<String> {
        let srt = self
            .ffmpeg()
            .args("-hide_banner -v error -i")
            .arg(file)
            .arg("-map")
            .arg(format!("0:{spec}"))
            .args("-c:s text -f srt -")
            .stdout();
        let mut events = Vec::new();
        let mut event: Vec<&str> = Vec::new();
        for line in srt.lines().chain([""]) {
            if !line.is_empty() {
                event.push(line);
            } else if !event.is_empty() {
                events.push(
                    event
                        .iter()
                        .skip(2)
                        .copied()
                        .collect::<Vec<_>>()
                        .join(" / "),
                );
                event.clear();
            }
        }
        events
    }

    pub fn assert_subtitle_events_match(
        &self,
        out: &Path,
        out_spec: &str,
        source: &Path,
        source_spec: &str,
    ) {
        self.subtitle_events_match(out, out_spec, source, source_spec, false);
    }

    // mkvmerge drops a cue that starts before time zero, so only the events from the first picture on are compared.
    pub fn assert_subtitle_events_match_from_picture(
        &self,
        out: &Path,
        out_spec: &str,
        source: &Path,
        source_spec: &str,
    ) {
        self.subtitle_events_match(out, out_spec, source, source_spec, true);
    }

    fn subtitle_events_match(
        &self,
        out: &Path,
        out_spec: &str,
        source: &Path,
        source_spec: &str,
        from_picture: bool,
    ) {
        let events = |file: &Path, spec: &str| {
            let mut events = self.subtitle_events(file, spec);
            if from_picture {
                events.retain(|event| event.0 >= 0.0);
            }
            events
        };
        let got = events(out, out_spec);
        let wanted = events(source, source_spec);
        let mut problem = if got.is_empty() && wanted.is_empty() {
            Some("no events".to_string())
        } else {
            None
        };
        for index in 0..got.len().max(wanted.len()) {
            match (got.get(index), wanted.get(index)) {
                // Within 2 ms: every muxer rounds to its own time base.
                (Some(a), Some(b)) if (a.0 - b.0).abs() > 0.002 || a.1 != b.1 || a.2 != b.2 => {
                    problem = Some(format!(
                        "event {index} is {:.3} {} {}, the source {:.3} {} {}",
                        a.0, a.1, a.2, b.0, b.1, b.2
                    ));
                }
                (Some(_), Some(_)) => continue,
                _ => problem = Some(format!("event {index} exists on one side only")),
            }
            break;
        }
        if let Some(problem) = problem {
            self.fail(format!(
                "subtitles: {} {out_spec}: {problem}",
                out.display()
            ));
            return;
        }
        let codec = self.stream_value(source, source_spec, "stream=codec_name");
        if ["hdmv_pgs_subtitle", "dvd_subtitle", "xsub"]
            .iter()
            .any(|bitmap| codec.starts_with(bitmap))
        {
            return;
        }
        let mut text = self.subtitle_text(out, out_spec);
        let mut source_text = self.subtitle_text(source, source_spec);
        if from_picture {
            text.drain(..text.len().saturating_sub(wanted.len()));
            source_text.drain(..source_text.len().saturating_sub(wanted.len()));
        }
        if source_text.is_empty() || text != source_text {
            self.fail(format!(
                "subtitles: {} {out_spec} has the text [{}], the source [{}]",
                out.display(),
                words(&text),
                words(&source_text)
            ));
        }
    }

    /// Frame numbers of the keyframes.
    pub fn keyframe_indices(&self, file: &Path) -> Vec<u64> {
        self.probe_lines(
            "-v error -select_streams v:0 -show_entries packet=flags -of csv=p=0",
            file,
        )
        .iter()
        .enumerate()
        .filter(|(_, flags)| flags.contains('K'))
        .map(|(index, _)| index as u64)
        .collect()
    }

    /// Every chunk but the last holds at least MIN frames, as min_scene_len asks.
    pub fn assert_min_chunk_frames(&self, file: &Path, min: u64) {
        let ranges = frame_ranges(file);
        let short = ranges
            .iter()
            .take(ranges.len().saturating_sub(1))
            .position(|(start, end)| end + 1 < start + min);
        let problem = match short {
            _ if ranges.is_empty() => "no frame ranges found".to_string(),
            Some(chunk) => format!(
                "chunk {chunk} holds {} frames",
                (ranges[chunk].1 + 1).saturating_sub(ranges[chunk].0)
            ),
            None => return,
        };
        self.fail(format!(
            "chunk length: {problem}, expected at least {min} ({})",
            file.display()
        ));
    }

    /// No chunk is longer than MAX frames, the last one included.
    pub fn assert_max_chunk_frames(&self, file: &Path, max: u64) {
        let ranges = frame_ranges(file);
        let long = ranges.iter().position(|(start, end)| end + 1 > start + max);
        let problem = match long {
            _ if ranges.is_empty() => "no frame ranges found".to_string(),
            Some(chunk) => format!(
                "chunk {chunk} holds {} frames",
                ranges[chunk].1 + 1 - ranges[chunk].0
            ),
            None => return,
        };
        self.fail(format!(
            "chunk length: {problem}, expected at most {max} ({})",
            file.display()
        ));
    }

    /// Every chunk of SCENES starts on a keyframe of OUT.
    pub fn assert_keyframes_at_chunks(&self, out: &Path, scenes: &Path) {
        let keyframes = self.keyframe_indices(out);
        let text: String = read(scenes)
            .chars()
            .filter(|c| *c != ' ' && *c != '\n')
            .collect();
        let starts: Vec<u64> = START_FRAME
            .captures_iter(&text)
            .map(|found| found[1].parse().unwrap_or(0))
            .collect();
        if starts.is_empty() {
            self.fail(format!("keyframes: {} lists no chunk", scenes.display()));
            return;
        }
        let missing: Vec<String> = starts
            .iter()
            .filter(|start| !keyframes.contains(start))
            .map(u64::to_string)
            .collect();
        if !missing.is_empty() {
            self.fail(format!(
                "keyframes: chunks of {} start without one at frame(s) {}",
                out.display(),
                words(&missing)
            ));
        }
    }

    /// A seek lands on the picture a straight decode shows at that time, or the one right after it, and shows it the same.
    pub fn assert_seeks_land_on_frames(&self, file: &Path) {
        let full = self
            .ffmpeg()
            .args("-hide_banner -v error -copyts -i")
            .arg(file)
            .args("-map 0:v:0 -f framemd5 -")
            .stdout();
        let start =
            number(&self.probe("-v error -show_entries format=start_time -of csv=p=0", file));
        let mut ticks_per_second = 0.0;
        let mut pictures: BTreeMap<i64, String> = BTreeMap::new();
        for line in full.lines() {
            if let Some(time_base) = line.strip_prefix("#tb 0:") {
                let (numerator, denominator) =
                    time_base.trim().split_once('/').unwrap_or(("1", "1"));
                ticks_per_second = number(denominator) / number(numerator);
            } else if !line.starts_with('#') {
                let fields: Vec<&str> = FIELD_GAP.split(line).collect();
                if fields.len() >= 6 {
                    pictures.insert(number(fields[2]) as i64, fields[5].to_string());
                }
            }
        }
        for seconds in ["1.3", "2.05", "4.9", "7.7", "9.5"] {
            let listing = self
                .ffmpeg()
                .args("-hide_banner -v error -ss")
                .arg(seconds)
                .arg("-i")
                .arg(file)
                .args("-map 0:v:0 -frames:v 1 -copyts -f framemd5 -")
                .stdout();
            let landed = listing
                .lines()
                .find(|line| !line.starts_with('#'))
                .map(|line| {
                    let fields: Vec<&str> = FIELD_GAP.split(line).collect();
                    (
                        number(fields.get(2).copied().unwrap_or_default()) as i64,
                        fields.get(5).copied().unwrap_or_default().to_string(),
                    )
                });
            let target = (number(seconds) + start) * ticks_per_second;
            let shown = pictures
                .keys()
                .copied()
                .filter(|pts| *pts as f64 <= target)
                .max();
            let after = pictures
                .keys()
                .copied()
                .filter(|pts| *pts as f64 >= target)
                .min();
            let verdict = match landed {
                None => "no frame".to_string(),
                Some((pts, _)) if Some(pts) != shown && Some(pts) != after => {
                    format!(
                        "pts {pts} instead of {} or {}",
                        shown.map_or(String::new(), |pts| pts.to_string()),
                        after.map_or(String::new(), |pts| pts.to_string())
                    )
                }
                Some((pts, hash)) if pictures.get(&pts) != Some(&hash) => {
                    format!("pts {pts} decodes differently")
                }
                Some(_) => continue,
            };
            self.fail(format!(
                "seek: {} at {seconds} s landed on {verdict}",
                file.display()
            ));
        }
    }

    /// The dominant frequency of each channel of audio track INDEX, in Hz, 0 for a silent one.
    pub fn channel_frequencies(&self, file: &Path, index: usize) -> Vec<i64> {
        let stats = self
            .ffmpeg()
            .args("-hide_banner -v error -i")
            .arg(file)
            .arg("-map")
            .arg(format!("0:a:{index}"))
            .args("-af astats=metadata=1:measure_perchannel=RMS_level:measure_overall=none,aspectralstats=measure=centroid,ametadata=mode=print:file=- -f null -")
            .stdout();
        let mut centroids: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
        let mut levels: BTreeMap<usize, f64> = BTreeMap::new();
        for line in stats.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let channel = number(key.rsplit('.').nth(1).unwrap_or_default()) as usize;
            if line.contains("centroid=") {
                let sum = centroids.entry(channel).or_default();
                sum.0 += number(value);
                sum.1 += 1.0;
            }
            if line.contains("RMS_level=") {
                levels.insert(
                    channel,
                    if value.contains("inf") {
                        -999.0
                    } else {
                        number(value)
                    },
                );
            }
        }
        let channels = centroids.keys().copied().max().unwrap_or(0);
        (1..=channels)
            .map(|channel| {
                let (sum, count) = centroids.get(&channel).copied().unwrap_or_default();
                if levels.get(&channel).is_some_and(|level| *level < -60.0) || count == 0.0 {
                    0
                } else {
                    (sum / count) as i64
                }
            })
            .collect()
    }

    // Each frequency has to come out on its own channel. The 30 Hz floor is for the LFE, which Opus low-passes.
    pub fn assert_channel_frequencies(&self, out: &Path, index: usize, expected: &[i64]) {
        let got = self.channel_frequencies(out, index);
        for channel in 0..got.len().max(expected.len()) {
            let problem = match (got.get(channel), expected.get(channel)) {
                (Some(&hz), Some(&wanted))
                    if (hz - wanted).abs() > 30
                        && (hz - wanted).abs() as f64 > wanted as f64 * 0.07 =>
                {
                    format!("channel {} at {hz} Hz, expected {wanted} Hz", channel + 1)
                }
                (Some(_), Some(_)) => continue,
                _ => format!("channel {} missing", channel + 1),
            };
            let listed: Vec<String> = got.iter().map(i64::to_string).collect();
            self.fail(format!(
                "channels: {} audio {index}: {problem} (got {})",
                out.display(),
                words(&listed)
            ));
            return;
        }
    }

    pub fn assert_same_bytes(&self, file: &Path, other: &Path) {
        match (std::fs::read(file), std::fs::read(other)) {
            (Ok(a), Ok(b)) if a == b => {}
            _ => self.fail(format!(
                "bytes: {} differs from {}",
                file.display(),
                other.display()
            )),
        }
    }

    pub fn assert_has_stream(&self, file: &Path, spec: &str) -> bool {
        if !self.assert_probeable(file) {
            return false;
        }
        let args =
            format!("-v error -select_streams {spec} -show_entries stream=index -of csv=p=0");
        if self.probe(&args, file).is_empty() {
            self.fail(format!("{} has no stream {spec}", file.display()));
            return false;
        }
        true
    }

    fn entry_values(&self, file: &Path, spec: &str, entry: &str) -> String {
        let args =
            format!("-v error -select_streams {spec} -show_entries {entry} -of default=nw=1:nk=1");
        self.probe(&args, file)
            .replace('\n', " ")
            .trim_end_matches(' ')
            .to_string()
    }

    /// EXPECTED is "-" for "no such value". An empty one is a fixture that lost the property.
    pub fn assert_stream_value(&self, file: &Path, spec: &str, entry: &str, expected: &str) {
        if expected.is_empty() {
            self.fail(format!(
                "{entry} of {spec}: no expected value given (pass - for none) ({})",
                file.display()
            ));
            return;
        }
        if !self.assert_has_stream(file, spec) {
            return;
        }
        let expected = if expected == "-" { "" } else { expected };
        let actual = self.entry_values(file, spec, entry);
        if actual != expected {
            self.fail(format!(
                "{entry} of {spec}: expected '{expected}', got '{actual}' ({})",
                file.display()
            ));
        }
    }

    /// The values of ENTRY for the stream, joined with spaces, "-" for none.
    pub fn stream_value(&self, file: &Path, spec: &str, entry: &str) -> String {
        let value = self.entry_values(file, spec, entry);
        if value.is_empty() {
            "-".to_string()
        } else {
            value
        }
    }

    pub fn frames_with_side_data(&self, file: &Path, kind: &str) -> usize {
        let args = "-v error -select_streams v:0 -show_frames -show_entries frame_side_data=side_data_type -of csv=p=0";
        self.probe(args, file)
            .lines()
            .filter(|line| line.contains(kind))
            .count()
    }

    pub fn assert_frames_with_side_data(&self, file: &Path, kind: &str, expected: usize) {
        if !self.assert_has_stream(file, "v:0") {
            return;
        }
        // "None of the frames" holds for a file that decodes no frame at all.
        let counts = self.probe("-v error -select_streams v:0 -count_frames -count_packets -show_entries stream=nb_read_frames,nb_read_packets -of csv=p=0", file);
        let decoded: Vec<String> = counts
            .lines()
            .map(|line| line.split(',').take(2).collect::<Vec<_>>().join(","))
            .collect();
        let whole = match decoded.as_slice() {
            [line] => line.split_once(',').is_some_and(|(frames, packets)| {
                frames == packets && frames.parse::<u64>().is_ok_and(|frames| frames > 0)
            }),
            _ => false,
        };
        if !whole {
            self.fail(format!(
                "frames with '{kind}': {} decodes {} (frames,packets)",
                file.display(),
                decoded.join(" ")
            ));
            return;
        }
        let actual = self.frames_with_side_data(file, kind);
        if actual != expected {
            self.fail(format!(
                "frames with '{kind}': expected {expected}, got {actual} ({})",
                file.display()
            ));
        }
    }

    /// Every HDR10+ field of each frame that carries them, in display order, one frame per entry.
    pub fn hdr10plus_fields(&self, file: &Path) -> Vec<String> {
        let mut frames = Vec::new();
        let mut fields = String::new();
        let mut keep = false;
        for line in self.probe_lines(
            "-v error -select_streams v:0 -show_entries frame_side_data -of default",
            file,
        ) {
            if line.starts_with("[SIDE_DATA]") {
                fields.clear();
                keep = false;
            } else if line.starts_with("side_data_type=") {
                keep = line.contains("SMPTE2094-40");
            } else if line.starts_with("[/SIDE_DATA]") {
                if keep {
                    frames.push(fields.clone());
                }
                keep = false;
            } else if keep {
                fields.push(' ');
                fields.push_str(&line);
            }
        }
        frames
    }

    /// The HDR10+ metadata of every frame of OUT, in display order, is that of REFERENCE.
    pub fn assert_hdr10plus_matches(&self, out: &Path, reference: &Path) {
        if !self.assert_probeable(out) {
            return;
        }
        let got = self.hdr10plus_fields(out);
        let wanted = self.hdr10plus_fields(reference);
        if wanted.is_empty() {
            self.fail(format!(
                "HDR10+ per frame: {} carries none",
                reference.display()
            ));
            return;
        }
        if got == wanted {
            return;
        }
        let differing = got.iter().zip(&wanted).position(|(a, b)| a != b);
        let problem = match differing {
            Some(frame) => {
                let mut theirs = wanted[frame].split(' ');
                let field = got[frame]
                    .split(' ')
                    .map(|field| (field, theirs.next().unwrap_or_default()))
                    .find(|(mine, theirs)| mine != theirs);
                let (mine, theirs) = field.unwrap_or_default();
                format!("frame {frame} has {mine}, expected {theirs}")
            }
            None => format!("{} frames carry it, expected {}", got.len(), wanted.len()),
        };
        self.fail(format!(
            "HDR10+ per frame: {} against {}: {problem}",
            out.display(),
            reference.display()
        ));
    }

    /// Every frame's Dolby Vision metadata in display order, empty for a frame without.
    pub fn dovi_fields(&self, file: &Path) -> Vec<String> {
        let mut frames: Vec<String> = Vec::new();
        let mut keep = false;
        for line in self.probe_lines(
            "-v error -select_streams v:0 -show_entries frame_side_data -of default",
            file,
        ) {
            if line == "[FRAME]" {
                frames.push(String::new());
            } else if let Some(kind) = line.strip_prefix("side_data_type=") {
                keep = kind == "Dolby Vision Metadata";
            } else if line == "[/SIDE_DATA]" {
                keep = false;
            } else if keep && let Some(frame) = frames.last_mut() {
                frame.push_str(&line);
                frame.push(' ');
            }
        }
        frames
    }

    /// The Dolby Vision metadata of every frame of OUT, in display order, is that of REFERENCE.
    pub fn assert_dovi_matches(&self, out: &Path, reference: &Path) {
        if !self.assert_probeable(out) {
            return;
        }
        let got = self.dovi_fields(out);
        let wanted = self.dovi_fields(reference);
        if wanted.iter().all(String::is_empty) {
            self.fail(format!(
                "Dolby Vision per frame: {} carries none",
                reference.display()
            ));
            return;
        }
        let problem = match got.iter().zip(&wanted).position(|(a, b)| a != b) {
            Some(frame) if got[frame].is_empty() => format!("frame {frame} carries none"),
            Some(frame) if wanted[frame].is_empty() => {
                format!("frame {frame} carries some, expected none")
            }
            Some(frame) => {
                let mut theirs = wanted[frame].split(' ');
                let (mine, theirs) = got[frame]
                    .split(' ')
                    .map(|field| (field, theirs.next().unwrap_or_default()))
                    .find(|(mine, theirs)| mine != theirs)
                    .unwrap_or_default();
                format!("frame {frame} has {mine}, expected {theirs}")
            }
            None if got.len() != wanted.len() => {
                format!("{} frames, expected {}", got.len(), wanted.len())
            }
            None => return,
        };
        self.fail(format!(
            "Dolby Vision per frame: {} against {}: {problem}",
            out.display(),
            reference.display()
        ));
    }

    /// The average RGB of every frame's HDR10+ metadata, joined with spaces.
    pub fn hdr10plus_average_rgb(&self, file: &Path) -> String {
        static AVERAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d*)/100000").unwrap());
        let listing = self.probe(
            "-v error -select_streams v:0 -show_entries frame_side_data=average_maxrgb -of csv=p=0",
            file,
        );
        AVERAGE
            .captures_iter(&listing)
            .map(|found| found[1].to_string())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// EXPECTED is "profile,compatibility id".
    pub fn assert_dovi_record(&self, file: &Path, expected: &str) {
        if !self.assert_has_stream(file, "v:0") {
            return;
        }
        let args = "-v error -select_streams v:0 -show_entries stream_side_data=dv_profile,dv_bl_signal_compatibility_id -of default=nw=1:nk=1";
        let actual = self.probe(args, file).replace('\n', ",");
        if actual != expected {
            self.fail(format!("Dolby Vision record (profile,compatibility): expected '{expected}', got '{actual}' ({})", file.display()));
        }
    }

    fn plain_numbers(listing: &str) -> Vec<(String, f64)> {
        let mut numbers: Vec<(String, f64)> = listing
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(_, value)| !value.contains('='))
            .map(|(name, value)| {
                let (numerator, denominator) = value.split_once('/').unwrap_or((value, ""));
                let value = if number(denominator) != 0.0 {
                    number(numerator) / number(denominator)
                } else {
                    number(numerator)
                };
                (name.to_string(), round(value, 8))
            })
            .collect();
        numbers.sort_by(|a, b| a.0.cmp(&b.0));
        numbers
    }

    /// Mastering display and content light level of the first frame, as plain numbers.
    pub fn hdr_static(&self, file: &Path, format: Option<&str>) -> Vec<(String, f64)> {
        let mut probe = self.ffprobe().args("-v error");
        if let Some(format) = format {
            probe = probe.arg("-f").arg(format);
        }
        let listing = probe
            .args("-select_streams v:0 -read_intervals %+#1 -show_entries")
            .arg(format!("frame_side_data={HDR_STATIC_FIELDS}"))
            .args("-of default=nw=1")
            .arg(file)
            .stdout();
        Self::plain_numbers(&listing)
    }

    /// The same from the container alone.
    pub fn hdr_static_container(&self, file: &Path) -> Vec<(String, f64)> {
        let args = format!(
            "-v error -nofind_stream_info -select_streams v:0 -show_entries stream_side_data={HDR_STATIC_FIELDS} -of default=nw=1"
        );
        Self::plain_numbers(&self.probe(&args, file))
    }

    // Chromaticity to 1/65536 and minimum luminance to 1/16384 are what AV1 can store.
    pub fn assert_hdr_static_match(&self, out: &Path, source: &Path) {
        let wanted = self.hdr_static(source, None);
        let bitstream = self.av1_bitstream(out);
        for place in ["frame", "container", "bitstream"] {
            let got = match (place, &bitstream) {
                ("frame", _) => self.hdr_static(out, None),
                ("container", _) => self.hdr_static_container(out),
                (_, Some(obu)) => self.hdr_static(obu, Some("obu")),
                (_, None) => continue,
            };
            let mut problem = if wanted.is_empty() {
                Some("source has none".to_string())
            } else {
                None
            };
            for index in 0..got.len().max(wanted.len()) {
                match (got.get(index), wanted.get(index)) {
                    (Some(a), Some(b)) if a.0 == b.0 => {
                        let tolerance = match a.0.as_str() {
                            name if name.ends_with("_x") || name.ends_with("_y") => 1.0 / 65536.0,
                            "min_luminance" => 1.0 / 16384.0,
                            _ => 0.5,
                        };
                        if (a.1 - b.1).abs() <= tolerance {
                            continue;
                        }
                        problem = Some(format!("{} is {:.8}, the source {:.8}", a.0, a.1, b.1));
                    }
                    (a, b) => {
                        let name = |field: Option<&(String, f64)>| {
                            field.map_or("nothing".to_string(), |field| field.0.clone())
                        };
                        problem = Some(format!("fields differ: {} against {}", name(a), name(b)));
                    }
                }
                break;
            }
            if let Some(problem) = problem {
                self.fail(format!(
                    "HDR static metadata of {} in the {place}: {problem}",
                    out.display()
                ));
                return;
            }
        }
    }
}
