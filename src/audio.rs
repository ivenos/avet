use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use crate::config::{
    AudioConfig, AudioKind, AudioMode, MaxChannels, Strip, layout_name, output_is_lossless,
    toml_value_to_arg,
};
use crate::ext::external_bin;

const OPUS_LAYOUTS: &[(&str, &[&str])] = &[
    ("mono", &["FC"]),
    ("stereo", &["FL", "FR"]),
    ("3.0", &["FL", "FR", "FC"]),
    ("quad", &["FL", "FR", "BL", "BR"]),
    ("5.0", &["FL", "FR", "FC", "BL", "BR"]),
    ("5.1", &["FL", "FR", "FC", "LFE", "BL", "BR"]),
    ("6.1", &["FL", "FR", "FC", "LFE", "BC", "SL", "SR"]),
    ("7.1", &["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR"]),
];

const NAMED_LAYOUTS: &[(&str, &str)] = &[
    ("mono", "FC"),
    ("stereo", "FL+FR"),
    ("2.1", "FL+FR+LFE"),
    ("3.0", "FL+FR+FC"),
    ("3.0(back)", "FL+FR+BC"),
    ("4.0", "FL+FR+FC+BC"),
    ("quad", "FL+FR+BL+BR"),
    ("quad(side)", "FL+FR+SL+SR"),
    ("3.1", "FL+FR+FC+LFE"),
    ("5.0", "FL+FR+FC+BL+BR"),
    ("5.0(side)", "FL+FR+FC+SL+SR"),
    ("4.1", "FL+FR+FC+LFE+BC"),
    ("5.1", "FL+FR+FC+LFE+BL+BR"),
    ("5.1(side)", "FL+FR+FC+LFE+SL+SR"),
    ("6.0", "FL+FR+FC+BC+SL+SR"),
    ("6.0(front)", "FL+FR+FLC+FRC+SL+SR"),
    ("3.1.2", "FL+FR+FC+LFE+TFL+TFR"),
    ("hexagonal", "FL+FR+FC+BL+BR+BC"),
    ("6.1", "FL+FR+FC+LFE+BC+SL+SR"),
    ("6.1(back)", "FL+FR+FC+LFE+BL+BR+BC"),
    ("6.1(front)", "FL+FR+LFE+FLC+FRC+SL+SR"),
    ("7.0", "FL+FR+FC+BL+BR+SL+SR"),
    ("7.0(front)", "FL+FR+FC+FLC+FRC+SL+SR"),
    ("7.1", "FL+FR+FC+LFE+BL+BR+SL+SR"),
    ("7.1(wide)", "FL+FR+FC+LFE+BL+BR+FLC+FRC"),
    ("7.1(wide-side)", "FL+FR+FC+LFE+FLC+FRC+SL+SR"),
    ("5.1.2", "FL+FR+FC+LFE+SL+SR+TFL+TFR"),
    ("5.1.2(back)", "FL+FR+FC+LFE+BL+BR+TFL+TFR"),
    ("octagonal", "FL+FR+FC+BL+BR+BC+SL+SR"),
    ("cube", "FL+FR+BL+BR+TFL+TFR+TBL+TBR"),
    (
        "hexadecagonal",
        "FL+FR+FC+BL+BR+BC+SL+SR+TFL+TFC+TFR+TBL+TBC+TBR+WL+WR",
    ),
    ("binaural", "BIL+BIR"),
    ("downmix", "DL+DR"),
];

/// Channels swresample drops from a downmix, and where each goes instead, by preference.
const FOLDS: &[(&str, &[&[&str]])] = &[
    ("WL", &[&["FL"]]),
    ("WR", &[&["FR"]]),
    ("SDL", &[&["SL"], &["BL"], &["FL"]]),
    ("SDR", &[&["SR"], &["BR"], &["FR"]]),
];

#[derive(Deserialize)]
struct FfprobeOutput {
    streams: Vec<FfprobeStream>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    /// ffprobe omits this for an MPEG-TS stream it has read no packet of.
    #[serde(default)]
    codec_type: Option<String>,
    /// ffprobe omits this when it cannot identify the codec.
    #[serde(default)]
    codec_name: Option<String>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    channels: Option<u32>,
    #[serde(default)]
    channel_layout: Option<String>,
    #[serde(default)]
    sample_rate: Option<String>,
    #[serde(default)]
    bits_per_raw_sample: Option<String>,
    #[serde(default)]
    sample_fmt: Option<String>,
    #[serde(default)]
    initial_padding: Option<u32>,
    #[serde(default)]
    bit_rate: Option<String>,
    #[serde(default)]
    tags: FfprobeTags,
    #[serde(default)]
    disposition: FfprobeDisposition,
}

#[derive(Deserialize, Default)]
struct FfprobeTags {
    language: Option<String>,
    title: Option<String>,
    /// ffmpeg's MP4 demuxer reports a track name as `name`.
    name: Option<String>,
    #[serde(rename = "BPS")]
    bps: Option<String>,
    #[serde(rename = "BPS-eng")]
    bps_eng: Option<String>,
}

struct AudioTrack {
    audio_index: usize,
    codec_name: String,
    profile: Option<String>,
    channels: Option<u32>,
    channel_layout: Option<String>,
    sample_rate: u32,
    bits_per_raw_sample: u32,
    sample_fmt: String,
    initial_padding: u32,
    language: Option<String>,
    title: Option<String>,
    bit_rate: Option<u64>,
    disposition: crate::title::Disposition,
    default: bool,
}

impl AudioTrack {
    fn is(&self, kind: AudioKind) -> bool {
        let flag = match kind {
            AudioKind::Commentary => crate::title::COMMENTARY,
            AudioKind::AudioDescription => crate::title::AUDIO_DESCRIPTION,
        };
        crate::title::flag_list(
            crate::title::Kind::Audio,
            self.disposition,
            self.title.as_deref(),
        )
        .contains(&flag)
    }
}

struct AudioCodecs {
    lossless: HashSet<String>,
    decodable: HashSet<String>,
}

static AUDIO_CODECS: OnceLock<AudioCodecs> = OnceLock::new();

fn audio_codecs() -> Result<&'static AudioCodecs> {
    if let Some(codecs) = AUDIO_CODECS.get() {
        return Ok(codecs);
    }
    let codecs = probe_audio_codecs()?;
    Ok(AUDIO_CODECS.get_or_init(|| codecs))
}

fn probe_audio_codecs() -> Result<AudioCodecs> {
    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-codecs"]);
    let out = crate::ext::output_with_timeout(&mut cmd, 60, "ffmpeg -codecs")?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg -codecs",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    Ok(parse_audio_codecs(&String::from_utf8_lossy(&out.stdout)))
}

/// Flag 1 = D (decodes), flag 3 = A (audio), flag 6 = S (lossless) in `ffmpeg -codecs`.
fn parse_audio_codecs(stdout: &str) -> AudioCodecs {
    let (mut lossless, mut decodable) = (HashSet::new(), HashSet::new());
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        let (Some(flags), Some(name)) = (fields.next(), fields.next()) else {
            continue;
        };
        let f = flags.as_bytes();
        if f.len() < 6 || f[2] != b'A' {
            continue;
        }
        if f[5] == b'S' {
            lossless.insert(name.to_string());
        }
        if f[0] == b'D' {
            decodable.insert(name.to_string());
        }
    }
    AudioCodecs {
        lossless,
        decodable,
    }
}

static AUDIO_ENCODERS: OnceLock<HashSet<String>> = OnceLock::new();

fn audio_encoders() -> Result<&'static HashSet<String>> {
    if let Some(set) = AUDIO_ENCODERS.get() {
        return Ok(set);
    }
    let set = probe_audio_encoders()?;
    Ok(AUDIO_ENCODERS.get_or_init(|| set))
}

pub fn missing_encoder(config: &AudioConfig) -> Result<Option<String>> {
    let profiles = config.lossless.iter().chain(config.codec_rules.values());
    let mut codecs: Vec<&String> = std::iter::once((config.mode, &config.codec))
        .chain(profiles.map(|p| {
            let codec = if p.codec.is_some() {
                &p.codec
            } else {
                &config.codec
            };
            (p.mode.unwrap_or(config.mode), codec)
        }))
        .filter(|(mode, _)| *mode == AudioMode::Encode)
        .filter_map(|(_, codec)| codec.as_ref())
        .collect();
    if codecs.is_empty() {
        return Ok(None);
    }
    codecs.sort();
    let encoders = audio_encoders().context("list the audio encoders of ffmpeg")?;
    Ok(codecs
        .into_iter()
        .find(|codec| !encoders.contains(*codec))
        .map(|codec| format!("[audio]: ffmpeg has no encoder '{codec}'")))
}

fn probe_audio_encoders() -> Result<HashSet<String>> {
    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-encoders"]);
    let out = crate::ext::output_with_timeout(&mut cmd, 60, "ffmpeg -encoders")?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg -encoders",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    Ok(parse_audio_encoders(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_audio_encoders(stdout: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        let (Some(flags), Some(name)) = (fields.next(), fields.next()) else {
            continue;
        };
        // The legend rows ("A..... = Audio") carry the same flags but no encoder name.
        if flags.len() == 6
            && flags.starts_with('A')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            set.insert(name.to_string());
        }
    }
    set
}

fn is_lossless(codec_name: &str, profile: Option<&str>, lossless: &HashSet<String>) -> bool {
    if codec_name == "dts" {
        return profile.is_some_and(|p| p.contains("MA"));
    }
    codec_name.starts_with("pcm_") || lossless.contains(codec_name)
}

pub(crate) fn codec_display(codec: &str) -> &str {
    match codec {
        "libopus" | "opus" => "Opus",
        "flac" => "FLAC",
        "aac" | "libfdk_aac" => "AAC",
        "ac3" => "AC3",
        "eac3" => "E-AC-3",
        "libmp3lame" | "mp3" => "MP3",
        "alac" => "ALAC",
        "libvorbis" | "vorbis" => "Vorbis",
        other => other,
    }
}

#[derive(Deserialize, Default)]
struct FfprobeDisposition {
    #[serde(default)]
    default: i32,
    #[serde(default)]
    forced: i32,
    #[serde(default)]
    hearing_impaired: i32,
    #[serde(default)]
    visual_impaired: i32,
    #[serde(default)]
    original: i32,
    #[serde(default)]
    comment: i32,
}

impl FfprobeDisposition {
    fn flags(&self) -> crate::title::Disposition {
        crate::title::Disposition {
            forced: self.forced != 0,
            hearing_impaired: self.hearing_impaired != 0,
            comment: self.comment != 0,
            visual_impaired: self.visual_impaired != 0,
        }
    }

    fn to_mkvmerge_flags(&self, tid: usize) -> Vec<String> {
        let t = tid.to_string();
        let yn = |v: i32| if v != 0 { "yes" } else { "no" };
        let mut flags = vec![
            "--default-track-flag".into(),
            format!("{t}:{}", yn(self.default)),
        ];
        let extras: &[(&str, i32)] = &[
            ("--forced-display-flag", self.forced),
            ("--hearing-impaired-flag", self.hearing_impaired),
            ("--visual-impaired-flag", self.visual_impaired),
            ("--original-flag", self.original),
            ("--commentary-flag", self.comment),
        ];
        for (flag, val) in extras {
            if *val != 0 {
                flags.extend([(*flag).to_string(), format!("{t}:yes")]);
            }
        }
        flags
    }
}

#[derive(Deserialize)]
struct FfprobeDispStream {
    #[serde(default)]
    disposition: FfprobeDisposition,
}

#[derive(Deserialize)]
struct FfprobeDispOutput {
    #[serde(default)]
    streams: Vec<FfprobeDispStream>,
}

/// `stream_disposition`, not `stream=disposition`: ffprobe prints an empty object for that one.
fn probe_dispositions(
    path: &Path,
    stream_spec: &str,
    stem: &str,
) -> Result<Vec<FfprobeDispStream>> {
    let probe = crate::ext::ffprobe_json::<FfprobeDispOutput>(
        &[
            STREAMS_ONLY,
            &[
                "-v",
                "error",
                "-select_streams",
                stream_spec,
                "-show_entries",
                "stream_disposition",
                "-of",
                "json",
            ],
        ]
        .concat(),
        path,
    )
    .context("probe the track flags");
    Ok(
        lenient(probe, stem, "keeping mkvmerge's track flags")?
            .map_or_else(Vec::new, |p| p.streams),
    )
}

/// By default ffmpeg reads 5 MB and 5 s of a file, 7 s of an MPEG-TS, to find each stream's parameters.
pub(crate) const LATE_TRACKS: &[&str] = &["-analyzeduration", "300M", "-probesize", "1G"];

/// The gigabyte [`LATE_TRACKS`] reads takes minutes on a slow share.
pub(crate) fn probe_secs(options: &[&str], secs: u64) -> u64 {
    if options.is_empty() {
        secs
    } else {
        secs + 3600
    }
}

/// ffprobe otherwise keeps every packet it reads while it looks for the streams.
pub const STREAMS_ONLY: &[&str] = &["-fflags", "+nobuffer"];

fn probe_audio_tracks(source_file: &Path, options: &[&str]) -> Result<Vec<AudioTrack>> {
    let parsed: FfprobeOutput = crate::ext::ffprobe_json_with_timeout(
        &[options, STREAMS_ONLY, &["-v", "error",
          "-show_entries",
          "stream=codec_type,codec_name,profile,channels,channel_layout,sample_rate,bits_per_raw_sample,sample_fmt,initial_padding,bit_rate:stream_tags=language,title,name,BPS,BPS-eng:stream_disposition=default,forced,hearing_impaired,visual_impaired,comment",
          "-of", "json"]].concat(),
        source_file,
        probe_secs(options, 120),
    )?;

    let number = |s: Option<String>| s.and_then(|s| s.parse().ok()).unwrap_or(0);
    Ok(parsed
        .streams
        .into_iter()
        .filter(|s| s.codec_type.as_deref() == Some("audio"))
        .enumerate()
        .map(|(i, s)| AudioTrack {
            audio_index: i,
            codec_name: s.codec_name.unwrap_or_else(|| "unknown".into()),
            profile: s.profile,
            channels: s.channels,
            channel_layout: s.channel_layout,
            sample_rate: number(s.sample_rate),
            // ffprobe names no depth for PCM.
            bits_per_raw_sample: match (number(s.bits_per_raw_sample), s.sample_fmt.as_deref()) {
                (0, Some("u8" | "u8p" | "s16" | "s16p")) => 16,
                (bits, _) => bits,
            },
            sample_fmt: s.sample_fmt.unwrap_or_default(),
            initial_padding: s.initial_padding.unwrap_or(0),
            language: s.tags.language,
            title: s.tags.title.or(s.tags.name),
            bit_rate: [s.bit_rate, s.tags.bps, s.tags.bps_eng]
                .into_iter()
                .flatten()
                .find_map(|b| b.parse().ok()),
            disposition: s.disposition.flags(),
            default: s.disposition.default != 0,
        })
        .collect())
}

struct Span {
    start: f64,
    duration: f64,
    matroska: bool,
}

fn source_span(source_file: &Path) -> Result<Option<Span>> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        format: Format,
    }
    #[derive(Deserialize, Default)]
    struct Format {
        #[serde(default)]
        format_name: String,
        start_time: Option<String>,
        duration: Option<String>,
    }

    let probe: Probe = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-show_entries",
            "format=format_name,start_time,duration",
            "-of",
            "json",
        ],
        source_file,
    )
    .context("probe the source duration")?;
    let secs = |s: Option<String>| {
        s.and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite())
    };
    Ok(secs(probe.format.duration).map(|duration| Span {
        start: secs(probe.format.start_time).unwrap_or(0.0),
        duration,
        matroska: probe.format.format_name.contains("matroska"),
    }))
}

fn lenient<T>(probe: Result<T>, stem: &str, what: &str) -> Result<Option<T>> {
    match probe {
        Ok(value) => Ok(Some(value)),
        Err(e) if crate::job::is_transient(&e) => Err(e),
        Err(e) => {
            tracing::warn!("[{stem}] {what}: {e:#}");
            Ok(None)
        }
    }
}

/// The widest layout of a track that changes it midway; ffmpeg opens the encoder on the first frame.
fn switched_layout(
    source_file: &Path,
    audio_index: usize,
    span: Option<&Span>,
    options: &[&str],
) -> Result<Option<(String, u32)>> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
        #[serde(default)]
        frames: Vec<Frame>,
    }
    #[derive(Deserialize)]
    struct Stream {
        index: usize,
        codec_type: Option<String>,
    }
    #[derive(Deserialize)]
    struct Frame {
        stream_index: Option<usize>,
        channels: Option<u32>,
        channel_layout: Option<String>,
    }

    const SAMPLES: u32 = 40;
    let mut intervals = vec!["%+1".to_string()];
    if let Some(span) = span {
        let step = span.duration / f64::from(SAMPLES);
        intervals
            .extend((1..SAMPLES).map(|k| format!("{:.3}%+1", span.start + f64::from(k) * step)));
    }
    // With only the audio selected, a seek in Matroska reads everything up to its target.
    // In MP4 a cover or a running subtitle comes first after a seek and ends the interval early.
    let all_streams = span.is_some_and(|s| s.matroska);
    let audio = format!("a:{audio_index}");
    let select: &[&str] = if all_streams {
        &[]
    } else {
        &["-select_streams", &audio]
    };
    let probe: Probe = crate::ext::ffprobe_json(
        &[
            options,
            select,
            &[
                "-v",
                "error",
                "-skip_frame:v",
                "all",
                "-read_intervals",
                &intervals.join(","),
                "-show_entries",
                "stream=index,codec_type:frame=stream_index,channels,channel_layout",
                "-of",
                "json",
            ],
        ]
        .concat(),
        source_file,
    )
    .with_context(|| format!("probe the channel layouts of audio track {audio_index}"))?;
    let stream = probe
        .streams
        .iter()
        .filter(|s| s.codec_type.as_deref() == Some("audio"))
        .nth(if all_streams { audio_index } else { 0 })
        .map(|s| s.index);
    let layouts: Vec<(u32, String)> = probe
        .frames
        .into_iter()
        .filter(|f| f.stream_index == stream)
        .filter_map(|f| Some((f.channels?, f.channel_layout?)))
        .collect();
    let Some(widest) = layouts.iter().max_by_key(|(channels, _)| *channels) else {
        return Ok(None);
    };
    Ok(layouts
        .iter()
        .any(|l| l != widest)
        .then(|| (widest.1.clone(), widest.0)))
}

/// Into a seekable sink: into a pipe the muxer cannot finish ADTS AAC's header and refuses it.
fn copies_into_matroska(source_file: &Path, audio_index: usize, options: &[&str]) -> Result<bool> {
    use std::os::unix::process::ExitStatusExt;

    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(options)
        .arg("-i")
        .arg(source_file)
        .args([
            "-map",
            &format!("0:a:{audio_index}"),
            "-c",
            "copy",
            "-frames:a",
            "1",
            "-f",
            "matroska",
            "/dev/null",
        ]);
    let out = crate::ext::output_with_timeout(&mut cmd, 300, "ffmpeg copy check")?;
    let message = String::from_utf8_lossy(&out.stderr);
    if out.status.signal().is_some() || message.contains("Error opening input") {
        return Err(crate::ext::tool_error(
            "ffmpeg copy check",
            out.status,
            &message,
        ));
    }
    Ok(out.status.success())
}

fn pcm_codec(track: &AudioTrack) -> &'static str {
    match (track.sample_fmt.as_str(), track.bits_per_raw_sample) {
        ("flt" | "fltp", _) => "pcm_f32le",
        ("dbl" | "dblp", _) => "pcm_f64le",
        (_, 1..=16) | ("u8" | "u8p" | "s16" | "s16p", 0) => "pcm_s16le",
        (_, 17..=24) => "pcm_s24le",
        _ => "pcm_s32le",
    }
}

/// Milliseconds of Opus an MP4 edit list hides. ffmpeg's Matroska muxer adds them to the codec delay, mkvmerge resets that to the pre-skip of the Opus header.
fn opus_edit_ms(source_file: &Path, track: &AudioTrack) -> Result<i64> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
    }
    #[derive(Deserialize)]
    struct Stream {
        #[serde(default)]
        extradata: String,
    }

    if track.codec_name != "opus" || track.initial_padding == 0 {
        return Ok(0);
    }
    let probe: Probe = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            &format!("a:{}", track.audio_index),
            "-show_data",
            "-show_entries",
            "stream=extradata",
            "-of",
            "json",
        ],
        source_file,
    )?;
    let pre_skip = probe
        .streams
        .first()
        .and_then(|s| opus_pre_skip(&s.extradata));
    Ok(pre_skip.map_or(0, |n| {
        (i64::from(track.initial_padding.saturating_sub(n)) + 24) / 48
    }))
}

fn opus_pre_skip(extradata: &str) -> Option<u32> {
    let line = extradata
        .lines()
        .find_map(|l| l.strip_prefix("00000000: "))?;
    let group = line.split(' ').nth(5)?;
    line.starts_with("4f70 7573 4865 6164 ")
        .then(|| u32::from_str_radix(group, 16).ok())
        .flatten()
        .map(|n| u32::from((n as u16).swap_bytes()))
}

/// Encoder priming or audio before an MP4 edit; a codec delay reaches Matroska by itself.
fn preroll_packets(source_file: &Path, track: &AudioTrack, options: &[&str]) -> Result<usize> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        packets: Vec<Packet>,
    }
    #[derive(Deserialize)]
    struct Packet {
        duration_time: Option<String>,
        #[serde(default)]
        flags: String,
        #[serde(default)]
        side_data_list: Vec<SideData>,
    }
    #[derive(Deserialize)]
    struct SideData {
        skip_samples: Option<u64>,
    }

    let probe: Probe = crate::ext::ffprobe_json(
        &[
            options,
            &[
                "-v",
                "error",
                "-select_streams",
                &format!("a:{}", track.audio_index),
                "-read_intervals",
                "%+30",
                "-show_entries",
                "packet=duration_time,flags:packet_side_data=skip_samples",
                "-of",
                "json",
            ],
        ]
        .concat(),
        source_file,
    )?;
    let Some(skip) = probe
        .packets
        .first()
        .and_then(|p| p.side_data_list.iter().find_map(|s| s.skip_samples))
    else {
        // ffmpeg marks the Vorbis packets an MP4 edit hides, but gives them no samples to skip.
        return Ok(probe
            .packets
            .iter()
            .take_while(|p| p.flags.contains('D'))
            .count());
    };
    if track.initial_padding > 0 {
        return Ok(0);
    }
    let samples = probe.packets.iter().map(|p| {
        p.duration_time
            .as_deref()
            .and_then(|d| d.parse::<f64>().ok())
            .map(|d| d * f64::from(track.sample_rate))
    });
    Ok(whole_packets_within(skip as f64, samples))
}

fn whole_packets_within(skip: f64, samples: impl Iterator<Item = Option<f64>>) -> usize {
    let mut covered = 0.0;
    let mut count = 0;
    for n in samples {
        match n {
            Some(n) if n > 0.0 && covered + n / 2.0 < skip => {
                covered += n;
                count += 1;
            }
            _ => break,
        }
    }
    count
}

pub(crate) fn channel_names(layout: &str) -> Option<Vec<&str>> {
    let layout = layout
        .split_once(" channels (")
        .and_then(|(_, names)| names.strip_suffix(')'))
        .unwrap_or(layout);
    let decomposition = NAMED_LAYOUTS
        .iter()
        .find(|(name, _)| *name == layout)
        .map_or(layout, |(_, d)| d);
    let names: Vec<&str> = decomposition.split('+').collect();
    names
        .iter()
        .all(|n| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        })
        .then_some(names)
}

/// The smallest Opus layout with a place for every source channel, else one by channel count.
fn opus_layout(layout: Option<&str>, channels: Option<u32>) -> (&'static str, String) {
    let substitute = |c: &str| match c {
        "SL" => Some("BL"),
        "SR" => Some("BR"),
        "BL" => Some("SL"),
        "BR" => Some("SR"),
        "DL" | "BIL" => Some("FL"),
        "DR" | "BIR" => Some("FR"),
        _ => None,
    };
    let source = layout.and_then(channel_names);
    if let Some(source) = &source {
        for (name, target) in OPUS_LAYOUTS {
            let placed: Option<Vec<(&str, &str)>> = source
                .iter()
                .map(|c| {
                    if target.contains(c) {
                        Some((*c, *c))
                    } else {
                        substitute(c)
                            .filter(|s| target.contains(s) && !source.contains(s))
                            .map(|s| (*c, s))
                    }
                })
                .collect();
            let Some(placed) = placed else { continue };
            let upmix = format!("aformat=channel_layouts={name}");
            if placed.iter().all(|(from, to)| from == to) {
                return (name, upmix);
            }
            let map = placed
                .iter()
                .map(|(from, to)| format!("{from}-{to}"))
                .collect::<Vec<_>>()
                .join("|");
            return (name, format!("channelmap=map={map},{upmix}"));
        }
    }
    let count = source
        .as_ref()
        .map_or(channels.unwrap_or(2), |s| s.len() as u32)
        .clamp(1, 8);
    let name = OPUS_LAYOUTS[count as usize - 1].0;
    let fold = source
        .as_deref()
        .and_then(fold_unplaced)
        .map(|f| f + ",")
        .unwrap_or_default();
    (name, format!("{fold}aformat=channel_layouts={name}"))
}

fn opus_target(
    layout: Option<&str>,
    channels: Option<u32>,
    max: Option<MaxChannels>,
) -> (&'static str, String) {
    let (name, filter) = opus_layout(layout, channels);
    let count = OPUS_LAYOUTS
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(1, |(_, c)| c.len() as u32);
    match max.filter(|max| count > max.channels()) {
        Some(max) => {
            let name = layout_name(max.channels());
            (name, fold_and_mix(layout, name))
        }
        None => (name, filter),
    }
}

fn opus_bitrate(bitrate: String, layout: &str, audio_index: usize, stem: &str) -> String {
    let channels = OPUS_LAYOUTS
        .iter()
        .find(|(n, _)| *n == layout)
        .map_or(1, |(_, c)| c.len()) as u64;
    let max = 256_000 * channels;
    match crate::config::parse_bitrate(&bitrate) {
        Ok(bits) if bits > max => {
            tracing::warn!(
                "[{stem}] audio track {audio_index}: libopus takes at most {}k for {layout} - using that instead of {bitrate}",
                max / 1000
            );
            format!("{}k", max / 1000)
        }
        _ => bitrate,
    }
}

/// Lowers only the peaks. alimiter delays the sound by its attack where Matroska has rounded the timestamps.
const LIMITER: &str = "alimiter=limit=0.89:attack=1:level=false:latency=true";

/// ffmpeg lowers a whole downmix by up to 8 dB for some sample formats and lets the others clip.
fn downmix(layout: &str) -> String {
    format!("aresample=ochl={layout}:osf=fltp:rematrix_maxval=1000,{LIMITER}")
}

fn fold_and_mix(source: Option<&str>, target: &str) -> String {
    let fold = source
        .and_then(channel_names)
        .and_then(|names| fold_unplaced(&names));
    match fold {
        Some(fold) => format!("{fold},{}", downmix(target)),
        None => downmix(target),
    }
}

/// In float, so the sums cannot clip before the limiter.
fn fold_unplaced(source: &[&str]) -> Option<String> {
    let folds = |c: &str| {
        FOLDS
            .iter()
            .find(|(f, _)| *f == c)
            .map(|(_, places)| *places)
    };
    let mut rows: Vec<(&str, Vec<&str>)> = source
        .iter()
        .filter(|c| folds(c).is_none())
        .map(|c| (*c, Vec::new()))
        .collect();
    let mut folded = false;
    for &c in source {
        let Some(places) = folds(c) else { continue };
        match places
            .iter()
            .find(|p| p.iter().all(|d| rows.iter().any(|(k, _)| k == d)))
        {
            Some(place) => {
                for d in *place {
                    if let Some(row) = rows.iter_mut().find(|(k, _)| k == d) {
                        row.1.push(c);
                    }
                }
                folded = true;
            }
            None => rows.push((c, Vec::new())),
        }
    }
    if !folded {
        return None;
    }
    let layout = rows.iter().map(|(k, _)| *k).collect::<Vec<_>>().join("+");
    let gains = rows
        .iter()
        .map(|(k, extra)| {
            format!(
                "{k}={k}{}",
                extra
                    .iter()
                    .map(|x| format!("+0.7071*{x}"))
                    .collect::<String>()
            )
        })
        .collect::<Vec<_>>()
        .join("|");
    Some(format!(
        "aformat=sample_fmts=fltp,pan={layout}|{gains},{LIMITER}"
    ))
}

pub(crate) fn strip_codec_marker(title: &str, marker: &str) -> String {
    let Some((before, group)) = title.strip_suffix(')').and_then(|t| t.rsplit_once('(')) else {
        return title.to_string();
    };
    let source = crate::title::known_channels(before);
    let is_marker = |item: &str| {
        item == marker
            || item
                .strip_prefix(marker)
                .and_then(|rest| rest.strip_prefix(' '))
                .is_some_and(|written| {
                    crate::title::is_channels(written)
                        && source.as_deref().is_some_and(|source| source != written)
                })
    };
    let items: Vec<&str> = group.split(',').map(str::trim).collect();
    if !items.iter().any(|item| is_marker(item)) {
        return title.to_string();
    }
    let rest: Vec<&str> = items
        .into_iter()
        .filter(|item| !item.is_empty() && !is_marker(item))
        .collect();
    let before = before.trim_end();
    match (before.is_empty(), rest.is_empty()) {
        (_, true) => before.to_string(),
        (true, false) => format!("({})", rest.join(", ")),
        (false, false) => format!("{before} ({})", rest.join(", ")),
    }
}

enum Action {
    Copy {
        preroll: usize,
        edit_ms: i64,
    },
    Pcm {
        codec: &'static str,
    },
    Encode {
        codec: String,
        bitrate: Option<String>,
        options: Vec<(String, String)>,
        layout: Option<(&'static str, String)>,
        written: Written,
    },
}

struct Written {
    layout: Option<String>,
    channels: Option<u32>,
}

impl Written {
    fn source(track: &AudioTrack) -> Self {
        Written {
            layout: track.channel_layout.clone(),
            channels: track.channels,
        }
    }

    /// Matroska stores no layout for PCM.
    fn or_source(self, track: &AudioTrack) -> Self {
        if self.layout.is_none() && self.channels == track.channels {
            Written::source(track)
        } else {
            self
        }
    }
}

struct Encoder<'a> {
    codec: &'a str,
    bitrate: Option<&'a str>,
    options: &'a [(String, String)],
    filter: Option<&'a str>,
    bits: u32,
}

fn encoder_args(cmd: &mut Command, out_idx: usize, e: &Encoder) {
    if let Some(filter) = e.filter {
        cmd.args([format!("-filter:a:{out_idx}"), filter.to_owned()]);
    }
    cmd.args([format!("-c:a:{out_idx}"), e.codec.to_owned()]);
    // libopus takes 8 to 48 kHz, and ffmpeg picks the nearest: 32 kHz would become 24.
    if e.codec.contains("opus") {
        cmd.args([format!("-ar:a:{out_idx}"), "48000".into()]);
    }
    // ffmpeg's FLAC encoder cuts deeper samples to 24 bits unless allowed experimental ones.
    if e.codec == "flac" && e.bits > 24 {
        cmd.args([format!("-strict:a:{out_idx}"), "experimental".into()]);
    }
    // A mix is in float, which the encoder stores with 24 bits.
    let short = match e.codec {
        "flac" => Some("s16"),
        "alac" => Some("s16p"),
        _ => None,
    };
    if let Some(short) = short
        && e.filter.is_some()
        && (1..=16).contains(&e.bits)
    {
        cmd.args([format!("-sample_fmt:a:{out_idx}"), short.into()]);
    }
    if let Some(b) = e.bitrate {
        cmd.args([format!("-b:a:{out_idx}"), b.to_owned()]);
    }
    for (k, v) in e.options {
        cmd.args([format!("-{k}:a:{out_idx}"), v.clone()]);
    }
}

/// ffmpeg mixes a layout the encoder does not take down to one it does, which only the encoded stream shows.
fn encoded_layout(
    source_file: &Path,
    audio_index: usize,
    encoder: &Encoder,
    options: &[&str],
    scratch: &Path,
) -> Result<Option<Written>> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
    }
    #[derive(Deserialize)]
    struct Stream {
        channels: Option<u32>,
        channel_layout: Option<String>,
    }

    let sample = scratch.join("layout.mka");
    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-t",
        "1",
    ])
    .args(options)
    .arg("-i")
    .arg(source_file)
    .args(["-map", &format!("0:a:{audio_index}")]);
    encoder_args(&mut cmd, 0, encoder);
    cmd.args(["-f", "matroska"]).arg(&sample);
    let out = crate::ext::output_with_timeout(&mut cmd, 300, "ffmpeg layout probe");
    let written = match out {
        Ok(out) if !out.status.success() => Err(crate::ext::tool_error(
            "ffmpeg layout probe",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        )),
        Ok(_) => crate::ext::ffprobe_json::<Probe>(
            &[
                "-v",
                "error",
                "-select_streams",
                "a:0",
                "-show_entries",
                "stream=channels,channel_layout",
                "-of",
                "json",
            ],
            &sample,
        )
        .map(|p| {
            p.streams.into_iter().next().map(|s| Written {
                layout: s.channel_layout.filter(|l| !l.is_empty() && l != "unknown"),
                channels: s.channels,
            })
        }),
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&sample);
    written
}

struct PlannedTrack {
    audio_index: usize,
    codec_name: String,
    profile: Option<String>,
    channels: Option<u32>,
    channel_layout: Option<String>,
    sample_rate: u32,
    bits_per_raw_sample: u32,
    bit_rate: Option<u64>,
    language: Option<String>,
    title: Option<String>,
    named: Option<String>,
    lossless: bool,
    default: bool,
    action: Action,
}

pub struct AudioPlan {
    tracks: Vec<PlannedTrack>,
    /// The source's default track is left out, so the first kept one takes its place.
    default_moves: bool,
    probe: &'static [&'static str],
    stem: String,
}

/// A rule keyed by a name ffprobe never reports, such as `ac-3`, leaves its tracks on the default.
fn warn_about_unknown_codec_rules(config: &AudioConfig, decodable: &HashSet<String>) {
    for key in unknown_codec_rules(config.codec_rules.keys(), decodable) {
        tracing::warn!(
            "audio.codec_rules.{key} is neither a codec name ffmpeg knows nor a format, so it matches no track"
        );
    }
}

fn unknown_codec_rules<'a>(
    keys: impl IntoIterator<Item = &'a String>,
    decodable: &HashSet<String>,
) -> Vec<&'a str> {
    keys.into_iter()
        .map(String::as_str)
        .filter(|key| {
            !decodable.contains(*key)
                && !crate::title::AUDIO_FORMATS.contains(key)
                && !decodable
                    .iter()
                    .any(|codec| crate::title::audio_format(codec, None) == *key)
        })
        .collect()
}

/// An MPEG-TS can announce a stream it never carries, or start one late.
fn described(track: &AudioTrack) -> bool {
    track.sample_rate > 0 && track.channels.unwrap_or(0) > 0
}

/// Matroska and MP4 describe a track that starts late, but ffprobe leaves out its profile and depth.
fn examined(track: &AudioTrack) -> bool {
    described(track)
        && decoded(
            &track.codec_name,
            &track.sample_fmt,
            track.channels,
            track.channel_layout.as_deref(),
        )
}

pub(crate) fn decoded(
    codec: &str,
    sample_fmt: &str,
    channels: Option<u32>,
    layout: Option<&str>,
) -> bool {
    // PCM never has a layout in Matroska, and ffprobe assumes one for mono and stereo.
    !sample_fmt.is_empty()
        && (layout.is_some() || channels.is_some_and(|c| c <= 2) || codec.starts_with("pcm_"))
}

fn starts_late(track: &AudioTrack, decodable: &HashSet<String>) -> bool {
    !described(track) || (!examined(track) && decodable.contains(&track.codec_name))
}

fn without_kinds(tracks: Vec<AudioTrack>, kinds: &[AudioKind], stem: &str) -> Vec<AudioTrack> {
    let kind_of = |t: &AudioTrack| kinds.iter().copied().find(|k| t.is(*k));
    if !tracks.is_empty() && tracks.iter().all(|t| kind_of(t).is_some()) {
        tracing::warn!("[{stem}] audio.leave_out matches every audio track - all of them are kept");
        return tracks;
    }
    let (left_out, kept): (Vec<_>, Vec<_>) = tracks.into_iter().partition(|t| kind_of(t).is_some());
    for t in &left_out {
        tracing::info!(
            "[{stem}] audio track {} ({}) left out as {}",
            t.audio_index,
            t.language.as_deref().unwrap_or("und"),
            match kind_of(t) {
                Some(AudioKind::AudioDescription) => "audio description",
                _ => "commentary",
            }
        );
    }
    kept
}

pub fn plan(
    source_file: &Path,
    config: &AudioConfig,
    stem: &str,
    scratch: &Path,
) -> Result<AudioPlan> {
    let none = || AudioPlan {
        tracks: vec![],
        default_moves: false,
        probe: &[],
        stem: stem.to_owned(),
    };
    let mut tracks = probe_audio_tracks(source_file, &[]).context("probe audio tracks")?;
    if tracks.is_empty() {
        return Ok(none());
    }
    let codecs = audio_codecs().context("list the audio codecs of ffmpeg")?;
    let mut probe: &'static [&'static str] = &[];
    if tracks.iter().any(|t| starts_late(t, &codecs.decodable)) {
        let deeper = probe_audio_tracks(source_file, LATE_TRACKS)
            .context("probe audio tracks that start late")?;
        let count = |of: fn(&AudioTrack) -> bool| {
            [&tracks, &deeper].map(|tracks| tracks.iter().filter(|t| of(t)).count())
        };
        let [described_before, described_now] = count(described);
        let [examined_before, examined_now] = count(examined);
        if deeper.len() == tracks.len() && described_now >= described_before {
            if described_now > described_before {
                probe = LATE_TRACKS;
            }
            if described_now > described_before || examined_now > examined_before {
                tracks = deeper;
            }
        }
    }
    let (tracks, empty): (Vec<AudioTrack>, Vec<AudioTrack>) =
        tracks.into_iter().partition(described);
    for t in empty {
        tracing::warn!(
            "[{stem}] audio track {} ({}) has no sample rate or channel count - skipped",
            t.audio_index,
            t.codec_name
        );
    }

    let has_default = tracks.iter().any(|t| t.default);
    let tracks = without_kinds(tracks, &config.leave_out, stem);

    let languages: Vec<&str> = tracks
        .iter()
        .map(|t| t.language.as_deref().unwrap_or("und"))
        .collect();
    let languages = languages.join(", ");
    let mut read = None;
    let (mut kept, mut left_out) = (Vec::with_capacity(tracks.len()), Vec::new());
    for t in tracks {
        let legacy = || Ok(Languages::cached(&mut read, source_file)?.legacy_audio(t.audio_index));
        if language_selected(&config.language_whitelist, t.language.as_deref(), legacy)
            .with_context(|| {
                format!(
                    "match audio track {} against the language whitelist",
                    t.audio_index
                )
            })?
        {
            kept.push(t);
        } else {
            left_out.push(t);
        }
    }
    if whitelist_matched_none(kept.iter().map(|t| t.language.as_deref()), left_out.len()) {
        tracing::warn!(
            "[{stem}] the language whitelist {:?} matched none of the audio tracks ({languages}) - all of them are kept",
            config.language_whitelist
        );
        kept.append(&mut left_out);
        kept.sort_by_key(|t| t.audio_index);
    }
    for t in &left_out {
        tracing::info!(
            "[{stem}] audio track {} ({}) left out by the language whitelist",
            t.audio_index,
            t.language.as_deref().unwrap_or("und")
        );
    }

    if kept.is_empty() {
        return Ok(none());
    }

    warn_about_unknown_codec_rules(config, &codecs.decodable);
    let mut planned = Vec::with_capacity(kept.len());
    let mut span = None;
    for mut track in kept {
        let lossless = is_lossless(
            &track.codec_name,
            track.profile.as_deref(),
            &codecs.lossless,
        );
        let decodable = codecs.decodable.contains(&track.codec_name);
        let format = crate::title::audio_format(&track.codec_name, track.profile.as_deref());
        let r = config.resolve(&track.codec_name, &format, lossless);
        let action = if r.mode == AudioMode::Copy || !decodable {
            if copies_into_matroska(source_file, track.audio_index, probe)? {
                if r.mode == AudioMode::Encode {
                    tracing::warn!(
                        "[{stem}] audio track {} ({}): ffmpeg cannot decode it - copied instead",
                        track.audio_index,
                        track.codec_name
                    );
                }
                let preroll = preroll_packets(source_file, &track, probe).with_context(|| {
                    format!("probe the priming of audio track {}", track.audio_index)
                })?;
                let edit_ms = opus_edit_ms(source_file, &track).with_context(|| {
                    format!("probe the edit list of audio track {}", track.audio_index)
                })?;
                Action::Copy { preroll, edit_ms }
            } else if decodable {
                Action::Pcm {
                    codec: pcm_codec(&track),
                }
            } else {
                tracing::warn!(
                    "[{stem}] audio track {} ({}): ffmpeg can neither decode it nor copy it into Matroska - skipped",
                    track.audio_index,
                    track.codec_name
                );
                continue;
            }
        } else {
            let codec = r.codec.ok_or_else(|| {
                anyhow::anyhow!(
                    "audio track {}: codec is required when mode = encode",
                    track.audio_index
                )
            })?;
            if !audio_encoders()
                .context("list the audio encoders of ffmpeg")?
                .contains(codec)
            {
                anyhow::bail!(
                    "audio track {}: ffmpeg has no encoder '{codec}'",
                    track.audio_index
                );
            }
            let what = format!("audio track {}", track.audio_index);
            if span.is_none() {
                span = Some(lenient(source_span(source_file), stem, &what)?.flatten());
            }
            let switched = lenient(
                switched_layout(
                    source_file,
                    track.audio_index,
                    span.as_ref().and_then(Option::as_ref),
                    probe,
                ),
                stem,
                &what,
            )?
            .flatten();
            if let Some((layout, channels)) = &switched {
                tracing::info!(
                    "[{stem}] audio track {}: changes its channel layout midway - encoding all of it as {layout}",
                    track.audio_index
                );
                track.channel_layout = Some(layout.clone());
                track.channels = Some(*channels);
            }
            if let Some(channels) = track.channels.filter(|&c| c > 8) {
                anyhow::bail!(
                    "audio track {} has {channels} channels, and avet encodes tracks with up to 8 channels only: copy it with {} = {{ mode = \"copy\" }} in [audio.codec_rules]",
                    track.audio_index,
                    track.codec_name
                );
            }
            // Without a layout, as for PCM in Matroska, ffmpeg takes three channels as 2.1 and four as 4.0.
            let unnamed = match (&track.channel_layout, track.channels) {
                (None, Some(3)) => Some("channelmap=map=0|1|2:channel_layout=3.0"),
                (None, Some(4)) => Some("channelmap=map=0|1|2|3:channel_layout=quad"),
                _ => None,
            };
            let widen = switched
                .map(|(layout, _)| format!("aformat=channel_layouts={layout}"))
                .or(unnamed.map(str::to_owned));
            let limit = r
                .max_channels
                .filter(|max| track.channels.is_some_and(|c| c > max.channels()));
            let layout = if codec.contains("opus") {
                let (name, filter) = opus_target(
                    track.channel_layout.as_deref(),
                    track.channels,
                    r.max_channels,
                );
                Some((
                    name,
                    widen.map_or_else(|| filter.clone(), |w| format!("{w},{filter}")),
                ))
            } else {
                widen.map(|w| (layout_name(track.channels.unwrap_or(2)), w))
            };
            let mut options: Vec<(String, String)> = r
                .options
                .iter()
                .map(|(k, v)| (k.clone(), toml_value_to_arg(v)))
                .collect();
            options.sort();
            let written = match &layout {
                Some((name, _)) if codec.contains("opus") => Written {
                    layout: Some((*name).to_owned()),
                    channels: OPUS_LAYOUTS
                        .iter()
                        .find(|(n, _)| n == name)
                        .map(|(_, c)| c.len() as u32),
                },
                _ => {
                    let limited = limit.map(|max| {
                        let mix = downmix(layout_name(max.channels()));
                        match &layout {
                            Some((_, widen)) => format!("{widen},{mix}"),
                            None => mix,
                        }
                    });
                    let encoder = Encoder {
                        codec,
                        bitrate: None,
                        options: &options,
                        filter: limited
                            .as_deref()
                            .or(layout.as_ref().map(|(_, f)| f.as_str())),
                        bits: track.bits_per_raw_sample,
                    };
                    match encoded_layout(source_file, track.audio_index, &encoder, probe, scratch) {
                        Ok(written) => written,
                        Err(e) if crate::job::is_transient(&e) => return Err(e),
                        Err(e) => {
                            tracing::debug!("[{stem}] {what}: {e:#}");
                            None
                        }
                    }
                    .map(|w| w.or_source(&track))
                    .unwrap_or_else(|| match limit {
                        Some(max) => Written {
                            layout: Some(layout_name(max.channels()).to_owned()),
                            channels: Some(max.channels()),
                        },
                        None => Written::source(&track),
                    })
                }
            };
            let mixed_to = written
                .channels
                .filter(|&to| !codec.contains("opus") && track.channels.is_some_and(|c| to < c));
            let layout = match mixed_to {
                Some(channels) => {
                    let name = layout_name(channels);
                    let mix = fold_and_mix(
                        track.channel_layout.as_deref(),
                        written.layout.as_deref().unwrap_or(name),
                    );
                    Some((
                        name,
                        layout.map_or_else(|| mix.clone(), |(_, widen)| format!("{widen},{mix}")),
                    ))
                }
                None => layout,
            };
            let bitrate = if output_is_lossless(codec) {
                None
            } else {
                let b = r
                    .bitrate
                    .and_then(|b| match &layout {
                        Some((name, _)) if codec.contains("opus") => b.resolve_layout(name),
                        _ => b.resolve(written.channels),
                    })
                    .map(str::to_owned);
                if b.is_none() {
                    tracing::warn!(
                        "[{stem}] audio track {}: no bitrate for {} channels, using encoder default",
                        track.audio_index,
                        written
                            .channels
                            .map_or_else(|| "?".into(), |c| c.to_string()),
                    );
                }
                b
            };
            let bitrate = match (&layout, bitrate) {
                (Some((name, _)), Some(b)) if codec == "libopus" => {
                    Some(opus_bitrate(b, name, track.audio_index, stem))
                }
                (_, b) => b,
            };
            Action::Encode {
                codec: codec.to_owned(),
                bitrate,
                options,
                layout,
                written,
            }
        };
        let named = config
            .title
            .as_deref()
            .map(|template| track_title(template, &track, &action));
        planned.push(PlannedTrack {
            audio_index: track.audio_index,
            codec_name: track.codec_name,
            profile: track.profile,
            channels: track.channels,
            channel_layout: track.channel_layout,
            sample_rate: track.sample_rate,
            bits_per_raw_sample: track.bits_per_raw_sample,
            bit_rate: track.bit_rate,
            language: track.language,
            title: track.title,
            named,
            lossless,
            default: track.default,
            action,
        });
    }

    Ok(AudioPlan {
        default_moves: has_default && !planned.iter().any(|t| t.default),
        tracks: planned,
        probe,
        stem: stem.to_owned(),
    })
}

impl AudioPlan {
    pub fn provenance(&self, source_name: &str) -> Vec<(usize, crate::provenance::Tags)> {
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(tid, t)| {
                let Action::Encode {
                    codec,
                    bitrate,
                    options,
                    written,
                    ..
                } = &t.action
                else {
                    return None;
                };
                let written = crate::title::channels(written.layout.as_deref(), written.channels);
                let settings: Vec<String> = bitrate
                    .iter()
                    .filter_map(|b| crate::config::parse_bitrate(b).ok())
                    .map(crate::provenance::kbps)
                    .chain(options.iter().map(|(k, v)| format!("{k}={v}")))
                    .chain(Some(written).filter(|w| !w.is_empty()))
                    .collect();
                let mut format = source_label(&t.codec_name, t.profile.as_deref());
                let channels = crate::title::channels(t.channel_layout.as_deref(), t.channels);
                if !channels.is_empty() {
                    format = format!("{format} {channels}");
                }
                let source: Vec<String> = std::iter::once(format)
                    .chain(t.bit_rate.map(crate::provenance::kbps))
                    .chain((t.sample_rate > 0).then(|| crate::provenance::khz(t.sample_rate)))
                    .collect();
                Some((
                    tid,
                    crate::provenance::Tags {
                        encoder: format!(
                            "avet {}, {}",
                            crate::VERSION,
                            crate::provenance::audio_encoder(codec)
                        ),
                        settings: settings.join(" / "),
                        quality: None,
                        source: format!("{} / {source_name}", source.join(", ")),
                    },
                ))
            })
            .collect()
    }

    pub fn summary_lines(&self) -> Vec<String> {
        if self.tracks.is_empty() {
            return vec!["none".to_string()];
        }
        self.tracks
            .iter()
            .map(|t| {
                let lang = t.language.as_deref().unwrap_or("und");
                let layout = t
                    .channel_layout
                    .as_deref()
                    .filter(|l| !l.is_empty())
                    .or_else(|| t.channels.map(layout_name))
                    .unwrap_or("?");
                let kind = if t.lossless { "lossless" } else { "lossy" };
                let action = match &t.action {
                    Action::Copy { preroll: 0, .. } => "copy".to_string(),
                    Action::Copy { preroll, .. } => {
                        format!("copy without {preroll} priming packet(s)")
                    }
                    Action::Pcm { codec } => {
                        format!("{codec}, no Matroska codec ID for {}", t.codec_name)
                    }
                    Action::Encode {
                        codec,
                        bitrate,
                        layout: target,
                        ..
                    } => {
                        let mut s = codec_display(codec).to_string();
                        if let Some(b) = bitrate {
                            s.push_str(&format!(" {b}"));
                        }
                        let mixed = if codec.contains("opus") {
                            target
                                .as_ref()
                                .map(|(name, _)| (*name).to_owned())
                                .filter(|name| name != layout)
                        } else {
                            let source =
                                source_channels(t.channel_layout.as_deref(), t.channels, &t.action);
                            Some(codec_channels(&source, &t.action)).filter(|c| !c.is_empty())
                        };
                        if let Some(name) = mixed {
                            s.push_str(&format!(" as {name}"));
                        }
                        s
                    }
                };
                format!(
                    "track {}: {lang} {} {layout} ({kind}) -> {action}",
                    t.audio_index, t.codec_name
                )
            })
            .collect()
    }
}

pub fn extract(
    source_file: &Path,
    tracks_path: &Path,
    plan: &AudioPlan,
    subtitles: &[(usize, Option<&'static str>)],
) -> Result<()> {
    let tracks = &plan.tracks;
    if tracks.is_empty() && subtitles.is_empty() {
        // The muxer only tests whether this file exists.
        let _ = std::fs::remove_file(tracks_path);
        return Ok(());
    }

    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(plan.probe)
        // ffmpeg's AC-3 decoder otherwise applies the dynamic range compression meant for the player.
        .args(["-drc_scale", "0"])
        .arg("-i")
        .arg(source_file);

    for t in tracks {
        cmd.args(["-map", &format!("0:a:{}", t.audio_index)]);
    }
    for (index, _) in subtitles {
        cmd.args(["-map", &format!("0:s:{index}")]);
    }
    let cuts = early_cue_filters(source_file, subtitles)?;
    for (out_idx, (index, codec)) in subtitles.iter().enumerate() {
        cmd.args([
            format!("-c:s:{out_idx}"),
            codec.unwrap_or("copy").to_string(),
        ]);
        if let Some(cut) = cuts.get(index) {
            cmd.args([format!("-bsf:s:{out_idx}"), cut.clone()]);
        }
    }

    for (out_idx, t) in tracks.iter().enumerate() {
        match &t.action {
            Action::Copy { preroll, .. } => {
                cmd.args([format!("-c:a:{out_idx}"), "copy".into()]);
                if *preroll > 0 {
                    cmd.args([
                        format!("-bsf:a:{out_idx}"),
                        format!("noise=drop=lt(n\\,{preroll})"),
                    ]);
                }
            }
            Action::Pcm { codec } => {
                cmd.args([format!("-c:a:{out_idx}"), (*codec).to_string()]);
            }
            Action::Encode { .. } => encode_args(&mut cmd, out_idx, t),
        }
        // ffmpeg's Matroska muxer writes the `name` of an MP4 track as a tag, not as the track name.
        if let (Action::Copy { .. } | Action::Pcm { .. }, Some(title)) = (&t.action, &t.title) {
            cmd.args([format!("-metadata:s:a:{out_idx}"), format!("title={title}")]);
        }
    }

    // Any hand-set disposition keeps ffmpeg, passthrough its muxer, from flagging a first track default.
    cmd.args([
        "-disposition:0",
        "-attached_pic",
        "-default_mode",
        "passthrough",
    ]);
    cmd.arg(tracks_path);

    // Written once the tracks are complete, so a second call or a resumed job with the same settings keeps them.
    let command = tracks_path.with_extension("command");
    let wanted = format!("{:?}", cmd.get_args().collect::<Vec<_>>());
    let noted = |tracks: std::fs::Metadata| format!("{} bytes by {wanted}", tracks.len());
    if std::fs::metadata(tracks_path)
        .is_ok_and(|m| std::fs::read_to_string(&command).is_ok_and(|had| had == noted(m)))
    {
        return Ok(());
    }
    let _ = std::fs::remove_file(&command);
    let _ = std::fs::remove_file(tracks_path);

    let out = crate::ext::output_with_timeout(
        &mut cmd,
        crate::ext::whole_file_timeout(source_file, 7200),
        "ffmpeg track extraction",
    )?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg track extraction",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }

    // ffmpeg exits with 0 when SIGTERM reaches it while it opens the source.
    if !tracks_path.exists() {
        return Err(anyhow::Error::new(crate::job::Transient)
            .context("ffmpeg track extraction was stopped before it wrote anything"));
    }
    let tracks = std::fs::File::open(tracks_path)
        .and_then(|f| f.sync_all().and_then(|()| f.metadata()))
        .with_context(|| format!("flush {}", tracks_path.display()))?;
    crate::resume::write_atomic(&command, noted(tracks).as_bytes())
}

/// mkvmerge drops a cue with a negative start.
fn early_cue_filters(
    source: &Path,
    subtitles: &[(usize, Option<&'static str>)],
) -> Result<HashMap<usize, String>> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
        #[serde(default)]
        format: Format,
    }
    #[derive(Deserialize)]
    struct Stream {
        codec_name: Option<String>,
        start_time: Option<String>,
    }
    #[derive(Deserialize, Default)]
    struct Format {
        #[serde(default)]
        format_name: String,
        start_time: Option<String>,
    }
    #[derive(Deserialize)]
    struct Packets {
        #[serde(default)]
        packets: Vec<Packet>,
    }
    #[derive(Deserialize)]
    struct Packet {
        pts_time: Option<String>,
        size: Option<String>,
    }
    #[derive(Deserialize)]
    struct Cues {
        #[serde(default)]
        frames: Vec<Cue>,
    }
    #[derive(Deserialize)]
    struct Cue {
        pts_time: Option<String>,
        #[serde(default)]
        num_rects: u64,
        end_display_time: Option<u64>,
    }

    if subtitles.is_empty() {
        return Ok(HashMap::new());
    }
    let probe = |spec: &str| -> Result<Probe> {
        crate::ext::ffprobe_json(
            &[
                "-v",
                "error",
                "-select_streams",
                spec,
                "-show_entries",
                "stream=codec_name,start_time:format=format_name,start_time",
                "-of",
                "json",
            ],
            source,
        )
        .context("probe the start of the subtitle tracks")
    };
    let secs = |s: Option<&String>| s.and_then(|v| v.parse::<f64>().ok());
    let tracks = probe("s")?;
    let Some(container) = secs(tracks.format.start_time.as_ref()) else {
        return Ok(HashMap::new());
    };
    let transport_stream = tracks.format.format_name == "mpegts";
    let video = probe("v:0")?;
    let picture = secs(video.streams.first().and_then(|s| s.start_time.as_ref()))
        .map_or(container, |v| v.max(container));
    let mut filters = HashMap::new();
    for &(index, _) in subtitles {
        let Some(stream) = tracks.streams.get(index) else {
            continue;
        };
        let codec = stream.codec_name.as_deref().unwrap_or_default();
        let text = crate::subtitle::is_text(codec);
        // ffprobe starts an MP4 track at 0 even where the edit list hides the start of its first cue.
        let starts_early = codec == "mov_text"
            || secs(stream.start_time.as_ref()).is_some_and(|start| start < picture);
        if (text && transport_stream) || !starts_early {
            continue;
        }
        if !text {
            let cues: Cues = first_cues(
                source,
                index,
                picture,
                &[
                    "-show_frames",
                    "-show_entries",
                    "subtitle=pts_time,end_display_time,num_rects",
                ],
            )?;
            let shown = cue_on_screen(
                picture,
                cues.frames.iter().filter_map(|c| {
                    let start = secs(c.pts_time.as_ref())?;
                    Some((
                        start,
                        c.num_rects,
                        c.end_display_time.unwrap_or(UNTIL_NEXT_CUE),
                    ))
                }),
            );
            filters.insert(
                index,
                cut_early_bitmaps(picture - container, shown.unwrap_or(picture) - container),
            );
            continue;
        }
        let packets: Packets = first_cues(
            source,
            index,
            picture,
            &["-show_entries", "packet=pts_time,size"],
        )?;
        // mov_text fills the time before a cue with an empty sample of two bytes.
        let least = if codec == "mov_text" { 3 } else { 0 };
        if packets.packets.iter().any(|p| {
            p.size
                .as_deref()
                .and_then(|s| s.parse::<u64>().ok())
                .is_some_and(|size| size >= least)
                && secs(p.pts_time.as_ref()).is_some_and(|t| t < picture)
        }) {
            filters.insert(index, cut_early_cues(picture - container));
        }
    }
    Ok(filters)
}

fn first_cues<T: serde::de::DeserializeOwned>(
    source: &Path,
    index: usize,
    picture: f64,
    entries: &[&str],
) -> Result<T> {
    crate::ext::ffprobe_json_with_timeout(
        &[
            &[
                "-v",
                "error",
                "-select_streams",
                &format!("s:{index}"),
                "-read_intervals",
                &format!("%{picture}"),
            ],
            entries,
            &["-of", "json"],
        ]
        .concat(),
        source,
        crate::ext::whole_file_timeout(source, 3600),
    )
    .context("probe the first subtitle cues")
}

fn cut_early_cues(picture: f64) -> String {
    let p = format!("{picture:.6}");
    format!(
        "noise=drop=lt(pts*tb\\,{p})*lte((pts+duration)*tb\\,{p}),{}",
        start_at_picture(&p)
    )
}

/// ffmpeg's end of a bitmap cue that stays until the next one replaces it.
const UNTIL_NEXT_CUE: u64 = u32::MAX as u64;

/// The start of the bitmap cue still on screen at `picture`, from each cue's start, rectangles and end in ms.
fn cue_on_screen(picture: f64, cues: impl IntoIterator<Item = (f64, u64, u64)>) -> Option<f64> {
    let (start, rects, end_ms) = cues
        .into_iter()
        .filter(|c| c.0 < picture)
        .max_by(|a, b| a.0.total_cmp(&b.0))?;
    let shown = end_ms == UNTIL_NEXT_CUE || start + end_ms as f64 / 1000.0 > picture;
    (rects > 0 && shown).then_some(start)
}

/// A bitmap cue replaces the one before it, so only `shown`, the one still on screen, moves to the picture.
fn cut_early_bitmaps(picture: f64, shown: f64) -> String {
    let p = format!("{picture:.6}");
    let before = format!("{:.6}", shown - 0.0005);
    format!("noise=drop=lt(pts*tb\\,{before}),{}", start_at_picture(&p))
}

fn start_at_picture(p: &str) -> String {
    format!(
        "setts=pts=if(lt(PTS*TB\\,{p})\\,{p}/TB\\,PTS):dts=if(lt(DTS*TB\\,{p})\\,{p}/TB\\,DTS):\
         duration=if(lt(PTS*TB\\,{p})*gt(DURATION\\,0)\\,PTS+DURATION-{p}/TB\\,DURATION)"
    )
}

fn encode_args(cmd: &mut Command, out_idx: usize, t: &PlannedTrack) {
    let Action::Encode {
        codec,
        bitrate,
        options,
        layout,
        ..
    } = &t.action
    else {
        return;
    };
    // libopusenc's default channel order swaps channels of 5.0 and 6.1.
    if let Some((name, _)) = layout
        && codec.contains("opus")
        && OPUS_LAYOUTS.iter().any(|(n, c)| n == name && c.len() > 2)
    {
        cmd.args([format!("-mapping_family:a:{out_idx}"), "1".into()]);
    }
    encoder_args(
        cmd,
        out_idx,
        &Encoder {
            codec,
            bitrate: bitrate.as_deref(),
            options,
            filter: layout.as_ref().map(|(_, f)| f.as_str()),
            bits: t.bits_per_raw_sample,
        },
    );
    let name = encoded_title(
        t.title.as_deref(),
        codec_display(&t.codec_name),
        codec_display(codec),
    );
    cmd.args([format!("-metadata:s:a:{out_idx}"), format!("title={name}")]);
}

fn encoded_title(title: Option<&str>, source: &str, marker: &str) -> String {
    match title.map(str::trim) {
        // Or re-encoding stacks markers: "Deutsch (Opus) (Opus)".
        Some(title) if !title.is_empty() => {
            let base = without_encodes(title, source, marker);
            if base.is_empty() || base.eq_ignore_ascii_case(marker) {
                marker.to_string()
            } else {
                format!("{base} ({marker})")
            }
        }
        _ => marker.to_string(),
    }
}

/// The title without the marker of this encode or of the one that made the source, such as "(FLAC)".
fn without_encodes(title: &str, source: &str, marker: &str) -> String {
    strip_codec_marker(&strip_codec_marker(title, marker), source)
}

fn codec_channels(channels: &str, action: &Action) -> String {
    match action {
        Action::Encode { written, .. } => {
            let written = crate::title::channels(written.layout.as_deref(), written.channels);
            if written == channels {
                String::new()
            } else {
                written
            }
        }
        _ => String::new(),
    }
}

fn source_channels(layout: Option<&str>, channels: Option<u32>, action: &Action) -> String {
    let layout = layout.or(match action {
        Action::Encode { written, .. } if written.channels == channels => written.layout.as_deref(),
        Action::Encode { .. } => channels.map(layout_name),
        _ => None,
    });
    crate::title::channels(layout, channels)
}

fn track_title(template: &str, track: &AudioTrack, action: &Action) -> String {
    let source = track.title.as_deref().map(str::trim).unwrap_or_default();
    let (codec, title) = match action {
        Action::Encode { codec, .. } => {
            let marker = codec_display(codec);
            let source_codec = codec_display(&track.codec_name);
            (marker, without_encodes(source, source_codec, marker))
        }
        _ => ("", source.to_string()),
    };
    let channels = source_channels(track.channel_layout.as_deref(), track.channels, action);
    let codec_channels = codec_channels(&channels, action);
    let flags = crate::title::flags(
        crate::title::Kind::Audio,
        track.disposition,
        track.title.as_deref(),
    );
    crate::title::expand(
        template,
        &[
            (
                "format",
                &crate::title::audio_format(&track.codec_name, track.profile.as_deref()),
            ),
            ("channels", &channels),
            ("codec", codec),
            ("codec_channels", &codec_channels),
            ("flags", &flags),
            ("title", &title),
        ],
    )
}

fn source_label(codec: &str, profile: Option<&str>) -> String {
    match codec {
        "dts" => profile.unwrap_or("DTS").to_string(),
        "truehd" => "TrueHD".into(),
        c if c.starts_with("pcm_") => "PCM".into(),
        c if codec_display(c) == c => c.to_uppercase(),
        c => codec_display(c).to_string(),
    }
}

/// Opens every encoder on the first second: a refused codec or option fails before the video encode.
pub fn check_encoders(source_file: &Path, plan: &AudioPlan) -> Result<()> {
    let tracks: Vec<&PlannedTrack> = plan
        .tracks
        .iter()
        .filter(|t| matches!(t.action, Action::Encode { .. }))
        .collect();
    if tracks.is_empty() {
        return Ok(());
    }
    let mut cmd = Command::new(external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-t", "1"])
        .args(plan.probe)
        .arg("-i")
        .arg(source_file);
    for t in &tracks {
        cmd.args(["-map", &format!("0:a:{}", t.audio_index)]);
    }
    for (out_idx, t) in tracks.iter().enumerate() {
        encode_args(&mut cmd, out_idx, t);
    }
    cmd.args(["-f", "null", "-"]);
    let out = crate::ext::output_with_timeout(
        &mut cmd,
        probe_secs(plan.probe, 300),
        "ffmpeg audio encoder check",
    )?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg audio encoder check",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        )
        .context("try the audio encoders on the first second"));
    }
    Ok(())
}

/// mkvmerge's BCP 47 tags and ISO 639-2 codes by kind and ffprobe index; ffmpeg keeps ISO 639-2 only, pt-BR becomes por.
#[derive(Default)]
pub struct Languages {
    /// As mkvmerge read it: `--language` refuses codes it does not know, such as `english`.
    video: Option<String>,
    audio: Vec<Option<String>>,
    subtitles: Vec<Option<String>>,
    legacy_audio: Vec<Option<String>>,
    legacy_subtitles: Vec<Option<String>>,
    title: Option<String>,
}

impl Languages {
    pub fn probe(source: &Path) -> Result<Self> {
        match Self::read(source) {
            Err(e) if crate::job::is_transient(&e) => Err(e),
            Err(e) => {
                tracing::warn!(
                    "could not read mkvmerge's language tags of {}: {e:#}",
                    source.display()
                );
                Ok(Self::default())
            }
            ok => ok,
        }
    }

    fn read(source: &Path) -> Result<Self> {
        #[derive(Deserialize)]
        struct Identify {
            #[serde(default)]
            container: Container,
            #[serde(default)]
            tracks: Vec<Track>,
        }
        #[derive(Deserialize, Default)]
        struct Container {
            #[serde(default, rename = "type")]
            kind: String,
            #[serde(default)]
            properties: ContainerProps,
        }
        #[derive(Deserialize, Default)]
        struct ContainerProps {
            title: Option<String>,
        }
        #[derive(Deserialize)]
        struct Track {
            #[serde(rename = "type")]
            kind: String,
            #[serde(default)]
            properties: Props,
        }
        #[derive(Deserialize, Default)]
        struct Props {
            number: Option<u64>,
            language: Option<String>,
            language_ietf: Option<String>,
        }
        #[derive(Deserialize)]
        struct Probe {
            #[serde(default)]
            streams: Vec<Stream>,
        }
        #[derive(Deserialize)]
        struct Stream {
            #[serde(default)]
            codec_type: String,
            id: Option<String>,
            #[serde(default)]
            tags: Tags,
        }
        #[derive(Deserialize, Default)]
        struct Tags {
            language: Option<String>,
        }

        let mut cmd = crate::ext::mkvmerge();
        cmd.args(["--identify", "--identification-format", "json"])
            .arg(source);
        let out = crate::ext::mkvmerge_output(&mut cmd, 300, "mkvmerge identify")?;
        let identify: Identify =
            serde_json::from_slice(&out.stdout).context("parse mkvmerge identify output")?;
        let probe: Probe = crate::ext::ffprobe_json(
            &[
                STREAMS_ONLY,
                &[
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type,id:stream_tags=language",
                    "-of",
                    "json",
                ],
            ]
            .concat(),
            source,
        )
        .context("probe the stream languages")?;

        let tags = |ffprobe_kind: &str, mkvmerge_kind: &str| {
            let ours: Vec<(Option<&str>, Option<&str>)> = probe
                .streams
                .iter()
                .filter(|s| s.codec_type == ffprobe_kind)
                .map(|s| (s.id.as_deref(), s.tags.language.as_deref()))
                .collect();
            let theirs: Vec<Twin> = identify
                .tracks
                .iter()
                .filter(|t| t.kind == mkvmerge_kind)
                .map(|t| Twin {
                    number: t.properties.number,
                    legacy: t.properties.language.as_deref(),
                    ietf: t.properties.language_ietf.as_deref(),
                })
                .collect();
            (matched_tags(&ours, &theirs), legacy_codes(&ours, &theirs))
        };
        let (audio, legacy_audio) = tags("audio", "audio");
        let (subtitles, legacy_subtitles) = tags("subtitle", "subtitles");
        Ok(Self {
            video: identify
                .tracks
                .iter()
                .find(|t| t.kind == "video")
                .and_then(|t| {
                    t.properties
                        .language_ietf
                        .clone()
                        .or_else(|| t.properties.language.clone())
                })
                .filter(|l| !l.is_empty() && l != "und"),
            audio,
            subtitles,
            legacy_audio,
            legacy_subtitles,
            title: identify
                .container
                .properties
                .title
                .or((identify.container.kind == "Matroska").then(String::new)),
        })
    }

    pub fn cached<'a>(read: &'a mut Option<Self>, source: &Path) -> Result<&'a Self> {
        let languages = match read.take() {
            Some(languages) => languages,
            None => Self::probe(source)?,
        };
        Ok(read.insert(languages))
    }

    pub fn legacy_audio(&self, audio_index: usize) -> Option<String> {
        self.legacy_audio.get(audio_index).cloned().flatten()
    }

    pub fn legacy_subtitle(&self, subtitle_index: usize) -> Option<String> {
        self.legacy_subtitles.get(subtitle_index).cloned().flatten()
    }

    pub fn video(&self) -> Option<&str> {
        self.video.as_deref()
    }

    /// The file's title, empty in a Matroska file without one: ffmpeg takes a global TITLE tag for it.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// One per track of tracks.mkv, in the order `extract` writes them.
    pub fn of_tracks(
        &self,
        plan: &AudioPlan,
        subtitles: &[(usize, Option<&'static str>)],
    ) -> Vec<Option<String>> {
        plan.tracks
            .iter()
            .map(|t| self.audio.get(t.audio_index).cloned().flatten())
            .chain(
                subtitles
                    .iter()
                    .map(|(i, _)| self.subtitles.get(*i).cloned().flatten()),
            )
            .collect()
    }
}

struct Twin<'a> {
    number: Option<u64>,
    legacy: Option<&'a str>,
    ietf: Option<&'a str>,
}

fn twins<'t, 'a>(
    ffprobe: &[(Option<&str>, Option<&str>)],
    mkvmerge: &'t [Twin<'a>],
) -> Vec<Option<&'t Twin<'a>>> {
    ffprobe
        .iter()
        .enumerate()
        .map(|(i, (id, _))| {
            crate::subtitle::same_track(mkvmerge, |t| t.number, i, *id, ffprobe.len())
                .first()
                .copied()
        })
        .collect()
}

fn whitelist_matched_none<'a>(
    kept: impl IntoIterator<Item = Option<&'a str>>,
    left_out: usize,
) -> bool {
    left_out > 0
        && kept.into_iter().all(|language| {
            let language = language.unwrap_or_default().trim();
            language.is_empty() || language.eq_ignore_ascii_case("und")
        })
}

/// Only what mkvmerge read for the same track, which `--language` cannot refuse.
fn matched_tags(
    ffprobe: &[(Option<&str>, Option<&str>)],
    mkvmerge: &[Twin],
) -> Vec<Option<String>> {
    ffprobe
        .iter()
        .zip(twins(ffprobe, mkvmerge))
        .map(|((_, ours), twin)| {
            let ours = (*ours)?;
            let twin = twin?;
            let legacy = twin.legacy?;
            twin.ietf
                .filter(|_| crate::config::language_matches(ours, legacy))
                .map(str::to_owned)
        })
        .collect()
}

fn legacy_codes(
    ffprobe: &[(Option<&str>, Option<&str>)],
    mkvmerge: &[Twin],
) -> Vec<Option<String>> {
    twins(ffprobe, mkvmerge)
        .into_iter()
        .map(|t| t.and_then(|t| t.legacy).map(str::to_owned))
        .collect()
}

/// ffmpeg keeps Matroska's two-letter `en` as written, which mkvmerge reads as `eng`.
pub fn language_selected(
    whitelist: &[String],
    tag: Option<&str>,
    legacy: impl FnOnce() -> Result<Option<String>>,
) -> Result<bool> {
    if crate::config::language_selected(whitelist, tag) {
        return Ok(true);
    }
    Ok(legacy()?.is_some_and(|code| {
        whitelist
            .iter()
            .any(|w| crate::config::language_matches(w, &code))
    }))
}

pub fn has_chapters(path: &Path) -> Result<bool> {
    #[derive(Deserialize)]
    struct Chapters {
        #[serde(default)]
        chapters: Vec<serde_json::Value>,
    }
    let probe: Chapters =
        crate::ext::ffprobe_json(&["-v", "error", "-show_chapters", "-of", "json"], path)
            .with_context(|| format!("probe the chapters of {}", path.display()))?;
    Ok(!probe.chapters.is_empty())
}

pub fn mux_final(
    video_path: &Path,
    video_args: &[String],
    timestamps: Option<&Path>,
    tracks_path: &Path,
    tracks_languages: &[Option<String>],
    source_file: &Path,
    video_language: Option<&str>,
    tracks_shift_ms: i64,
    source_shift_ms: i64,
    chapter_shift_ms: i64,
    sources: &Sources,
    output_path: &Path,
) -> Result<Option<Vec<bool>>> {
    let has_tracks = std::fs::metadata(tracks_path).is_ok_and(|m| m.len() > 0);
    let from_source = !sources.source_subtitles.is_empty();

    // video.ivf has none; in copy mode the source has its own and track 0 may be audio.
    let encoded = video_path.extension().is_some_and(|e| e == "ivf");
    let mut source_video = if encoded {
        probe_dispositions(source_file, "v:0", &sources.stem)?
    } else {
        Vec::new()
    };
    let first_audio = without_default_flags(source_file)?
        .then(|| {
            for video in &mut source_video {
                video.disposition.default = 1;
            }
            sources.extracted_audio.iter().min().copied()
        })
        .flatten();

    let mut cmd = crate::ext::mkvmerge();
    cmd.arg("-o").arg(output_path);

    // Otherwise the tracks mkvmerge takes from the source end up behind all of ffmpeg's.
    let order = if from_source {
        let videos: Vec<u64> = if encoded {
            vec![0]
        } else {
            crate::subtitle::identify(video_path, "video")?
                .into_iter()
                .map(|t| t.id)
                .collect()
        };
        let order = track_order(&videos, sources, if has_tracks { 2 } else { 1 });
        let list: Vec<String> = order
            .iter()
            .map(|(file, id)| format!("{file}:{id}"))
            .collect();
        cmd.arg("--track-order").arg(list.join(","));
        Some(
            order
                .iter()
                .map(|(file, _)| has_tracks && *file == 1)
                .collect(),
        )
    } else {
        None
    };

    if let Some(v) = source_video.first() {
        cmd.args(v.disposition.to_mkvmerge_flags(0));
    }
    if let Some(lang) = video_language.filter(|_| encoded) {
        cmd.args(["--language".to_string(), format!("0:{lang}")]);
    }
    // In copy mode the video comes from the source, whose attachments follow once more below.
    cmd.args([
        "--no-audio",
        "--no-subtitles",
        "--no-chapters",
        "--no-attachments",
        "--no-global-tags",
        "--no-track-tags",
    ]);
    if let Some(ts) = timestamps {
        let mut spec = std::ffi::OsString::from("0:");
        spec.push(ts);
        cmd.arg("--timestamps").arg(spec);
    }
    cmd.args(video_args);
    cmd.args(&sources.video_options);
    cmd.arg(video_path);

    if has_tracks {
        cmd.args([
            "--no-video",
            "--no-chapters",
            "--no-global-tags",
            "--no-track-tags",
        ]);
        let shift = extraction_shift_ms(source_file, tracks_path, sources)? + tracks_shift_ms;
        if let Some(tid) = sources
            .extracted_audio
            .iter()
            .position(|&index| Some(index) == first_audio)
        {
            cmd.args(["--default-track-flag".to_string(), format!("{tid}:yes")]);
        }
        for (tid, lang) in tracks_languages.iter().enumerate() {
            if let Some(lang) = lang {
                cmd.arg("--language").arg(format!("{tid}:{lang}"));
            }
            if shift != 0 {
                cmd.arg("--sync").arg(format!("{tid}:{shift}"));
            }
        }
        cmd.args(&sources.tracks_options);
        cmd.arg(tracks_path);
    }

    cmd.args(["--no-video", "--no-track-tags"]);
    cmd.args(sources.source_args());
    // mkvmerge flags a track default where the container has no such flag, as in MPEG-TS.
    let dispositions = if from_source {
        probe_dispositions(source_file, "s", &sources.stem)?
    } else {
        Vec::new()
    };
    for (index, id) in &sources.source_subtitles {
        if let Some(stream) = dispositions.get(*index) {
            cmd.args(stream.disposition.to_mkvmerge_flags(*id as usize));
        }
    }
    // A copied video keeps mkvmerge's timeline, and realign_copied_video moves these with it.
    if from_source && encoded && source_shift_ms != 0 {
        cmd.arg("--sync").arg(format!("-1:{source_shift_ms}"));
    }
    if chapter_shift_ms != 0 && has_chapters(source_file)? {
        cmd.arg("--chapter-sync").arg(chapter_shift_ms.to_string());
    }
    cmd.args(&sources.source_options);
    cmd.arg(source_file);

    if let Some(captions) = &sources.captions {
        cmd.args([
            "--language",
            "0:und",
            "--default-track-flag",
            "0:no",
            "--hearing-impaired-flag",
            "0:yes",
        ]);
        if captions.sync_ms != 0 {
            cmd.arg("--sync").arg(format!("0:{}", captions.sync_ms));
        }
        if let Some(name) = &captions.title {
            cmd.args(track_name(0, name));
        }
        cmd.arg(&captions.path);
    }

    let out = crate::ext::mkvmerge_output(
        &mut cmd,
        crate::ext::whole_file_timeout(source_file, 3600),
        "mkvmerge",
    )?;
    // Exit 1 also covers "track skipped: unsupported codec", which silently drops a track.
    if out.status.code() == Some(1) {
        let msg = String::from_utf8_lossy(&out.stdout);
        let warnings = mkvmerge_warnings(&msg);
        if !warnings.is_empty() {
            tracing::warn!("[{}] mkvmerge: {}", sources.stem, warnings.join(" | "));
        }
    }

    Ok(order)
}

/// mkvmerge ends its progress lines with a carriage return only.
fn mkvmerge_warnings(output: &str) -> Vec<String> {
    let mut kinds: Vec<(String, &str, usize)> = Vec::new();
    for line in output.split(['\n', '\r']) {
        let Some(at) = line.find("Warning") else {
            continue;
        };
        let warning = line[at..].trim_end();
        let mut kind = String::new();
        let mut rest = warning;
        while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
            let end = rest[start..]
                .find(|c: char| !c.is_ascii_digit())
                .map_or(rest.len(), |n| start + n);
            kind.push_str(&rest[..start]);
            if kind.ends_with("track ") {
                kind.push_str(&rest[start..end]);
            } else {
                kind.push('#');
            }
            rest = &rest[end..];
        }
        kind.push_str(rest);
        match kinds.iter_mut().find(|(k, _, _)| *k == kind) {
            Some((_, _, count)) => *count += 1,
            None => kinds.push((kind, warning, 1)),
        }
    }
    kinds
        .into_iter()
        .map(|(_, first, count)| match count {
            1 => first.to_owned(),
            _ => format!("{first} (and {} more like it)", count - 1),
        })
        .collect()
}

pub struct Sources {
    pub extracted_audio: Vec<usize>,
    pub extracted_subtitles: Vec<usize>,
    pub source_subtitles: Vec<(usize, u64)>,
    pub video_options: Vec<OsString>,
    pub tracks_options: Vec<OsString>,
    pub source_options: Vec<OsString>,
    pub captions: Option<crate::subtitle::Captions>,
    probe: &'static [&'static str],
    stem: String,
}

fn track_name(id: impl std::fmt::Display, name: &str) -> [OsString; 2] {
    ["--track-name".into(), format!("{id}:{name}").into()]
}

impl Sources {
    pub fn new(plan: &AudioPlan, subtitles: &crate::subtitle::SubtitlePlan) -> Self {
        let extracted = &plan.tracks;
        let mut tracks_options: Vec<OsString> = extracted
            .iter()
            .enumerate()
            .filter_map(|(tid, t)| t.named.as_deref().map(|name| track_name(tid, name)))
            .flatten()
            .collect();
        if plan.default_moves && !extracted.is_empty() {
            tracks_options.extend(["--default-track-flag".into(), "0:yes".into()]);
        }
        for (tid, t) in extracted.iter().enumerate() {
            if let Action::Copy {
                edit_ms: ms @ 1.., ..
            } = t.action
            {
                tracks_options.extend(["--sync".into(), format!("{tid}:-{ms}").into()]);
            }
        }
        let mut source_options: Vec<OsString> = Vec::new();
        for (n, (index, _)) in subtitles.extract.iter().enumerate() {
            if let Some(name) = subtitles.titles.get(index) {
                tracks_options.extend(track_name(extracted.len() + n, name));
            }
        }
        for (index, id) in &subtitles.from_source {
            if let Some(name) = subtitles.titles.get(index) {
                source_options.extend(track_name(id, name));
            }
        }
        Sources {
            extracted_audio: extracted.iter().map(|t| t.audio_index).collect(),
            extracted_subtitles: subtitles.extract.iter().map(|(i, _)| *i).collect(),
            source_subtitles: subtitles.from_source.clone(),
            video_options: Vec::new(),
            tracks_options,
            source_options,
            captions: None,
            probe: plan.probe,
            stem: plan.stem.clone(),
        }
    }

    pub fn add_tags(options: &mut Vec<OsString>, id: usize, path: &Path) {
        let mut spec = OsString::from(format!("{id}:"));
        spec.push(path);
        options.extend(["--tags".into(), spec]);
    }

    pub fn strip(&mut self, source: &Path, strip: &[Strip], keeps_ass: bool) -> Result<()> {
        let fonts = if keeps_ass && strip.contains(&Strip::Attachments) {
            font_attachments(source)?
        } else {
            Vec::new()
        };
        self.source_options.extend(strip_args(strip, &fonts));
        Ok(())
    }

    fn source_args(&self) -> Vec<String> {
        let ids = |tracks: &[(usize, u64)]| {
            tracks
                .iter()
                .map(|(_, id)| id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let pick = |tracks: &[(usize, u64)], flag: &str, none: &str| {
            if tracks.is_empty() {
                vec![none.to_string()]
            } else {
                vec![flag.to_string(), ids(tracks)]
            }
        };
        [
            vec!["--no-audio".to_string()],
            pick(
                &self.source_subtitles,
                "--subtitle-tracks",
                "--no-subtitles",
            ),
        ]
        .concat()
    }
}

fn strip_args(strip: &[Strip], fonts: &[u64]) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    if strip.contains(&Strip::Title) {
        args.extend(["--title".into(), "".into()]);
    }
    if strip.contains(&Strip::Tags) {
        args.push("--no-global-tags".into());
    }
    if strip.contains(&Strip::Attachments) {
        if fonts.is_empty() {
            args.push("--no-attachments".into());
        } else {
            let ids: Vec<String> = fonts.iter().map(u64::to_string).collect();
            args.extend(["--attachments".into(), ids.join(",").into()]);
        }
    }
    args
}

fn font_attachments(source: &Path) -> Result<Vec<u64>> {
    #[derive(Deserialize)]
    struct Identify {
        #[serde(default)]
        attachments: Vec<Attachment>,
    }
    #[derive(Deserialize)]
    struct Attachment {
        id: u64,
        #[serde(default)]
        content_type: String,
        #[serde(default)]
        file_name: String,
    }

    let mut cmd = crate::ext::mkvmerge();
    cmd.args(["--identify", "--identification-format", "json"])
        .arg(source);
    let out = crate::ext::mkvmerge_output(&mut cmd, 300, "mkvmerge identify")?;
    let identified: Identify = serde_json::from_slice(&out.stdout)
        .context("parse the attachments mkvmerge identify lists")?;
    Ok(identified
        .attachments
        .into_iter()
        .filter(|a| is_font(&a.content_type, &a.file_name))
        .map(|a| a.id)
        .collect())
}

/// mpv's `attachment_is_font`: one of these types, or a font file name under any type.
fn is_font(content_type: &str, file_name: &str) -> bool {
    const TYPES: &[&str] = &[
        "application/x-truetype-font",
        "application/vnd.ms-opentype",
        "application/x-font-otf",
        "application/x-font-ttf",
        "application/x-font",
        "application/font-sfnt",
        "font/collection",
        "font/otf",
        "font/sfnt",
        "font/ttf",
    ];
    let name = file_name.to_ascii_lowercase();
    TYPES.contains(&content_type)
        || [".ttf", ".ttc", ".otf", ".otc"]
            .iter()
            .any(|ext| name.len() > ext.len() && name.ends_with(ext))
}

/// mkvmerge's file and track IDs in the source's order: video, then audio, then subtitles.
fn track_order(videos: &[u64], sources: &Sources, source_file: u32) -> Vec<(u32, u64)> {
    let by_index = |extracted: &[usize], first_id: usize, from_source: &[(usize, u64)]| {
        let mut tracks: Vec<(usize, (u32, u64))> = extracted
            .iter()
            .enumerate()
            .map(|(n, &index)| (index, (1, (first_id + n) as u64)))
            .chain(
                from_source
                    .iter()
                    .map(|&(index, id)| (index, (source_file, id))),
            )
            .collect();
        tracks.sort_by_key(|(index, _)| *index);
        tracks.into_iter().map(|(_, track)| track)
    };
    videos
        .iter()
        .map(|&id| (0, id))
        .chain(by_index(&sources.extracted_audio, 0, &[]))
        .chain(by_index(
            &sources.extracted_subtitles,
            sources.extracted_audio.len(),
            &sources.source_subtitles,
        ))
        .collect()
}

/// These containers have no default flag, where mkvmerge and ffmpeg's `infer` mode mark the first track of a kind.
fn without_default_flags(source: &Path) -> Result<bool> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        format: Format,
    }
    #[derive(Deserialize, Default)]
    struct Format {
        #[serde(default)]
        format_name: String,
    }
    let probe: Probe = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-show_entries",
            "format=format_name",
            "-of",
            "json",
        ],
        source,
    )
    .context("probe the source's container")?;
    Ok(matches!(
        probe.format.format_name.as_str(),
        "mpegts" | "avi" | "flv"
    ))
}

/// ffprobe gives a track that starts after the 5 to 7 s it reads the start of the container.
fn first_packet(path: &Path, spec: &str, options: &[&str]) -> Result<Option<f64>> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
        #[serde(default)]
        packets: Vec<Packet>,
    }
    #[derive(Deserialize)]
    struct Stream {
        sample_rate: Option<String>,
        initial_padding: Option<u32>,
    }
    #[derive(Deserialize)]
    struct Packet {
        pts_time: Option<String>,
    }

    let probe: Probe = crate::ext::ffprobe_json_with_timeout(
        &[
            options,
            &[
                "-v",
                "error",
                "-select_streams",
                spec,
                "-read_intervals",
                "%+#1",
                "-show_entries",
                "stream=sample_rate,initial_padding:packet=pts_time",
                "-of",
                "json",
            ],
        ]
        .concat(),
        path,
        crate::ext::whole_file_timeout(path, probe_secs(options, 120)),
    )
    .context("probe the first packet of a track")?;
    let pts = probe
        .packets
        .first()
        .and_then(|p| p.pts_time.as_ref()?.parse::<f64>().ok());
    // ffmpeg takes the codec delay off the times of a Matroska track, mkvmerge leaves it in.
    let delay = probe.streams.first().and_then(|s| {
        let rate: f64 = s.sample_rate.as_ref()?.parse().ok()?;
        Some(f64::from(s.initial_padding?) / rate)
    });
    Ok(pts.map(|pts| pts + delay.unwrap_or(0.0)))
}

/// ffmpeg starts an MPEG-TS extraction at the first packet it keeps, the video at the container start.
fn extraction_shift_ms(source: &Path, tracks_path: &Path, sources: &Sources) -> Result<i64> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        format: Format,
    }
    #[derive(Deserialize, Default)]
    struct Format {
        #[serde(default)]
        format_name: String,
        start_time: Option<String>,
    }

    let spec = match (
        sources.extracted_audio.first(),
        sources.extracted_subtitles.first(),
    ) {
        (Some(i), _) => format!("a:{i}"),
        (None, Some(i)) => format!("s:{i}"),
        (None, None) => return Ok(0),
    };
    let probe: Probe = crate::ext::ffprobe_json_with_timeout(
        &[
            sources.probe,
            &[
                "-v",
                "error",
                "-show_entries",
                "format=format_name,start_time",
                "-of",
                "json",
            ],
        ]
        .concat(),
        source,
        probe_secs(sources.probe, 120),
    )
    .context("probe the start of the container")?;
    if probe.format.format_name != "mpegts" {
        return Ok(0);
    }
    let (Some(first), Some(container), Some(kept)) = (
        first_packet(source, &spec, sources.probe)?,
        probe.format.start_time.and_then(|s| s.parse::<f64>().ok()),
        first_packet(tracks_path, "0", &[])?,
    ) else {
        return Ok(0);
    };
    Ok(((first - container - kept) * 1000.0).round() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn an_early_cue_keeps_its_end_and_starts_at_the_first_picture() {
        let f = cut_early_cues(0.021333);
        assert!(
            f.starts_with(
                "noise=drop=lt(pts*tb\\,0.021333)*lte((pts+duration)*tb\\,0.021333),setts="
            ),
            "{f}"
        );
        assert!(
        f.contains(
            "duration=if(lt(PTS*TB\\,0.021333)*gt(DURATION\\,0)\\,PTS+DURATION-0.021333/TB\\,DURATION)"
        ),
        "{f}"
    );
    }

    #[test]
    fn only_the_bitmap_cue_on_screen_at_the_picture_moves_to_it() {
        let f = cut_early_bitmaps(0.01, -1.49);
        assert!(
            f.starts_with("noise=drop=lt(pts*tb\\,-1.490500),setts="),
            "{f}"
        );
        assert!(f.ends_with(&start_at_picture("0.010000")), "{f}");
    }

    #[test]
    fn a_bitmap_cue_counts_as_on_screen_until_a_later_one_or_its_end() {
        assert_eq!(cue_on_screen(5.0, [(3.0, 1, UNTIL_NEXT_CUE)]), Some(3.0));
        assert_eq!(
            cue_on_screen(5.0, [(1.0, 1, UNTIL_NEXT_CUE), (3.0, 1, UNTIL_NEXT_CUE)]),
            Some(3.0)
        );
        assert_eq!(
            cue_on_screen(5.0, [(3.0, 1, UNTIL_NEXT_CUE), (4.0, 0, UNTIL_NEXT_CUE)]),
            None
        );
        assert_eq!(cue_on_screen(5.0, [(3.0, 1, 30_000)]), Some(3.0));
        assert_eq!(cue_on_screen(5.0, [(3.0, 1, 2_000)]), None);
        assert_eq!(
            cue_on_screen(5.0, [(3.0, 1, UNTIL_NEXT_CUE), (6.0, 1, UNTIL_NEXT_CUE)]),
            Some(3.0)
        );
        assert_eq!(cue_on_screen(5.0, []), None);
    }

    #[test]
    fn a_whitelist_that_matches_only_untagged_audio_tracks_matches_none() {
        assert!(whitelist_matched_none([None], 2));
        assert!(whitelist_matched_none([Some("und"), Some("")], 1));
        assert!(whitelist_matched_none([], 3));
        assert!(!whitelist_matched_none([Some("ger"), None], 1));
        assert!(!whitelist_matched_none([None], 0));
    }

    #[test]
    fn an_opus_bitrate_libopus_would_refuse_is_lowered_to_its_limit() {
        assert_eq!(opus_bitrate("320k".into(), "mono", 0, "test"), "256k");
        assert_eq!(opus_bitrate("600k".into(), "stereo", 0, "test"), "512k");
        assert_eq!(opus_bitrate("320k".into(), "stereo", 0, "test"), "320k");
        assert_eq!(opus_bitrate("1M".into(), "5.1", 0, "test"), "1M");
    }

    #[test]
    fn tracks_mkvmerge_takes_from_the_source_keep_their_place() {
        let sources = Sources {
            extracted_audio: vec![0, 1],
            extracted_subtitles: vec![0, 2],
            source_subtitles: vec![(1, 7)],
            video_options: vec![],
            tracks_options: vec![],
            source_options: vec![],
            captions: None,
            probe: &[],
            stem: String::new(),
        };
        assert_eq!(
            track_order(&[0], &sources, 2),
            [(0, 0), (1, 0), (1, 1), (1, 2), (2, 7), (1, 3)]
        );

        let only_source = Sources {
            extracted_audio: vec![],
            extracted_subtitles: vec![],
            source_subtitles: vec![(0, 1)],
            video_options: vec![],
            tracks_options: vec![],
            source_options: vec![],
            captions: None,
            probe: &[],
            stem: String::new(),
        };
        assert_eq!(
            track_order(&[3, 4], &only_source, 1),
            [(0, 3), (0, 4), (1, 1)]
        );
    }

    #[test]
    fn a_bcp_47_tag_is_kept_only_where_both_tools_agree_on_the_track() {
        let twin = |number, legacy, ietf| Twin {
            number,
            legacy,
            ietf,
        };
        let by_place =
            |tracks: &[(Option<&'static str>, Option<&'static str>)]| -> Vec<Twin<'static>> {
                tracks
                    .iter()
                    .map(|(legacy, ietf)| twin(None, *legacy, *ietf))
                    .collect()
            };
        let untagged =
            |langs: &[Option<&'static str>]| langs.iter().map(|l| (None, *l)).collect::<Vec<_>>();
        let tags = |t: &[&str]| {
            t.iter()
                .map(|t| (!t.is_empty()).then(|| t.to_string()))
                .collect::<Vec<_>>()
        };

        let theirs = by_place(&[
            (Some("por"), Some("pt-BR")),
            (Some("por"), Some("pt-PT")),
            (Some("eng"), Some("en")),
        ]);
        assert_eq!(
            matched_tags(&untagged(&[Some("por"), Some("por"), Some("eng")]), &theirs),
            tags(&["pt-BR", "pt-PT", "en"])
        );
        assert_eq!(
            matched_tags(&untagged(&[Some("ger"), Some("por"), Some("eng")]), &theirs),
            tags(&["", "pt-PT", "en"])
        );
        assert_eq!(
            matched_tags(&untagged(&[None, Some("por"), Some("eng")]), &theirs)[0],
            None
        );
        assert_eq!(
            matched_tags(&untagged(&[Some("por"), Some("por")]), &theirs),
            [None, None]
        );

        // Cantonese under the legacy code for all of Chinese, and MP4's `zho` for Matroska's `chi`.
        assert_eq!(
            matched_tags(
                &untagged(&[Some("chi")]),
                &by_place(&[(Some("chi"), Some("yue"))])
            ),
            tags(&["yue"])
        );
        assert_eq!(
            matched_tags(
                &untagged(&[Some("zho")]),
                &by_place(&[(Some("chi"), Some("zh-Hant"))])
            ),
            tags(&["zh-Hant"])
        );
    }

    #[test]
    fn a_track_ffprobe_reads_as_en_is_selected_by_what_mkvmerge_read() {
        let eng = vec!["eng".to_string()];
        let read = |code: Option<&str>| {
            let code = code.map(str::to_owned);
            move || Ok(code)
        };
        assert!(language_selected(&eng, Some("en"), read(Some("eng"))).unwrap());
        assert!(!language_selected(&eng, Some("en"), read(None)).unwrap());
        assert!(!language_selected(&eng, Some("de"), read(Some("ger"))).unwrap());
        assert!(language_selected(&["deu".to_string()], Some("de"), read(Some("ger"))).unwrap());
        assert!(
            language_selected(&eng, Some("eng"), || -> Result<Option<String>> {
                panic!("mkvmerge run for a tag ffprobe matched")
            })
            .unwrap()
        );
        assert!(
            language_selected(&eng, None, || -> Result<Option<String>> {
                panic!("mkvmerge run for an untagged track")
            })
            .unwrap()
        );
    }

    #[test]
    fn the_legacy_code_mkvmerge_read_belongs_to_the_same_track() {
        let twin = |number, legacy| Twin {
            number,
            legacy,
            ietf: None,
        };
        let codes = |t: &[&str]| {
            t.iter()
                .map(|t| (!t.is_empty()).then(|| t.to_string()))
                .collect::<Vec<_>>()
        };

        let mkv = [twin(None, Some("eng")), twin(None, Some("ger"))];
        assert_eq!(
            legacy_codes(&[(None, Some("en")), (None, Some("de"))], &mkv),
            codes(&["eng", "ger"])
        );
        assert_eq!(legacy_codes(&[(None, Some("en"))], &mkv), codes(&[""]));

        let ts = [twin(Some(0x101), Some("ger")), twin(Some(0x102), None)];
        assert_eq!(
            legacy_codes(
                &[
                    (Some("0x102"), Some("en")),
                    (Some("0x101"), Some("de")),
                    (Some("0x103"), Some("fr"))
                ],
                &ts
            ),
            codes(&["", "ger", ""])
        );
    }

    #[test]
    fn every_disposition_becomes_its_mkvmerge_flag() {
        let flags = |d: FfprobeDisposition| d.to_mkvmerge_flags(3);
        assert_eq!(
            flags(FfprobeDisposition::default()),
            ["--default-track-flag", "3:no"]
        );
        assert_eq!(
            flags(FfprobeDisposition {
                default: 1,
                forced: 1,
                hearing_impaired: 1,
                visual_impaired: 1,
                original: 1,
                comment: 1
            }),
            [
                "--default-track-flag",
                "3:yes",
                "--forced-display-flag",
                "3:yes",
                "--hearing-impaired-flag",
                "3:yes",
                "--visual-impaired-flag",
                "3:yes",
                "--original-flag",
                "3:yes",
                "--commentary-flag",
                "3:yes",
            ],
        );
        assert_eq!(
            flags(FfprobeDisposition {
                visual_impaired: 1,
                ..Default::default()
            }),
            [
                "--default-track-flag",
                "3:no",
                "--visual-impaired-flag",
                "3:yes"
            ]
        );
    }

    fn sample_set() -> HashSet<String> {
        ["truehd", "flac", "alac", "dts", "wavpack"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn lossless_by_codec_name() {
        let set = sample_set();
        assert!(is_lossless("truehd", None, &set));
        assert!(is_lossless("flac", None, &set));
        assert!(is_lossless("pcm_s24le", None, &set));
        assert!(!is_lossless("eac3", None, &set));
        assert!(!is_lossless("aac", None, &set));
    }

    #[test]
    fn dts_lossless_only_for_master_audio() {
        let set = sample_set();
        assert!(is_lossless("dts", Some("DTS-HD MA"), &set));
        assert!(!is_lossless("dts", Some("DTS-HD HRA"), &set));
        assert!(!is_lossless("dts", Some("DTS"), &set));
        assert!(!is_lossless("dts", None, &set));
    }

    #[test]
    fn parse_codecs_picks_audio_lossless_and_decodable() {
        let sample = "\
 D..... = Decoding supported
 ..A... = Audio codec
 DEA..S flac    FLAC (Free Lossless Audio Codec)
 DEA.L. aac     AAC (Advanced Audio Coding)
 DEAI.S truehd  TrueHD
 DEV..S ffv1    FFV1 (video, lossless)
 D.A.LS dts     DCA (DTS Coherent Acoustics)
 ..A.L. ac4     AC-4
";
        let codecs = parse_audio_codecs(sample);
        let set = &codecs.lossless;
        assert!(set.contains("flac"));
        assert!(set.contains("truehd"));
        assert!(set.contains("dts"));
        assert!(!set.contains("aac"));
        assert!(!set.contains("ffv1"));

        let decodable = &codecs.decodable;
        assert!(decodable.contains("aac") && decodable.contains("dts"));
        assert!(
            !decodable.contains("ac4") && !decodable.contains("ffv1") && !decodable.contains("=")
        );
    }

    #[test]
    fn a_codec_rule_keyed_by_codec_or_format_is_known_and_a_typo_is_not() {
        let decodable: HashSet<String> = ["eac3", "dts", "pcm_s16le", "tta"]
            .into_iter()
            .map(String::from)
            .collect();
        let keys: Vec<String> = [
            "eac3",
            "Dolby Digital Plus Atmos",
            "DTS:X",
            "PCM",
            "TTA",
            "ac-3",
            "Dolby Digital Plus atmos",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(
            unknown_codec_rules(&keys, &decodable),
            ["ac-3", "Dolby Digital Plus atmos"]
        );
    }

    #[test]
    fn the_encoder_list_holds_audio_encoders_and_no_legend_rows() {
        let stdout = concat!(
            "Encoders:\n",
            " V..... = Video\n",
            " A..... = Audio\n",
            " ------\n",
            " V....D libx264              libx264 H.264\n",
            " A....D libopus              libopus Opus (codec opus)\n",
            " A....D flac                 FLAC (Free Lossless Audio Codec)\n",
        );
        let set = parse_audio_encoders(stdout);
        assert!(set.contains("libopus") && set.contains("flac"));
        assert!(!set.contains("libx264"));
        assert!(!set.contains("=") && !set.contains("libopu"));
    }

    #[test]
    fn every_source_channel_gets_a_place_in_the_opus_layout() {
        let target = |layout: &str, channels: u32| opus_layout(Some(layout), Some(channels));
        assert_eq!(
            target("stereo", 2),
            ("stereo", "aformat=channel_layouts=stereo".to_string())
        );
        assert_eq!(
            target("5.1(side)", 6).1,
            "channelmap=map=FL-FL|FR-FR|FC-FC|LFE-LFE|SL-BL|SR-BR,aformat=channel_layouts=5.1"
        );
        assert_eq!(target("5.0", 5).0, "5.0");
        assert_eq!(target("6.1", 7).0, "6.1");
        assert_eq!(target("7.1", 8).0, "7.1");
        assert_eq!(
            target("2.1", 3),
            ("5.1", "aformat=channel_layouts=5.1".to_string())
        );
        assert_eq!(target("4.0", 4).0, "6.1");
        assert_eq!(
            target("quad(side)", 4).1,
            "channelmap=map=FL-FL|FR-FR|SL-BL|SR-BR,aformat=channel_layouts=quad"
        );
        assert_eq!(
            target("hexagonal", 6).1,
            "channelmap=map=FL-FL|FR-FR|FC-FC|BL-SL|BR-SR|BC-BC,aformat=channel_layouts=6.1"
        );
        assert_eq!(target("6.1(back)", 7).0, "6.1");
        assert_eq!(
            target("4 channels (FL+FR+LFE+BC)", 4),
            ("6.1", "aformat=channel_layouts=6.1".to_string())
        );
        assert_eq!(target("2 channels (FC+LFE)", 2).0, "5.1");
        assert_eq!(
            target("5 channels (FL+FR+LFE+SL+SR)", 5).1,
            "channelmap=map=FL-FL|FR-FR|LFE-LFE|SL-BL|SR-BR,aformat=channel_layouts=5.1"
        );
        assert_eq!(
            target("downmix", 2).1,
            "channelmap=map=DL-FL|DR-FR,aformat=channel_layouts=stereo"
        );
        assert_eq!(
            target("binaural", 2).1,
            "channelmap=map=BIL-FL|BIR-FR,aformat=channel_layouts=stereo"
        );
    }

    #[test]
    fn a_layout_without_a_place_for_every_channel_keeps_the_channel_count() {
        assert_eq!(
            opus_layout(Some("7.1(wide)"), Some(8)),
            ("7.1", "aformat=channel_layouts=7.1".to_string())
        );
        assert_eq!(opus_layout(Some("octagonal"), Some(8)).0, "7.1");
        assert_eq!(opus_layout(Some("6.0(front)"), Some(6)).0, "5.1");
        assert_eq!(opus_layout(Some("6 channels"), Some(6)).0, "5.1");
        assert_eq!(opus_layout(None, Some(1)).0, "mono");
    }

    #[test]
    fn channels_swresample_would_drop_are_mixed_into_their_place_first() {
        assert_eq!(
            opus_layout(Some("8 channels (FL+FR+FC+LFE+SL+SR+WL+WR)"), Some(8)).1,
            "aformat=sample_fmts=fltp,pan=FL+FR+FC+LFE+SL+SR|FL=FL+0.7071*WL|FR=FR+0.7071*WR\
             |FC=FC|LFE=LFE|SL=SL|SR=SR,alimiter=limit=0.89:attack=1:level=false:latency=true,aformat=channel_layouts=7.1"
        );
        assert_eq!(
            opus_layout(Some("8 channels (FL+FR+FC+LFE+BL+BR+SDL+SDR)"), Some(8)).1,
            "aformat=sample_fmts=fltp,pan=FL+FR+FC+LFE+BL+BR|FL=FL|FR=FR|FC=FC|LFE=LFE\
             |BL=BL+0.7071*SDL|BR=BR+0.7071*SDR,alimiter=limit=0.89:attack=1:level=false:latency=true,aformat=channel_layouts=7.1"
        );
    }

    #[test]
    fn channels_swresample_places_in_a_downmix_itself_are_left_to_it() {
        for (layout, channels) in [
            ("cube", 8),
            ("7.1(wide)", 8),
            ("8 channels (FL+FR+FC+LFE+BC+SL+SR+TBC)", 8),
            ("8 channels (FL+FR+FC+LFE+SL+SR+TSL+TSR)", 8),
            ("7 channels (FL+FR+FC+LFE+SL+SR+TC)", 7),
            ("7 channels (FL+FR+FC+LFE+SL+SR+TFC)", 7),
            ("8 channels (FL+FR+LFE+BL+BR+SL+SR+LFE2)", 8),
            ("7 channels (FL+FR+FC+LFE+SL+SR+BFC)", 7),
            ("8 channels (FL+FR+FC+LFE+SL+SR+BFL+BFR)", 8),
        ] {
            let (name, filter) = opus_layout(Some(layout), Some(channels));
            assert_eq!(
                filter,
                format!("aformat=channel_layouts={name}"),
                "{layout}"
            );
        }
    }

    #[test]
    fn the_pre_skip_is_read_from_the_dump_of_an_opus_header() {
        let dump = "\n00000000: 4f70 7573 4865 6164 0102 3801 80bb 0000  OpusHead..8.....\n00000010: 0000 00                                  ...\n";
        assert_eq!(opus_pre_skip(dump), Some(312));
        assert_eq!(opus_pre_skip("\n00000000: 0142 c01e  .B..\n"), None);
    }

    #[test]
    fn only_packets_mostly_inside_the_skipped_samples_are_dropped() {
        let aac = |n: usize| std::iter::repeat_n(Some(1024.0), n);
        assert_eq!(whole_packets_within(1024.0, aac(10)), 1);
        assert_eq!(whole_packets_within(19136.0, aac(40)), 19);
        assert_eq!(whole_packets_within(18900.0, aac(40)), 18);
        assert_eq!(whole_packets_within(300.0, aac(40)), 0);
        assert_eq!(
            whole_packets_within(5000.0, [Some(1024.0), None, Some(1024.0)].into_iter()),
            1
        );
    }

    #[test]
    fn samples_without_a_matroska_codec_id_keep_their_depth() {
        let track = |fmt: &str, bits: u32| AudioTrack {
            audio_index: 0,
            codec_name: "pcm_bluray".into(),
            profile: None,
            channels: Some(2),
            channel_layout: None,
            sample_rate: 48000,
            bits_per_raw_sample: bits,
            sample_fmt: fmt.into(),
            initial_padding: 0,
            language: None,
            title: None,
            bit_rate: None,
            disposition: crate::title::Disposition::default(),
            default: false,
        };
        assert_eq!(pcm_codec(&track("s16", 16)), "pcm_s16le");
        assert_eq!(pcm_codec(&track("s16", 0)), "pcm_s16le");
        assert_eq!(pcm_codec(&track("s32", 20)), "pcm_s24le");
        assert_eq!(pcm_codec(&track("s32", 24)), "pcm_s24le");
        assert_eq!(pcm_codec(&track("s32", 0)), "pcm_s32le");
        assert_eq!(pcm_codec(&track("fltp", 0)), "pcm_f32le");
    }

    #[test]
    fn the_plan_names_each_track_by_its_source_index_its_layout_and_a_differing_layout_written() {
        let track = |audio_index, layout: Option<&str>, channels, action| PlannedTrack {
            audio_index,
            codec_name: "flac".into(),
            profile: None,
            channels: Some(channels),
            channel_layout: layout.map(str::to_owned),
            sample_rate: 48000,
            bits_per_raw_sample: 16,
            bit_rate: None,
            language: Some("eng".into()),
            title: None,
            named: None,
            lossless: true,
            default: false,
            action,
        };
        let encode = |codec: &str, bitrate: Option<&str>, name| Action::Encode {
            codec: codec.into(),
            bitrate: bitrate.map(str::to_owned),
            options: vec![],
            layout: Some((name, String::new())),
            written: written(name),
        };
        let plan = AudioPlan {
            default_moves: false,
            tracks: vec![
                track(3, Some("2.1"), 3, encode("libopus", Some("320k"), "5.1")),
                track(
                    4,
                    Some("7.1(wide)"),
                    8,
                    encode("libopus", Some("512k"), "7.1"),
                ),
                track(
                    5,
                    Some("stereo"),
                    2,
                    encode("libopus", Some("192k"), "stereo"),
                ),
                track(6, Some("5.1(side)"), 6, encode("flac", None, "5.1")),
                track(
                    7,
                    None,
                    6,
                    Action::Copy {
                        preroll: 0,
                        edit_ms: 0,
                    },
                ),
                track(8, Some("7.1"), 8, eac3_to("5.1(side)", 6)),
                track(9, Some("5.1(side)"), 6, eac3_to("5.1(side)", 6)),
                track(
                    10,
                    None,
                    6,
                    Action::Encode {
                        codec: "flac".into(),
                        bitrate: None,
                        options: vec![],
                        layout: None,
                        written: Written {
                            layout: Some("5.1".into()),
                            channels: Some(6),
                        },
                    },
                ),
            ],
            probe: &[],
            stem: "test".into(),
        };
        assert_eq!(
            plan.summary_lines(),
            [
                "track 3: eng flac 2.1 (lossless) -> Opus 320k as 5.1",
                "track 4: eng flac 7.1(wide) (lossless) -> Opus 512k as 7.1",
                "track 5: eng flac stereo (lossless) -> Opus 192k",
                "track 6: eng flac 5.1(side) (lossless) -> FLAC",
                "track 7: eng flac 5.1 (lossless) -> copy",
                "track 8: eng flac 7.1 (lossless) -> E-AC-3 640k as 5.1",
                "track 9: eng flac 5.1(side) (lossless) -> E-AC-3 640k",
                "track 10: eng flac 5.1 (lossless) -> FLAC",
            ]
        );
    }

    #[test]
    fn only_a_probe_that_would_clear_on_its_own_stops_the_job() {
        let transient =
            || Err::<(), _>(anyhow::anyhow!("ffprobe was killed").context(crate::job::Transient));
        assert!(lenient(transient(), "test", "keeping mkvmerge's track flags").is_err());
        assert!(
            lenient(
                Err::<(), _>(anyhow::anyhow!("ffprobe exited with 1")),
                "test",
                "keeping mkvmerge's track flags"
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(lenient(Ok(3), "test", "unused").unwrap(), Some(3));
    }

    #[test]
    fn codec_marker_is_not_stacked_on_reencode() {
        assert_eq!(
            strip_codec_marker("Deutsch DD 5.1 (Opus)", "Opus"),
            "Deutsch DD 5.1"
        );
        assert_eq!(
            strip_codec_marker("Deutsch DD 5.1", "Opus"),
            "Deutsch DD 5.1"
        );
        assert_eq!(
            strip_codec_marker("Kommentar (Regie)", "Opus"),
            "Kommentar (Regie)"
        );
        assert_eq!(strip_codec_marker("(Opus)", "Opus"), "");
    }

    #[test]
    fn a_codec_marker_among_other_words_in_parentheses_is_taken_out_alone() {
        assert_eq!(
            strip_codec_marker("Deutsch DD 5.1 (Opus, Commentary)", "Opus"),
            "Deutsch DD 5.1 (Commentary)"
        );
        assert_eq!(
            strip_codec_marker("Deutsch DD 5.1 (Commentary, Opus)", "Opus"),
            "Deutsch DD 5.1 (Commentary)"
        );
        assert_eq!(
            strip_codec_marker("(Opus, Commentary)", "Opus"),
            "(Commentary)"
        );
        assert_eq!(
            strip_codec_marker("Deutsch (Opus Mix, Commentary)", "Opus"),
            "Deutsch (Opus Mix, Commentary)"
        );
        assert_eq!(
            strip_codec_marker("Dolby TrueHD 7.1 (E-AC-3 5.1, Commentary)", "E-AC-3"),
            "Dolby TrueHD 7.1 (Commentary)"
        );
        assert_eq!(
            strip_codec_marker("PCM 7.1.4 (Vorbis 12 channels)", "Vorbis"),
            "PCM 7.1.4"
        );
        assert_eq!(
            strip_codec_marker("Dolby Digital (AC3 5.1)", "AC3"),
            "Dolby Digital (AC3 5.1)",
            "a release title names the layout it has"
        );
        assert_eq!(
            strip_codec_marker("Dolby Digital 5.1 (AC3 5.1)", "AC3"),
            "Dolby Digital 5.1 (AC3 5.1)"
        );
        assert_eq!(
            strip_codec_marker("Deutsch (Opus 5.1 Mix)", "Opus"),
            "Deutsch (Opus 5.1 Mix)"
        );
        assert_eq!(
            encoded_title(Some("Deutsch (Opus, Commentary)"), "ac3", "Opus"),
            "Deutsch (Commentary) (Opus)"
        );
    }

    #[test]
    fn a_title_that_is_only_the_codec_name_is_not_doubled() {
        assert_eq!(encoded_title(Some("AAC"), "ac3", "AAC"), "AAC");
        assert_eq!(encoded_title(Some("aac"), "ac3", "AAC"), "AAC");
        assert_eq!(
            encoded_title(Some("English"), "ac3", "AAC"),
            "English (AAC)"
        );
        assert_eq!(encoded_title(Some("AC3"), "ac3", "Opus"), "AC3 (Opus)");
        assert_eq!(encoded_title(None, "ac3", "Opus"), "Opus");
    }

    fn source_track(codec: &str, layout: &str, title: Option<&str>) -> AudioTrack {
        AudioTrack {
            audio_index: 0,
            codec_name: codec.into(),
            profile: None,
            channels: Some(6),
            channel_layout: Some(layout.into()),
            sample_rate: 48000,
            bits_per_raw_sample: 0,
            sample_fmt: "fltp".into(),
            initial_padding: 0,
            language: Some("eng".into()),
            title: title.map(str::to_owned),
            bit_rate: Some(448_000),
            disposition: crate::title::Disposition::default(),
            default: false,
        }
    }

    #[test]
    fn opus_mixes_only_a_layout_wider_than_the_limit_and_folds_what_the_mix_would_drop() {
        let target = |layout, channels, max| opus_target(Some(layout), Some(channels), max);
        let (stereo, surround) = (Some(MaxChannels::Stereo), Some(MaxChannels::Surround51));
        assert_eq!(target("7.1", 8, stereo), ("stereo", downmix("stereo")));
        assert_eq!(target("7.1", 8, surround), ("5.1", downmix("5.1")));
        // Opus takes 6.0 as 6.1, one channel over the limit.
        assert_eq!(target("6.0", 6, surround), ("5.1", downmix("5.1")));
        for (layout, channels) in [("5.1(side)", 6), ("stereo", 2)] {
            assert_eq!(
                target(layout, channels, surround),
                opus_layout(Some(layout), Some(channels))
            );
        }
        assert_eq!(target("7.1", 8, None), opus_layout(Some("7.1"), Some(8)));
        assert_eq!(
            target("7.1", 8, Some(MaxChannels::Surround71)),
            opus_layout(Some("7.1"), Some(8))
        );
        let (name, filter) = target("FL+FR+FC+LFE+BL+BR+SDL+SDR", 8, stereo);
        assert_eq!(name, "stereo");
        assert!(
            filter.contains("0.7071*SDL") && filter.ends_with(&downmix("stereo")),
            "{filter}"
        );
    }

    #[test]
    fn left_out_kinds_go_by_flag_and_title_but_never_take_the_last_track() {
        let kept = |tracks: Vec<AudioTrack>, kinds: &[AudioKind]| -> Vec<usize> {
            without_kinds(tracks, kinds, "film")
                .iter()
                .map(|t| t.audio_index)
                .collect()
        };
        let track = |audio_index, title: &str| AudioTrack {
            audio_index,
            ..source_track("ac3", "stereo", Some(title))
        };
        let flagged = |audio_index| AudioTrack {
            disposition: crate::title::Disposition {
                comment: true,
                ..Default::default()
            },
            ..track(audio_index, "Track")
        };
        let all = || {
            vec![
                track(0, "English 5.1"),
                track(1, "Commentary with the director"),
                track(2, "Audio Description"),
                flagged(3),
            ]
        };
        let (commentary, described) = (AudioKind::Commentary, AudioKind::AudioDescription);
        assert_eq!(kept(all(), &[]), [0, 1, 2, 3]);
        assert_eq!(kept(all(), &[commentary]), [0, 2]);
        assert_eq!(kept(all(), &[described]), [0, 1, 3]);
        assert_eq!(kept(all(), &[commentary, described]), [0]);
        assert_eq!(kept(vec![flagged(0), flagged(1)], &[commentary]), [0, 1]);
    }

    #[test]
    fn a_track_ffprobe_has_not_decoded_yet_is_probed_deeper() {
        let decodable = HashSet::from(["dts", "eac3", "pcm_s16le"].map(str::to_string));
        let track = |codec: &str, sample_fmt: &str, layout: Option<&str>| AudioTrack {
            sample_fmt: sample_fmt.into(),
            channel_layout: layout.map(str::to_string),
            ..source_track(codec, "", None)
        };
        let late = |t: &AudioTrack| starts_late(t, &decodable);
        assert!(!late(&track("dts", "s32p", Some("5.1"))));
        assert!(late(&track("dts", "", None)));
        assert!(late(&track("eac3", "fltp", None)));
        assert!(!late(&track("pcm_s16le", "s16", None)));
        assert!(!late(&track("ac4", "", None)));
        let stereo = AudioTrack {
            channels: Some(2),
            ..track("eac3", "fltp", None)
        };
        assert!(!late(&stereo));
        let never_seen = AudioTrack {
            sample_rate: 0,
            ..track("ac4", "", None)
        };
        assert!(late(&never_seen));
    }

    fn written(layout: &str) -> Written {
        Written {
            layout: Some(layout.into()),
            channels: OPUS_LAYOUTS
                .iter()
                .find(|(n, _)| *n == layout)
                .map(|(_, c)| c.len() as u32),
        }
    }

    fn opus_to(layout: &'static str) -> Action {
        Action::Encode {
            codec: "libopus".into(),
            bitrate: Some("320k".into()),
            options: vec![("compression_level".into(), "10".into())],
            layout: Some((layout, String::new())),
            written: written(layout),
        }
    }

    fn eac3_to(layout: &str, channels: u32) -> Action {
        Action::Encode {
            codec: "eac3".into(),
            bitrate: Some("640k".into()),
            options: vec![],
            layout: None,
            written: Written {
                layout: Some(layout.into()),
                channels: Some(channels),
            },
        }
    }

    #[test]
    fn a_title_template_names_copied_and_encoded_tracks_alike() {
        let template = crate::title::DEFAULT_AUDIO;
        let eac3 = source_track("eac3", "5.1(side)", Some("English"));
        let copy = Action::Copy {
            preroll: 0,
            edit_ms: 0,
        };
        assert_eq!(
            track_title(template, &eac3, &copy),
            "Dolby Digital Plus 5.1"
        );
        assert_eq!(
            track_title(template, &eac3, &opus_to("5.1")),
            "Dolby Digital Plus 5.1 (Opus)"
        );
        let narrow = source_track("truehd", "2.1", None);
        assert_eq!(
            track_title(template, &narrow, &opus_to("5.1")),
            "Dolby TrueHD 2.1 (Opus 5.1)",
            "the source layout, and the one written where it differs"
        );
        let mut unlaid = source_track("pcm_s16le", "", None);
        unlaid.channel_layout = None;
        assert_eq!(
            track_title(template, &unlaid, &opus_to("5.1")),
            "PCM 5.1 (Opus)",
            "Matroska PCM has no layout, and the encoder takes 5.1 for its 6 channels"
        );
        assert_eq!(
            track_title(template, &unlaid, &eac3_to("5.1(side)", 6)),
            "PCM 5.1 (E-AC-3)"
        );
        let wide = source_track("truehd", "7.1", None);
        assert_eq!(
            track_title(template, &wide, &eac3_to("5.1(side)", 6)),
            "Dolby TrueHD 7.1 (E-AC-3 5.1)"
        );
        assert_eq!(
            track_title(template, &eac3, &eac3_to("5.1(side)", 6)),
            "Dolby Digital Plus 5.1 (E-AC-3)"
        );
        let marked = source_track("eac3", "5.1", Some(" English (Opus) "));
        assert_eq!(
            track_title("{title} ({codec})", &marked, &opus_to("5.1")),
            "English (Opus)"
        );
        assert_eq!(
            track_title("{title} ({codec})", &marked, &copy),
            "English (Opus)"
        );
        assert_eq!(track_title("{codec}", &eac3, &copy), "");
    }

    #[test]
    fn only_the_tracks_avet_encodes_get_provenance_tags() {
        let planned = |audio_index, action| PlannedTrack {
            audio_index,
            codec_name: "eac3".into(),
            profile: None,
            channels: Some(6),
            channel_layout: Some("5.1(side)".into()),
            sample_rate: 48000,
            bits_per_raw_sample: 0,
            bit_rate: Some(448_000),
            language: None,
            title: None,
            named: None,
            lossless: false,
            default: false,
            action,
        };
        let plan = AudioPlan {
            default_moves: false,
            tracks: vec![
                planned(
                    0,
                    Action::Copy {
                        preroll: 0,
                        edit_ms: 0,
                    },
                ),
                planned(1, Action::Pcm { codec: "pcm_s16le" }),
                planned(2, opus_to("5.1")),
            ],
            probe: &[],
            stem: "test".into(),
        };
        let tags = plan.provenance("Film & Co.mkv");
        assert_eq!(tags.len(), 1);
        let (tid, tags) = &tags[0];
        assert_eq!(*tid, 2, "the third track ffmpeg extracts");
        assert_eq!(
            tags.encoder,
            format!(
                "avet {}, {}",
                crate::VERSION,
                crate::provenance::audio_encoder("libopus")
            )
        );
        assert!(tags.encoder.contains(", libopus 1."), "{}", tags.encoder);
        assert_eq!(tags.settings, "320 kb/s / compression_level=10 / 5.1");
        assert_eq!(tags.source, "E-AC-3 5.1, 448 kb/s, 48 kHz / Film & Co.mkv");
        assert!(tags.quality.is_none());
    }

    #[test]
    fn the_settings_tag_names_the_layout_written_and_the_source_tag_the_source_one() {
        let plan = AudioPlan {
            default_moves: false,
            tracks: vec![PlannedTrack {
                audio_index: 0,
                codec_name: "truehd".into(),
                profile: None,
                channels: Some(8),
                channel_layout: Some("7.1".into()),
                sample_rate: 48000,
                bits_per_raw_sample: 24,
                bit_rate: None,
                language: None,
                title: None,
                named: None,
                lossless: true,
                default: false,
                action: eac3_to("5.1(side)", 6),
            }],
            probe: &[],
            stem: "test".into(),
        };
        let tags = plan.provenance("film.mkv");
        assert_eq!(tags[0].1.settings, "640 kb/s / 5.1");
        assert_eq!(tags[0].1.source, "TrueHD 7.1, 48 kHz / film.mkv");
    }

    #[test]
    fn template_titles_reach_the_track_ids_mkvmerge_reads() {
        let planned = |audio_index, action, named: &str| PlannedTrack {
            audio_index,
            codec_name: "eac3".into(),
            profile: None,
            channels: Some(6),
            channel_layout: None,
            sample_rate: 48000,
            bits_per_raw_sample: 0,
            bit_rate: None,
            language: None,
            title: None,
            named: Some(named.into()),
            lossless: false,
            default: false,
            action,
        };
        let plan = AudioPlan {
            default_moves: false,
            tracks: vec![
                planned(0, opus_to("5.1"), "Dolby Digital Plus 5.1 (Opus)"),
                planned(
                    1,
                    Action::Copy {
                        preroll: 0,
                        edit_ms: 0,
                    },
                    "",
                ),
            ],
            probe: &[],
            stem: "test".into(),
        };
        let subtitles = crate::subtitle::SubtitlePlan {
            extract: vec![(0, None), (2, Some("srt"))],
            from_source: vec![(1, 9)],
            titles: HashMap::from([
                (0, "PGS".to_string()),
                (1, "SRT (Forced)".to_string()),
                (2, "SRT".to_string()),
            ]),
            keeps_ass: false,
        };
        let sources = Sources::new(&plan, &subtitles);
        let text = |options: &[OsString]| {
            options
                .iter()
                .map(|o| o.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            text(&sources.tracks_options),
            [
                "--track-name",
                "0:Dolby Digital Plus 5.1 (Opus)",
                "--track-name",
                "1:",
                "--track-name",
                "2:PGS",
                "--track-name",
                "3:SRT",
            ]
        );
        assert_eq!(
            text(&sources.source_options),
            ["--track-name", "9:SRT (Forced)"]
        );
        assert!(sources.video_options.is_empty());
    }

    #[test]
    fn strip_leaves_out_the_title_the_global_tags_and_every_attachment_but_the_fonts() {
        let args = |strip: &[Strip], fonts: &[u64]| -> Vec<String> {
            strip_args(strip, fonts)
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        assert!(args(&[], &[1]).is_empty());
        assert_eq!(args(&[Strip::Title], &[]), ["--title", ""]);
        assert_eq!(args(&[Strip::Tags], &[]), ["--no-global-tags"]);
        assert_eq!(args(&[Strip::Attachments], &[]), ["--no-attachments"]);
        assert_eq!(
            args(&[Strip::Attachments], &[1, 3]),
            ["--attachments", "1,3"]
        );
        assert_eq!(
            args(&[Strip::Tags, Strip::Title], &[]),
            ["--title", "", "--no-global-tags"]
        );
    }

    #[test]
    fn fonts_are_the_attachments_mpv_loads_as_fonts() {
        assert!(is_font("font/ttf", "a.bin"));
        assert!(is_font("application/x-truetype-font", "a"));
        assert!(is_font("application/vnd.ms-opentype", "a"));
        assert!(is_font("application/octet-stream", "Arial.TTF"));
        assert!(is_font("application/octet-stream", "fonts.otc"));
        assert!(!is_font("image/jpeg", "cover.jpg"));
        assert!(!is_font("text/plain", "release.nfo"));
        assert!(!is_font("application/octet-stream", ".ttf"));
    }

    #[test]
    fn mkvmerge_warnings_that_differ_only_in_numbers_are_logged_once_per_track() {
        let output = "Progress: 0%\rProgress: 4%Warning: 'tracks.mkv' track 0: This audio track contains 8 bytes of invalid data which were skipped\nProgress: 9%\rWarning: 'tracks.mkv' track 0: This audio track contains 16 bytes of invalid data which were skipped\rWarning: 'tracks.mkv' track 1: This audio track contains 8 bytes of invalid data which were skipped\nWarning: 'tracks.mkv' track 0: This audio track contains 24 bytes of invalid data which were skipped\nProgress: 100%\n";
        assert_eq!(
            mkvmerge_warnings(output),
            [
                "Warning: 'tracks.mkv' track 0: This audio track contains 8 bytes of invalid data which were skipped (and 2 more like it)",
                "Warning: 'tracks.mkv' track 1: This audio track contains 8 bytes of invalid data which were skipped",
            ]
        );
        assert!(mkvmerge_warnings("Progress: 100%\n").is_empty());
    }

    #[test]
    fn an_encode_of_an_encode_names_only_the_new_codec() {
        assert_eq!(
            encoded_title(Some("DTS:X 7.1 (FLAC)"), "FLAC", "Opus"),
            "DTS:X 7.1 (Opus)"
        );
        assert_eq!(
            encoded_title(Some("Deutsch (Director's Cut)"), "FLAC", "Opus"),
            "Deutsch (Director's Cut) (Opus)"
        );
    }
}
