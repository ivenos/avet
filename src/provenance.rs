use anyhow::{Context, Result};
use serde::Deserialize;
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;

use crate::config::TargetQualityConfig;

/// ENCODER and ENCODER_SETTINGS are official Matroska tag names, QUALITY and SOURCE are avet's own.
pub struct Tags {
    pub encoder: String,
    pub settings: String,
    pub quality: Option<String>,
    pub source: String,
}

impl Tags {
    pub fn write(&self, path: &Path) -> Result<()> {
        std::fs::write(path, self.xml()).with_context(|| format!("write {}", path.display()))
    }

    fn xml(&self) -> String {
        let simple: String = [
            ("ENCODER", Some(&self.encoder)),
            ("ENCODER_SETTINGS", Some(&self.settings)),
            ("QUALITY", self.quality.as_ref()),
            ("SOURCE", Some(&self.source)),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some((name, value.filter(|v| !v.is_empty())?)))
        .map(|(name, value)| {
            format!(
                "    <Simple><Name>{name}</Name><String>{}</String></Simple>\n",
                escape(value)
            )
        })
        .collect();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE Tags SYSTEM \"matroskatags.dtd\">\n\
             <Tags>\n  <Tag>\n    <Targets><TargetTypeValue>50</TargetTypeValue></Targets>\n\
             {simple}  </Tag>\n</Tags>\n"
        )
    }
}

/// XML 1.0 has no form for most control characters, even escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if c < ' ' || c == '\u{FFFE}' || c == '\u{FFFF}' => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

fn decimal(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// avet links the libavcodec ffmpeg runs with, which loads the codec libraries.
fn loaded_version(symbol: &CStr) -> Option<String> {
    // A null handle is glibc's RTLD_DEFAULT.
    let function = unsafe { dlsym(std::ptr::null_mut(), symbol.as_ptr()) };
    if function.is_null() {
        return None;
    }
    let function = unsafe {
        std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> *const c_char>(function)
    };
    let text = unsafe { function() };
    (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .trim()
            .to_string()
    })
}

pub fn audio_encoder(codec: &str) -> String {
    let named = match codec {
        "libopus" => loaded_version(c"opus_get_version_string"),
        "libmp3lame" => loaded_version(c"get_lame_version").map(|v| format!("LAME {v}")),
        "libvorbis" => loaded_version(c"vorbis_version_string")
            .map(|v| v.trim_start_matches("Xiph.Org ").to_string()),
        c if !c.starts_with("lib") => {
            loaded_version(c"av_version_info").map(|v| format!("FFmpeg {v} {c}"))
        }
        _ => None,
    };
    named
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| codec.to_string())
}

pub fn kbps(bits: u64) -> String {
    format!("{} kb/s", (bits + 500) / 1000)
}

pub fn khz(rate: u32) -> String {
    format!("{} kHz", decimal(f64::from(rate) / 1000.0, 3))
}

pub fn video_codec(codec: &str) -> String {
    match codec {
        "hevc" => "HEVC",
        "h264" => "H.264",
        "av1" => "AV1",
        "vp9" => "VP9",
        "vp8" => "VP8",
        "mpeg2video" => "MPEG-2",
        "mpeg4" => "MPEG-4",
        "vc1" => "VC-1",
        other => return other.to_uppercase(),
    }
    .to_string()
}

fn primaries(code: Option<u32>) -> Option<&'static str> {
    match code? {
        1 => Some("BT.709"),
        5 | 6 => Some("BT.601"),
        9 => Some("BT.2020"),
        _ => None,
    }
}

pub struct VideoSource<'a> {
    pub codec: &'a str,
    pub profile: Option<&'a str>,
    pub bit_depth: u32,
    pub width: u32,
    pub height: u32,
    pub fps: (u32, u32),
    pub hdr_type: &'a str,
    pub primaries: Option<u32>,
    pub bit_rate: Option<u64>,
    pub file_name: &'a str,
}

pub fn video_source(v: &VideoSource) -> String {
    let mut format = video_codec(v.codec);
    let profile = v.profile.filter(|p| !p.is_empty() && *p != "unknown");
    if let Some(profile) = profile {
        format = format!("{format} {profile}");
    }
    let depth = v.bit_depth.to_string();
    if !profile.is_some_and(|p| p.split_whitespace().any(|w| w == depth)) {
        format = format!("{format} {depth} bit");
    }
    let color = match primaries(v.primaries) {
        Some(p) => format!("{} {p}", v.hdr_type),
        None => v.hdr_type.to_string(),
    };
    let parts: Vec<String> = [
        Some(format),
        Some(format!("{}x{}", v.width, v.height)),
        Some(format!(
            "{} fps",
            decimal(f64::from(v.fps.0) / f64::from(v.fps.1), 3)
        )),
        Some(color),
        v.bit_rate.map(kbps),
    ]
    .into_iter()
    .flatten()
    .collect();
    format!("{} / {}", parts.join(", "), v.file_name)
}

pub struct VideoSettings<'a> {
    pub args: &'a [String],
    pub auto_keyint: bool,
    pub input_depth: u8,
    pub crop: Option<(u32, u32, u32, u32)>,
    pub scale: Option<(u32, u32)>,
    pub film_grain: bool,
    pub deinterlace: Option<&'a str>,
    pub crfs: Option<&'a [f64]>,
}

pub fn video_settings(s: &VideoSettings) -> String {
    let mut items: Vec<String> = s
        .args
        .chunks(2)
        .filter_map(|pair| match pair {
            [flag, value] => {
                let key = flag.trim_start_matches('-');
                let replaced =
                    (key == "keyint" && s.auto_keyint) || (key == "crf" && s.crfs.is_some());
                (!replaced).then(|| format!("{key}={value}"))
            }
            _ => None,
        })
        .collect();
    items.push(format!("input-depth={}", s.input_depth));
    if s.auto_keyint {
        items.push("keyint=5s".into());
    }
    items.push(s.crop.map_or_else(
        || "crop=none".into(),
        |(w, h, x, y)| format!("crop={w}x{h}+{x}+{y}"),
    ));
    items.push(
        s.scale
            .map_or_else(|| "scale=none".into(), |(w, h)| format!("scale={w}x{h}")),
    );
    if s.film_grain {
        items.push("film-grain=measured".into());
    }
    if let Some(order) = s.deinterlace {
        items.push(format!("deinterlace={order}"));
    }
    if let Some((first, last)) = s.crfs.and_then(|c| Some((c.first()?, c.last()?))) {
        items.push(if first == last {
            format!("crf={first}")
        } else {
            format!("crf={first}-{last}")
        });
    }
    items.join(" / ")
}

pub fn quality(tq: &TargetQualityConfig, crfs: &[f64], jods: &[f64], chunks: usize) -> String {
    let mut items = vec![format!(
        "target {} JOD +{} (CVVDP, probe preset {})",
        tq.jod, tq.tolerance, tq.probe_preset
    )];
    let low = jods.iter().copied().reduce(f64::min);
    let high = jods.iter().copied().reduce(f64::max);
    if let (Some(low), Some(high)) = (low, high) {
        let (low, high) = (format!("{low:.2}"), format!("{high:.2}"));
        items.push(if low == high {
            format!("reached {low} JOD")
        } else {
            format!("reached {low}-{high} JOD")
        });
    }
    items.push(format!(
        "{chunks} chunk{}",
        if chunks == 1 { "" } else { "s" }
    ));
    if !crfs.is_empty() {
        items.push(format!("CRF median {}", crfs[crfs.len() / 2]));
    }
    if let Some(c) = tq.max_cambi {
        items.push(format!("max CAMBI {c}"));
    }
    if let Some(c) = tq.max_cambi_diff {
        items.push(format!("max CAMBI diff {c}"));
    }
    items.join(" / ")
}

/// mkvmerge keeps a stream's bitrate in statistics tags, where ffprobe reports none of its own.
pub fn probe_video(source: &Path) -> Result<(Option<String>, Option<u64>)> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
    }
    #[derive(Deserialize)]
    struct Stream {
        profile: Option<String>,
        bit_rate: Option<String>,
        #[serde(default)]
        tags: Tags,
    }
    #[derive(Deserialize, Default)]
    struct Tags {
        #[serde(rename = "BPS")]
        bps: Option<String>,
        #[serde(rename = "BPS-eng")]
        bps_eng: Option<String>,
    }
    let probe: Probe = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=profile,bit_rate:stream_tags=BPS,BPS-eng",
            "-of",
            "json",
        ],
        source,
    )
    .context("probe the profile and bitrate of the source video")?;
    let Some(stream) = probe.streams.into_iter().next() else {
        return Ok((None, None));
    };
    let bit_rate = [stream.bit_rate, stream.tags.bps, stream.tags.bps_eng]
        .into_iter()
        .flatten()
        .find_map(|b| b.parse().ok());
    Ok((stream.profile, bit_rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_values_are_escaped_and_empty_ones_left_out() {
        let tags = Tags {
            encoder: "avet dev, libopus".into(),
            settings: String::new(),
            quality: None,
            source: "E-AC-3 5.1 / <Film> & \"Co\"\u{1}.mkv".into(),
        };
        let xml = tags.xml();
        assert!(xml.contains("<Name>ENCODER</Name><String>avet dev, libopus</String>"));
        assert!(
            xml.contains("&lt;Film&gt; &amp; &quot;Co&quot;?.mkv"),
            "{xml}"
        );
        assert!(!xml.contains("ENCODER_SETTINGS") && !xml.contains("QUALITY"));
    }

    #[test]
    fn the_video_source_reads_like_a_media_player_would_name_it() {
        let source = VideoSource {
            codec: "hevc",
            profile: Some("Main"),
            bit_depth: 8,
            width: 1920,
            height: 804,
            fps: (24000, 1001),
            hdr_type: "SDR",
            primaries: Some(1),
            bit_rate: Some(1_254_000),
            file_name: "Film.mkv",
        };
        assert_eq!(
            video_source(&source),
            "HEVC Main 8 bit, 1920x804, 23.976 fps, SDR BT.709, 1254 kb/s / Film.mkv"
        );
        let hdr = VideoSource {
            profile: Some("Main 10"),
            bit_depth: 10,
            fps: (25, 1),
            hdr_type: "HDR10",
            primaries: Some(9),
            bit_rate: None,
            ..source
        };
        assert_eq!(
            video_source(&hdr),
            "HEVC Main 10, 1920x804, 25 fps, HDR10 BT.2020 / Film.mkv"
        );
        let untagged = VideoSource {
            codec: "mpeg2video",
            profile: None,
            primaries: None,
            fps: (30000, 1001),
            ..source
        };
        assert_eq!(
            video_source(&untagged),
            "MPEG-2 8 bit, 1920x804, 29.97 fps, SDR, 1254 kb/s / Film.mkv"
        );
    }

    #[test]
    fn the_settings_name_what_avet_decided_after_the_encoder_args() {
        let args: Vec<String> = [
            "--crf", "30", "--preset", "3", "--keyint", "120", "--tune", "0",
        ]
        .map(str::to_string)
        .to_vec();
        let crfs = [27.0, 31.0, 35.0];
        let settings = VideoSettings {
            args: &args,
            auto_keyint: true,
            input_depth: 10,
            crop: None,
            scale: None,
            film_grain: false,
            deinterlace: None,
            crfs: Some(&crfs),
        };
        assert_eq!(
            video_settings(&settings),
            "preset=3 / tune=0 / input-depth=10 / keyint=5s / crop=none / scale=none / crf=27-35"
        );
        let fixed = VideoSettings {
            auto_keyint: false,
            input_depth: 8,
            crop: Some((1920, 800, 0, 140)),
            scale: Some((1280, 534)),
            film_grain: true,
            deinterlace: Some("tff"),
            crfs: None,
            ..settings
        };
        assert_eq!(
            video_settings(&fixed),
            "crf=30 / preset=3 / keyint=120 / tune=0 / input-depth=8 / crop=1920x800+0+140 / scale=1280x534 / film-grain=measured / deinterlace=tff"
        );
    }

    #[test]
    fn quality_gives_the_target_and_what_the_chunks_reached() {
        let tq = TargetQualityConfig {
            jod: 9.6,
            tolerance: 0.1,
            probe_preset: 8,
            ..Default::default()
        };
        let crfs: Vec<f64> = (27..=35).map(f64::from).collect();
        assert_eq!(
            quality(&tq, &crfs, &[9.71, 9.52, 9.6], 214),
            "target 9.6 JOD +0.1 (CVVDP, probe preset 8) / reached 9.52-9.71 JOD / 214 chunks / CRF median 31"
        );
        let cambi = TargetQualityConfig {
            max_cambi: Some(5.0),
            ..tq
        };
        assert_eq!(
            quality(&cambi, &[30.0], &[], 1),
            "target 9.6 JOD +0.1 (CVVDP, probe preset 8) / 1 chunk / CRF median 30 / max CAMBI 5"
        );
    }

    #[test]
    fn an_audio_encoder_is_named_by_the_library_ffmpeg_loads() {
        let named = |codec: &str, prefix: &str| {
            let name = audio_encoder(codec);
            assert!(name.starts_with(prefix), "{codec}: {name}");
        };
        named("libopus", "libopus 1.");
        named("libmp3lame", "LAME ");
        named("libvorbis", "libVorbis 1.");
        named("flac", "FFmpeg ");
        assert!(audio_encoder("flac").ends_with(" flac"));
        assert_eq!(audio_encoder("libfdk_aac"), "libfdk_aac");
    }

    #[test]
    fn rates_drop_trailing_zeros() {
        assert_eq!(kbps(448_000), "448 kb/s");
        assert_eq!(kbps(95_600), "96 kb/s");
        assert_eq!(khz(48_000), "48 kHz");
        assert_eq!(khz(44_100), "44.1 kHz");
        assert_eq!(khz(22_050), "22.05 kHz");
    }
}
