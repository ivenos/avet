use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Deserialize, Clone, Default)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub encoder: Option<Encoder>,
    #[serde(default)]
    #[cfg_attr(test, schemars(schema_with = "encoder_params_schema"))]
    pub encoder_params: HashMap<String, toml::Value>,
    #[serde(default)]
    pub avet: AvetConfig,
    #[serde(default)]
    pub audio: AudioConfig,
    #[serde(default)]
    pub subtitles: SubtitleConfig,
    #[serde(default)]
    pub scene_detection: SceneDetectionConfig,
    pub target_quality: Option<TargetQualityConfig>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Encoder {
    SvtAv1,
    SvtAv1Hdr,
    SvtAv1Essential,
}

#[derive(Debug, Deserialize, Default, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum VideoMode {
    #[default]
    Encode,
    Copy,
}

#[derive(Debug, Deserialize, Clone)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct AvetConfig {
    pub video: VideoMode,
    pub dv: bool,
    pub crop: bool,
    pub keyint: bool,
    #[serde(deserialize_with = "some_whole")]
    #[cfg_attr(test, schemars(range(min = 64)))]
    pub scale: Option<u32>,
    #[serde(deserialize_with = "some_whole")]
    #[cfg_attr(test, schemars(extend("enum" = [8, 10])))]
    pub bit_depth: Option<u8>,
    pub film_grain: bool,
    pub keep_temp: bool,
    pub provenance: bool,
    pub strip: Vec<Strip>,
    pub copy_codecs: Vec<VideoCodec>,
    pub notify: Vec<Notify>,
}

impl Default for AvetConfig {
    fn default() -> Self {
        Self {
            video: VideoMode::default(),
            dv: true,
            crop: false,
            keyint: false,
            scale: None,
            bit_depth: None,
            film_grain: false,
            keep_temp: false,
            provenance: false,
            strip: Vec::new(),
            copy_codecs: Vec::new(),
            notify: vec![Notify::Done, Notify::Failed],
        }
    }
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    Av1,
    Hevc,
    H264,
    Vp9,
    Vp8,
    Vc1,
    Mpeg2video,
    Mpeg4,
}

impl VideoCodec {
    pub fn name(self) -> &'static str {
        match self {
            VideoCodec::Av1 => "av1",
            VideoCodec::Hevc => "hevc",
            VideoCodec::H264 => "h264",
            VideoCodec::Vp9 => "vp9",
            VideoCodec::Vp8 => "vp8",
            VideoCodec::Vc1 => "vc1",
            VideoCodec::Mpeg2video => "mpeg2video",
            VideoCodec::Mpeg4 => "mpeg4",
        }
    }
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Notify {
    Done,
    Failed,
    Queue,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Strip {
    Title,
    Tags,
    Attachments,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SubtitleConfig {
    #[serde(default)]
    pub mode: SubtitleMode,
    #[serde(default)]
    #[cfg_attr(test, schemars(inner(regex(pattern = LANGUAGE_CODE))))]
    pub language_whitelist: Vec<String>,
    #[serde(default)]
    pub leave_out: Vec<SubtitleKind>,
    #[cfg_attr(test, schemars(regex(pattern = SUBTITLE_TITLE)))]
    pub title: Option<String>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SubtitleKind {
    Commentary,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum AudioKind {
    Commentary,
    AudioDescription,
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
pub enum MaxChannels {
    #[cfg_attr(test, serde(rename = "mono"))]
    Mono,
    #[cfg_attr(test, serde(rename = "stereo"))]
    Stereo,
    #[cfg_attr(test, serde(rename = "5.1"))]
    Surround51,
    #[cfg_attr(test, serde(rename = "7.1"))]
    Surround71,
}

impl<'de> Deserialize<'de> for MaxChannels {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = toml::Value::deserialize(deserializer)?;
        match value.as_str() {
            Some("mono") => Ok(MaxChannels::Mono),
            Some("stereo") => Ok(MaxChannels::Stereo),
            Some("5.1") => Ok(MaxChannels::Surround51),
            Some("7.1") => Ok(MaxChannels::Surround71),
            _ => Err(serde::de::Error::custom(format!(
                "max_channels takes \"mono\", \"stereo\", \"5.1\" or \"7.1\" in quotes (got {value})"
            ))),
        }
    }
}

impl MaxChannels {
    pub fn channels(self) -> u32 {
        match self {
            MaxChannels::Mono => 1,
            MaxChannels::Stereo => 2,
            MaxChannels::Surround51 => 6,
            MaxChannels::Surround71 => 8,
        }
    }
}

#[derive(Debug, Deserialize, Default, PartialEq, Clone, Copy)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum SubtitleMode {
    #[default]
    Copy,
    Strip,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AudioConfig {
    #[serde(default)]
    pub mode: AudioMode,
    pub codec: Option<String>,
    pub bitrate: Option<Bitrate>,
    pub max_channels: Option<MaxChannels>,
    #[serde(default)]
    #[cfg_attr(test, schemars(with = "HashMap::<String, serde_json::Value>"))]
    pub options: HashMap<String, toml::Value>,
    #[serde(default)]
    #[cfg_attr(test, schemars(inner(regex(pattern = LANGUAGE_CODE))))]
    pub language_whitelist: Vec<String>,
    #[serde(default)]
    pub leave_out: Vec<AudioKind>,
    pub lossless: Option<AudioProfile>,
    #[serde(default)]
    pub codec_rules: HashMap<String, AudioProfile>,
    #[cfg_attr(test, schemars(regex(pattern = AUDIO_TITLE)))]
    pub title: Option<String>,
}

/// Override whose unset fields inherit from [audio].
#[derive(Debug, Deserialize, Default, Clone)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AudioProfile {
    pub mode: Option<AudioMode>,
    pub codec: Option<String>,
    pub bitrate: Option<Bitrate>,
    pub max_channels: Option<MaxChannels>,
    #[serde(default)]
    #[cfg_attr(test, schemars(with = "HashMap::<String, serde_json::Value>"))]
    pub options: HashMap<String, toml::Value>,
}

/// A single bitrate, or a per-layout table keyed by layout name (plus `default`).
#[derive(Debug, Deserialize, Clone)]
#[serde(
    untagged,
    expecting = "a bitrate such as \"192k\", or a table of them keyed by layout"
)]
pub enum Bitrate {
    Single(String),
    PerLayout(HashMap<String, String>),
}

/// The bases `validate_languages` takes.
#[cfg(test)]
const LANGUAGE_CODE: &str = r"^\s*[A-Za-z]{3}([-_][\s\S]*)?\s*$";

/// The templates `crate::title::check` takes.
#[cfg(test)]
const AUDIO_TITLE: &str = r"^([^{}]|\{(format|channels|codec|codec_channels|flags|title)\})*$";
#[cfg(test)]
const SUBTITLE_TITLE: &str = r"^([^{}]|\{(format|flags|title)\})*$";

/// What `parse_bitrate` reads as 1000 bit/s or more.
#[cfg(test)]
const BITRATE: &str = r"^\s*(0*[1-9][0-9]{3,}(\.[0-9]*)?|0*[1-9][0-9]*(\.[0-9]*)?[kK]|(0*[1-9][0-9]*(\.[0-9]*)?|0*\.0{0,2}[1-9][0-9]*)M)\s*$";

#[cfg(test)]
impl schemars::JsonSchema for Bitrate {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Bitrate".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let single = serde_json::json!({ "type": "string", "pattern": BITRATE });
        let layouts: serde_json::Map<String, serde_json::Value> = (0..=8)
            .map(layout_name)
            .chain(["default"])
            .map(|l| (l.to_string(), single.clone()))
            .collect();
        schemars::json_schema!({
            "anyOf": [single, { "type": "object", "properties": layouts, "additionalProperties": false }]
        })
    }
}

#[cfg(test)]
fn encoder_params_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let code = serde_json::json!({ "type": ["integer", "string"], "minimum": 0, "maximum": u32::MAX, "pattern": r"^\+?[0-9]+$" });
    let mut properties = serde_json::Map::new();
    properties.insert(
        "crf".into(),
        serde_json::json!({ "type": ["number", "string"], "pattern": r"^[+-]?([0-9]{1,200}(\.[0-9]*)?|\.[0-9]+)([eE][+-]?[0-9]{1,2})?$" }),
    );
    for key in COLOR_KEYS {
        properties.insert(key.into(), code.clone());
    }
    schemars::json_schema!({ "type": "object", "properties": properties, "additionalProperties": true })
}

const CHROMA_OFFSET_KEYS: [[&str; 2]; 2] = [
    ["chroma-u-ac-qindex-offset", "chroma-v-ac-qindex-offset"],
    ["chroma-u-dc-qindex-offset", "chroma-v-dc-qindex-offset"],
];

/// The film grain settings of the three encoders that add grain, all off at 0.
const GRAIN_KEYS: [&str; 4] = ["film-grain", "fgs-table", "noise", "photon-noise"];

pub(crate) const COLOR_KEYS: [&str; 5] = [
    "color-primaries",
    "transfer-characteristics",
    "matrix-coefficients",
    "color-range",
    "chroma-sample-position",
];

pub(crate) fn color_key_example(key: &str) -> &'static str {
    match key {
        "transfer-characteristics" => "16 for PQ",
        "matrix-coefficients" => "9 for BT.2020 non-constant luminance",
        "color-range" => "0 for studio or 1 for full",
        "chroma-sample-position" => "1 for left or 2 for top-left",
        _ => "9 for BT.2020 primaries",
    }
}

impl Bitrate {
    pub fn resolve(&self, channels: Option<u32>) -> Option<&str> {
        match self {
            Bitrate::Single(s) => Some(s.as_str()),
            Bitrate::PerLayout(map) => channels
                .and_then(|c| map.get(layout_name(c)))
                .or_else(|| map.get("default"))
                .map(String::as_str),
        }
    }

    /// Keyed by the layout that is written, which an Opus upmix widens past the source.
    pub fn resolve_layout(&self, layout: &str) -> Option<&str> {
        match self {
            Bitrate::Single(s) => Some(s.as_str()),
            Bitrate::PerLayout(map) => map
                .get(layout)
                .or_else(|| map.get("default"))
                .map(String::as_str),
        }
    }
}

pub struct ResolvedAudio<'a> {
    pub mode: AudioMode,
    pub codec: Option<&'a str>,
    pub bitrate: Option<&'a Bitrate>,
    pub max_channels: Option<MaxChannels>,
    pub options: &'a HashMap<String, toml::Value>,
}

#[derive(Debug, Deserialize, Default, PartialEq, Clone, Copy)]
#[cfg_attr(test, derive(Serialize, schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum AudioMode {
    #[default]
    Copy,
    Encode,
}

pub fn layout_name(channels: u32) -> &'static str {
    match channels {
        0 | 1 => "mono",
        2 => "stereo",
        3 => "3.0",
        4 => "quad",
        5 => "5.0",
        6 => "5.1",
        7 => "6.1",
        _ => "7.1",
    }
}

/// ISO 639-2 spells ~20 languages twice: `ger` in Matroska, `deu` in a config.
fn iso639_alias(code: &str) -> Option<&'static str> {
    Some(match code {
        "alb" => "sqi",
        "sqi" => "alb",
        "arm" => "hye",
        "hye" => "arm",
        "baq" => "eus",
        "eus" => "baq",
        "bur" => "mya",
        "mya" => "bur",
        "chi" => "zho",
        "zho" => "chi",
        "cze" => "ces",
        "ces" => "cze",
        "dut" => "nld",
        "nld" => "dut",
        "fre" => "fra",
        "fra" => "fre",
        "geo" => "kat",
        "kat" => "geo",
        "ger" => "deu",
        "deu" => "ger",
        "gre" => "ell",
        "ell" => "gre",
        "ice" => "isl",
        "isl" => "ice",
        "mac" => "mkd",
        "mkd" => "mac",
        "mao" => "mri",
        "mri" => "mao",
        "may" => "msa",
        "msa" => "may",
        "per" => "fas",
        "fas" => "per",
        "rum" => "ron",
        "ron" => "rum",
        "slo" => "slk",
        "slk" => "slo",
        "tib" => "bod",
        "bod" => "tib",
        "wel" => "cym",
        "cym" => "wel",
        _ => return None,
    })
}

/// Case-insensitive, alias-aware, subtags ignored. Same code set only: `de-DE` is not `ger`.
pub fn language_matches(entry: &str, tag: &str) -> bool {
    let base_of = |s: &str| {
        s.trim()
            .to_ascii_lowercase()
            .split(['-', '_'])
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let entry = base_of(entry);
    let tag = base_of(tag);

    !entry.is_empty() && (entry == tag || iso639_alias(&entry).is_some_and(|a| a == tag))
}

/// Empty whitelist or untagged track keeps everything; MP4 spells untagged `und`.
pub fn language_selected(whitelist: &[String], tag: Option<&str>) -> bool {
    let tag = tag.unwrap_or_default().trim();
    whitelist.is_empty()
        || tag.is_empty()
        || tag.eq_ignore_ascii_case("und")
        || whitelist.iter().any(|w| language_matches(w, tag))
}

/// True if the output codec is lossless (bitrate then irrelevant). ffmpeg's lossless
/// audio encoders, which is fewer than the lossless formats it decodes.
pub fn output_is_lossless(codec: &str) -> bool {
    matches!(
        codec,
        "flac" | "alac" | "wavpack" | "tta" | "truehd" | "mlp"
    ) || codec.starts_with("pcm_")
}

/// Stringify a TOML value for the ffmpeg/encoder CLI (booleans as 1/0).
pub(crate) fn toml_value_to_arg(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => {
            if *b {
                "1".into()
            } else {
                "0".into()
            }
        }
        other => other.to_string(),
    }
}

impl AudioConfig {
    pub fn resolve(&self, codec_name: &str, format: &str, is_lossless: bool) -> ResolvedAudio<'_> {
        if let Some(rule) = self
            .codec_rules
            .get(format)
            .or_else(|| self.codec_rules.get(codec_name))
        {
            return self.overlay(rule);
        }
        if is_lossless && let Some(p) = &self.lossless {
            return self.overlay(p);
        }
        ResolvedAudio {
            mode: self.mode,
            codec: self.codec.as_deref(),
            bitrate: self.bitrate.as_ref(),
            max_channels: self.max_channels,
            options: &self.options,
        }
    }

    fn overlay<'a>(&'a self, ov: &'a AudioProfile) -> ResolvedAudio<'a> {
        ResolvedAudio {
            mode: ov.mode.unwrap_or(self.mode),
            codec: ov.codec.as_deref().or(self.codec.as_deref()),
            bitrate: ov.bitrate.as_ref().or(self.bitrate.as_ref()),
            max_channels: ov.max_channels.or(self.max_channels),
            options: if ov.options.is_empty() {
                &self.options
            } else {
                &ov.options
            },
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Default)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum SceneDetectionSpeedConfig {
    #[default]
    Standard,
    Fast,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct SceneDetectionConfig {
    #[serde(deserialize_with = "whole")]
    #[cfg_attr(test, schemars(range(min = 1)))]
    pub min_scene_len: usize,
    #[serde(deserialize_with = "whole")]
    pub extra_split_sec: u32,
    #[serde(deserialize_with = "whole")]
    #[cfg_attr(test, schemars(extend("anyOf" = [{"const": 0}, {"minimum": 24}])))]
    pub extra_split: u32,
    pub speed: SceneDetectionSpeedConfig,
    #[serde(deserialize_with = "some_whole")]
    #[cfg_attr(test, schemars(range(min = 64)))]
    pub downscale_height: Option<u32>,
}

impl Default for SceneDetectionConfig {
    fn default() -> Self {
        Self {
            min_scene_len: 24,
            extra_split_sec: 10,
            extra_split: 0,
            speed: SceneDetectionSpeedConfig::default(),
            downscale_height: None,
        }
    }
}

/// One encoder process and one resume entry per frame below this.
const MIN_EXTRA_SPLIT: u32 = 24;

impl SceneDetectionConfig {
    /// Only used after indexing and detection, so a bad value would cost minutes first.
    fn validate(&self) -> Result<()> {
        if self.min_scene_len == 0 {
            bail!("scene_detection.min_scene_len must be at least 1");
        }
        if self.extra_split > 0 && self.extra_split < MIN_EXTRA_SPLIT {
            bail!(
                "scene_detection.extra_split must be at least {MIN_EXTRA_SPLIT} frames (got {}); use 0 to disable",
                self.extra_split
            );
        }
        if let Some(h) = self.downscale_height {
            // A zero edge reads as "keep the input size" to ffmpeg, same as avet.scale.
            if h < 64 {
                bail!(
                    "scene_detection.downscale_height must be at least 64 (got {h}); \
                     remove it to disable the extra downscale"
                );
            }
        }
        Ok(())
    }

    pub fn effective_extra_split_frames(&self, fps: f64) -> Option<usize> {
        if self.extra_split > 0 {
            Some(self.extra_split as usize)
        } else if self.extra_split_sec > 0 {
            // A slideshow's frame rate turns the same number of seconds into single frames.
            let frames = (self.extra_split_sec as f64 * fps).round() as usize;
            if frames > 0 {
                Some(frames.max(MIN_EXTRA_SPLIT as usize))
            } else {
                None
            }
        } else {
            None
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[cfg_attr(test, schemars(extend("required" = ["jod"])))]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct TargetQualityConfig {
    /// NaN until the profile sets it.
    #[serde(deserialize_with = "set_jod")]
    #[cfg_attr(test, schemars(extend("exclusiveMinimum" = 0, "exclusiveMaximum" = 10)))]
    pub jod: f64,
    #[serde(deserialize_with = "whole")]
    #[cfg_attr(test, schemars(range(min = 1, max = 69)))]
    pub min_crf: u32,
    #[serde(deserialize_with = "whole")]
    #[cfg_attr(test, schemars(range(min = 2, max = 70)))]
    pub max_crf: u32,
    #[serde(deserialize_with = "whole")]
    #[cfg_attr(test, schemars(range(min = 2)))]
    pub min_probes: u32,
    #[serde(deserialize_with = "whole")]
    #[cfg_attr(test, schemars(range(min = 2)))]
    pub max_probes: u32,
    #[cfg_attr(test, schemars(range(min = 0)))]
    pub tolerance: f64,
    #[serde(deserialize_with = "whole")]
    #[cfg_attr(test, schemars(range(max = 13)))]
    pub probe_preset: u32,
    #[cfg_attr(test, schemars(extend("exclusiveMinimum" = 0)))]
    pub max_encoded_percent: f64,
    #[cfg_attr(test, schemars(range(min = 0)))]
    pub max_cambi: Option<f64>,
    #[cfg_attr(test, schemars(range(min = 0)))]
    pub max_cambi_diff: Option<f64>,
}

const JOD_RANGE: &str = "above 0 and below 10";

/// Editors with Taplo take `1080.0` where the schema asks for an integer, as JSON Schema counts it as one.
fn whole<'de, D: serde::Deserializer<'de>, T: TryFrom<i64>>(
    deserializer: D,
) -> Result<T, D::Error> {
    use serde::de::{Error, Unexpected};
    let value = toml::Value::deserialize(deserializer)?;
    let integer = match &value {
        toml::Value::Integer(i) => *i,
        toml::Value::Float(f) if whole_float(*f) => *f as i64,
        other => {
            let unexpected = match other {
                toml::Value::Float(f) => Unexpected::Float(*f),
                toml::Value::String(s) => Unexpected::Str(s),
                toml::Value::Boolean(b) => Unexpected::Bool(*b),
                other => Unexpected::Other(other.type_str()),
            };
            return Err(Error::invalid_type(unexpected, &"an integer"));
        }
    };
    T::try_from(integer)
        .map_err(|_| Error::invalid_value(Unexpected::Signed(integer), &std::any::type_name::<T>()))
}

fn some_whole<'de, D: serde::Deserializer<'de>, T: TryFrom<i64>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    whole(deserializer).map(Some)
}

fn whole_float(f: f64) -> bool {
    f.fract() == 0.0 && f.abs() <= (1u64 << 53) as f64
}

fn set_jod<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let jod = f64::deserialize(deserializer)?;
    if jod.is_nan() {
        return Err(serde::de::Error::custom(format!(
            "target_quality.jod must be {JOD_RANGE} (got nan)"
        )));
    }
    Ok(jod)
}

impl Default for TargetQualityConfig {
    fn default() -> Self {
        Self {
            jod: f64::NAN,
            min_crf: 1,
            max_crf: 70,
            min_probes: 2,
            max_probes: 7,
            tolerance: 0.05,
            probe_preset: 13,
            max_encoded_percent: 90.0,
            max_cambi: None,
            max_cambi_diff: None,
        }
    }
}

impl Config {
    /// Parse and validate without a file; same path as `from_file` from the parse on.
    #[cfg(test)]
    pub fn from_str_for_test(raw: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(raw).context("parse encode.toml")?;
        cfg.validate()?;
        cfg.keep_superblock_size();
        Ok(cfg)
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("read encode.toml: {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("parse encode.toml: {}", path.display()))?;
        cfg.validate()
            .with_context(|| format!("check encode.toml: {}", path.display()))?;
        cfg.keep_superblock_size();
        Ok(cfg)
    }

    /// `avet.notify`, also of an encode.toml with an error elsewhere.
    pub fn notify(path: &Path) -> Vec<Notify> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| raw.parse::<toml::Table>().ok())
            .and_then(|table| table.get("avet")?.get("notify")?.clone().try_into().ok())
            .unwrap_or_else(|| AvetConfig::default().notify)
    }

    /// SVT-AV1 up to preset 5 takes larger superblocks above CRF 57, but a Matroska track has only one sequence header.
    fn keep_superblock_size(&mut self) {
        let param = |key: &str, default: i64| {
            self.encoder_params
                .get(key)
                .and_then(|v| toml_value_to_arg(v).parse().ok())
                .unwrap_or(default)
        };
        let variance_boost = match self.encoder {
            Some(Encoder::SvtAv1) => 0,
            Some(Encoder::SvtAv1Hdr) => 1,
            Some(Encoder::SvtAv1Essential) | None => return,
        };
        if param("preset", 8) > 5 || param("enable-variance-boost", variance_boost) != 0 {
            return;
        }
        match &mut self.target_quality {
            Some(tq) if tq.min_crf < 57 => tq.max_crf = tq.max_crf.min(57),
            Some(tq) => tq.min_crf = tq.min_crf.max(58),
            None => {}
        }
    }

    fn validate(&self) -> Result<()> {
        if self.avet.video != VideoMode::Copy && self.encoder.is_none() {
            bail!("encoder is required unless avet.video = \"copy\"");
        }
        if let Some(d) = self.avet.bit_depth
            && d != 8
            && d != 10
        {
            bail!("avet.bit_depth must be 8 or 10 (got {d})");
        }
        if self.encoder == Some(Encoder::SvtAv1Essential) && self.avet.bit_depth == Some(8) {
            bail!(
                "encoder = \"svt-av1-essential\" cannot be combined with avet.bit_depth = 8: it encodes 10-bit only"
            );
        }
        // A zero edge reads as "keep the input size" to ffmpeg.
        if let Some(h) = self.avet.scale
            && h < 64
        {
            bail!("avet.scale must be at least 64 (got {h}); remove it to disable scaling");
        }
        // SvtAv1EncApp takes `--crf nan` and encodes at CRF 0.
        if let Some(crf) = self.encoder_params.get("crf") {
            let value = match crf {
                toml::Value::Integer(i) => Some(*i as f64),
                toml::Value::Float(f) => Some(*f),
                toml::Value::String(s) => s.parse::<f64>().ok(),
                _ => None,
            };
            if !value.is_some_and(f64::is_finite) {
                bail!("encoder_params.crf must be a number (got {crf})");
            }
        }
        if self.avet.video == VideoMode::Encode
            && let Some(key) = ["skip", "frames", "pass"].into_iter().find(|key| {
                self.encoder_params
                    .get(*key)
                    .is_some_and(|v| toml_value_to_arg(v) != "0")
            })
        {
            bail!(
                "encoder_params.{key} does not work: avet encodes a video in chunks, each in one pass"
            );
        }
        for key in COLOR_KEYS {
            if let Some(v) = self.encoder_params.get(key)
                && (matches!(v, toml::Value::Boolean(_))
                    || matches!(v, toml::Value::Float(f) if !whole_float(*f))
                    || toml_value_to_arg(v).parse::<u32>().is_err())
            {
                bail!(
                    "encoder_params.{key} must be its numeric code, such as {} (got {v})",
                    color_key_example(key)
                );
            }
        }
        if self.avet.film_grain
            && let Some(key) = GRAIN_KEYS.into_iter().find(|k| {
                self.encoder_params
                    .get(*k)
                    .is_some_and(|v| toml_value_to_arg(v) != "0")
            })
        {
            bail!(
                "avet.film_grain cannot be combined with encoder_params.{key}: a video has only one film grain"
            );
        }
        // Fixed on SVT-AV1's main in 6e501d7c. SVT-AV1-HDR writes all of them correctly.
        if matches!(
            self.encoder,
            Some(Encoder::SvtAv1 | Encoder::SvtAv1Essential)
        ) {
            let offset = |key: &str| {
                self.encoder_params
                    .get(key)
                    .map_or_else(|| "0".into(), toml_value_to_arg)
            };
            for [u, v] in CHROMA_OFFSET_KEYS {
                if offset(u) != offset(v) {
                    bail!(
                        "encoder_params.{u} and {v} must be equal: with this encoder, no player can decode the video otherwise"
                    );
                }
            }
            if offset("luma-y-dc-qindex-offset") != "0" {
                bail!(
                    "encoder_params.luma-y-dc-qindex-offset must be 0: with this encoder, players show a broken picture otherwise"
                );
            }
        }
        if let Some(tq) = &self.target_quality {
            if self.avet.video == VideoMode::Copy {
                bail!("target_quality requires avet.video = \"encode\"");
            }
            // SvtAv1EncApp's --cqp overrides --crf wherever it stands.
            // `quality` and `zones` do the same in SVT-AV1-Essential.
            if ["tbr", "cqp", "quality", "zones"]
                .iter()
                .any(|key| self.encoder_params.contains_key(*key))
                || self
                    .encoder_params
                    .get("rc")
                    .is_some_and(|v| toml_value_to_arg(v) != "0")
            {
                bail!(
                    "target_quality sets a CRF per chunk and cannot be combined with encoder_params.rc, tbr, cqp, quality or zones"
                );
            }
            if let Some(key) = COLOR_KEYS
                .into_iter()
                .filter(|k| *k != "chroma-sample-position")
                .find(|k| self.encoder_params.contains_key(*k))
            {
                bail!(
                    "target_quality cannot be combined with encoder_params.{key}: the quality score reads \
                     the source by its own color description, so a retagged encode never matches it"
                );
            }
            if self
                .encoder_params
                .get("film-grain-denoise")
                .is_some_and(|v| toml_value_to_arg(v) != "0")
            {
                bail!(
                    "target_quality cannot be combined with encoder_params.film-grain-denoise: the quality score \
                     compares the denoised encode with the noisy source, so no chunk reaches jod"
                );
            }
            if tq.jod.is_nan() {
                bail!("target_quality.jod is required: the CVVDP JOD floor to hold, {JOD_RANGE}");
            }
            if !(tq.jod > 0.0 && tq.jod < 10.0) {
                // 10 is the top of the scale, reachable only by an identical image.
                bail!("target_quality.jod must be {JOD_RANGE} (got {})", tq.jod);
            }
            if tq.min_crf < 1 {
                bail!(
                    "target_quality.min_crf must be at least 1 (got {})",
                    tq.min_crf
                );
            }
            if tq.min_crf >= tq.max_crf {
                bail!(
                    "target_quality.min_crf must be below max_crf (got {} and {})",
                    tq.min_crf,
                    tq.max_crf
                );
            }
            if tq.max_crf > 70 {
                bail!(
                    "target_quality.max_crf must be at most 70 (got {})",
                    tq.max_crf
                );
            }
            if tq.min_probes < 2 {
                bail!(
                    "target_quality.min_probes must be at least 2 (got {})",
                    tq.min_probes
                );
            }
            if tq.max_probes < tq.min_probes {
                bail!(
                    "target_quality.max_probes must be at least min_probes (got {} and {})",
                    tq.max_probes,
                    tq.min_probes
                );
            }
            if tq.probe_preset > 13 {
                bail!(
                    "target_quality.probe_preset must be 0 to 13 (got {})",
                    tq.probe_preset
                );
            }
            // TOML accepts `nan`, and every comparison against it is false.
            if !tq.tolerance.is_finite() || tq.tolerance < 0.0 {
                bail!(
                    "target_quality.tolerance must be finite and at least 0 (got {})",
                    tq.tolerance
                );
            }
            if !tq.max_encoded_percent.is_finite() || tq.max_encoded_percent <= 0.0 {
                bail!(
                    "target_quality.max_encoded_percent must be finite and above 0 (got {})",
                    tq.max_encoded_percent
                );
            }
            for (key, limit) in [
                ("max_cambi", tq.max_cambi),
                ("max_cambi_diff", tq.max_cambi_diff),
            ] {
                if let Some(c) = limit
                    && (!c.is_finite() || c < 0.0)
                {
                    bail!("target_quality.{key} must be finite and at least 0 (got {c})");
                }
            }
        }
        self.scene_detection.validate()?;
        for (key, whitelist) in [
            ("audio.language_whitelist", &self.audio.language_whitelist),
            (
                "subtitles.language_whitelist",
                &self.subtitles.language_whitelist,
            ),
        ] {
            validate_languages(key, whitelist)?;
        }
        for (key, template, placeholders) in [
            (
                "audio.title",
                &self.audio.title,
                crate::title::AUDIO_PLACEHOLDERS,
            ),
            (
                "subtitles.title",
                &self.subtitles.title,
                crate::title::SUBTITLE_PLACEHOLDERS,
            ),
        ] {
            if let Some(template) = template {
                crate::title::check(template, placeholders)
                    .map_err(|e| anyhow::anyhow!("{key} \"{template}\" {e}"))?;
            }
        }
        validate_audio(
            "audio",
            self.audio.mode,
            self.audio.codec.as_deref(),
            self.audio.bitrate.as_ref(),
        )?;
        if let Some(p) = &self.audio.lossless {
            let r = self.audio.overlay(p);
            validate_audio("audio.lossless", r.mode, r.codec, r.bitrate)?;
        }
        for (source_codec, rule) in &self.audio.codec_rules {
            let r = self.audio.overlay(rule);
            validate_audio(
                &format!("audio.codec_rules.{source_codec}"),
                r.mode,
                r.codec,
                r.bitrate,
            )?;
        }
        Ok(())
    }

    pub fn encoder_args(&self) -> Vec<String> {
        let mut entries: Vec<_> = self.encoder_params.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let mut args = Vec::with_capacity(entries.len() * 2);
        for (k, v) in entries {
            args.push(format!("--{k}"));
            args.push(toml_value_to_arg(v));
        }
        args
    }

    pub fn target_bit_depth(&self) -> Option<u8> {
        // SVT-AV1-Essential encodes 8-bit input as 10-bit, and vmaf won't compare 8-bit with 10-bit.
        if self.encoder == Some(Encoder::SvtAv1Essential) {
            Some(10)
        } else {
            self.avet.bit_depth
        }
    }
}

/// Containers store ISO 639-2 codes, so an `en` would drop nearly every tagged track.
fn validate_languages(key: &str, whitelist: &[String]) -> Result<()> {
    for entry in whitelist {
        let base = entry.trim().split(['-', '_']).next().unwrap_or_default();
        if base.len() != 3 || !base.chars().all(|c| c.is_ascii_alphabetic()) {
            bail!("{key}: \"{entry}\" is not an ISO 639-2 code such as \"eng\" or \"deu\"");
        }
    }
    Ok(())
}

fn validate_audio(
    ctx: &str,
    mode: AudioMode,
    codec: Option<&str>,
    bitrate: Option<&Bitrate>,
) -> Result<()> {
    validate_bitrate_keys(ctx, bitrate)?;
    validate_bitrate_values(ctx, bitrate)?;
    if mode != AudioMode::Encode {
        return Ok(());
    }
    let Some(codec) = codec else {
        bail!("{ctx}: codec required when mode = encode");
    };
    if !output_is_lossless(codec) && bitrate.is_none() {
        bail!("{ctx}: bitrate required when mode = encode ({codec} is lossy)");
    }
    Ok(())
}

/// ffmpeg reads a bare `192` as 192 bit/s and encodes it without complaint, which is only
/// visible in the finished file.
fn validate_bitrate_values(ctx: &str, bitrate: Option<&Bitrate>) -> Result<()> {
    let values: Vec<&String> = match bitrate {
        None => return Ok(()),
        Some(Bitrate::Single(s)) => vec![s],
        Some(Bitrate::PerLayout(map)) => map.values().collect(),
    };
    for value in values {
        let bits = parse_bitrate(value).with_context(|| format!("{ctx}: bitrate \"{value}\""))?;
        if bits < 1000 {
            let hint = if value.trim().ends_with(|c: char| c.is_ascii_digit()) {
                format!("; write it as \"{value}k\" for kbit/s")
            } else {
                String::new()
            };
            bail!("{ctx}: bitrate \"{value}\" is {bits} bit/s{hint}");
        }
    }
    Ok(())
}

/// The forms ffmpeg's `-b:a` takes: a plain count of bits, or one with a k/M suffix.
pub(crate) fn parse_bitrate(value: &str) -> Result<u64> {
    let text = value.trim();
    let (digits, factor) = match text.as_bytes().last() {
        Some(b'k' | b'K') => (&text[..text.len() - 1], 1_000),
        Some(b'M') => (&text[..text.len() - 1], 1_000_000),
        Some(b'm') => bail!("a lowercase m is milli to ffmpeg; write M for megabits"),
        _ => (text, 1),
    };
    if !digits.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        bail!("not a number with an optional k or M suffix");
    }
    let number: f64 = digits
        .parse()
        .map_err(|_| anyhow::anyhow!("not a number with an optional k or M suffix"))?;
    if !number.is_finite() || number <= 0.0 {
        bail!("not a positive number");
    }
    Ok((number * factor as f64) as u64)
}

/// A plain table, so `deny_unknown_fields` cannot reach its keys.
fn validate_bitrate_keys(ctx: &str, bitrate: Option<&Bitrate>) -> Result<()> {
    let Some(Bitrate::PerLayout(map)) = bitrate else {
        return Ok(());
    };
    for key in map.keys() {
        let known = key == "default" || (0..=8).any(|c| layout_name(c) == key);
        if !known {
            bail!(
                "{ctx}: unknown bitrate layout \"{key}\"; \
                 expected one of mono, stereo, 3.0, quad, 5.0, 5.1, 6.1, 7.1, default"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_with_bit_depth(d: Option<u8>) -> Config {
        Config {
            encoder: Some(Encoder::SvtAv1),
            avet: AvetConfig {
                bit_depth: d,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn bit_depth_8_and_10_are_valid() {
        cfg_with_bit_depth(Some(8)).validate().unwrap();
        cfg_with_bit_depth(Some(10)).validate().unwrap();
        cfg_with_bit_depth(None).validate().unwrap();
    }

    #[test]
    fn svt_av1_essential_gets_10_bit_and_refuses_8() {
        let essential = |d| Config {
            encoder: Some(Encoder::SvtAv1Essential),
            ..cfg_with_bit_depth(d)
        };
        assert_eq!(essential(None).target_bit_depth(), Some(10));
        assert_eq!(essential(Some(10)).target_bit_depth(), Some(10));
        let err = essential(Some(8)).validate().unwrap_err().to_string();
        assert!(err.contains("svt-av1-essential"), "{err}");
        assert_eq!(cfg_with_bit_depth(None).target_bit_depth(), None);
        assert_eq!(cfg_with_bit_depth(Some(8)).target_bit_depth(), Some(8));
    }

    #[test]
    fn bit_depth_other_values_rejected() {
        for d in [0u8, 9, 12, 16] {
            let err = cfg_with_bit_depth(Some(d)).validate().unwrap_err();
            assert!(
                err.to_string().contains("bit_depth"),
                "expected bit_depth error for {d}, got: {err}"
            );
        }
    }

    fn audio(toml_str: &str) -> AudioConfig {
        toml::from_str(toml_str).expect("parse audio config")
    }

    #[test]
    fn video_mode_defaults_to_encode() {
        let c: Config = toml::from_str(r#"encoder = "svt-av1""#).unwrap();
        assert_eq!(c.avet.video, VideoMode::Encode);
        let c: Config = toml::from_str("encoder = \"svt-av1\"\n[avet]\nvideo = \"copy\"").unwrap();
        assert_eq!(c.avet.video, VideoMode::Copy);
    }

    #[test]
    fn bitrate_parses_single_and_per_layout() {
        let a = audio(r#"bitrate = "192k""#);
        assert!(matches!(a.bitrate, Some(Bitrate::Single(ref s)) if s == "192k"));

        let a = audio(r#"bitrate = { stereo = "192k", "5.1" = "320k" }"#);
        assert!(matches!(a.bitrate, Some(Bitrate::PerLayout(_))));
    }

    #[test]
    fn layout_name_maps_channel_counts() {
        assert_eq!(layout_name(1), "mono");
        assert_eq!(layout_name(2), "stereo");
        assert_eq!(layout_name(6), "5.1");
        assert_eq!(layout_name(8), "7.1");
        assert_eq!(layout_name(16), "7.1");
    }

    #[test]
    fn bitrate_follows_the_layout_that_is_written_not_the_source() {
        let b = Bitrate::PerLayout(HashMap::from([
            ("3.0".into(), "128k".into()),
            ("5.1".into(), "320k".into()),
        ]));
        assert_eq!(b.resolve(Some(3)), Some("128k"));
        assert_eq!(b.resolve_layout("5.1"), Some("320k"));
        assert_eq!(b.resolve_layout("6.1"), None);
    }

    #[test]
    fn bitrate_resolve_by_channels_with_default() {
        let b = Bitrate::PerLayout(HashMap::from([
            ("stereo".into(), "192k".into()),
            ("5.1".into(), "320k".into()),
            ("default".into(), "256k".into()),
        ]));
        assert_eq!(b.resolve(Some(2)), Some("192k"));
        assert_eq!(b.resolve(Some(6)), Some("320k"));
        assert_eq!(b.resolve(Some(8)), Some("256k")); // falls back to default
        assert_eq!(b.resolve(None), Some("256k"));

        let single = Bitrate::Single("128k".into());
        assert_eq!(single.resolve(Some(6)), Some("128k"));
    }

    #[test]
    fn output_lossless_classification() {
        assert!(output_is_lossless("truehd"));
        assert!(output_is_lossless("flac"));
        assert!(output_is_lossless("pcm_s24le"));
        assert!(!output_is_lossless("libopus"));
        assert!(!output_is_lossless("aac"));
    }

    #[test]
    fn flac_encode_needs_no_bitrate_but_opus_does() {
        validate_audio("audio", AudioMode::Encode, Some("flac"), None).unwrap();
        assert!(validate_audio("audio", AudioMode::Encode, Some("libopus"), None).is_err());
        assert!(validate_audio("audio", AudioMode::Encode, None, None).is_err());
    }

    #[test]
    fn resolve_precedence_and_inheritance() {
        let cfg = audio(
            r#"
            mode    = "encode"
            codec   = "libopus"
            bitrate = "192k"
            [lossless]
            codec   = "flac"
            [codec_rules]
            opus = { mode = "copy" }
            "#,
        );
        assert_eq!(cfg.resolve("opus", "Opus", false).mode, AudioMode::Copy);
        // lossless override keeps inherited mode + bitrate
        let r = cfg.resolve("truehd", "Dolby TrueHD", true);
        assert_eq!(r.mode, AudioMode::Encode);
        assert_eq!(r.codec, Some("flac"));
        let r = cfg.resolve("eac3", "Dolby Digital Plus", false);
        assert_eq!(r.codec, Some("libopus"));
        assert!(matches!(r.bitrate, Some(Bitrate::Single(s)) if s == "192k"));
    }

    #[test]
    fn a_format_rule_wins_over_its_codec_rule_and_leaves_other_formats_to_it() {
        let cfg = audio(
            r#"
            mode    = "encode"
            codec   = "libopus"
            bitrate = "192k"
            [lossless]
            codec   = "flac"
            [codec_rules]
            eac3                       = { codec = "aac" }
            "Dolby Digital Plus Atmos" = { mode = "copy" }
            "Dolby TrueHD Atmos"       = { mode = "copy" }
            "DTS:X"                    = { mode = "copy" }
            "#,
        );
        assert_eq!(
            cfg.resolve("eac3", "Dolby Digital Plus Atmos", false).mode,
            AudioMode::Copy
        );
        let plain = cfg.resolve("eac3", "Dolby Digital Plus", false);
        assert_eq!((plain.mode, plain.codec), (AudioMode::Encode, Some("aac")));
        assert_eq!(
            cfg.resolve("truehd", "Dolby TrueHD Atmos", true).mode,
            AudioMode::Copy
        );
        assert_eq!(cfg.resolve("dts", "DTS:X", true).mode, AudioMode::Copy);
        let master = cfg.resolve("dts", "DTS-HD Master Audio", true);
        assert_eq!(
            (master.mode, master.codec),
            (AudioMode::Encode, Some("flac"))
        );
    }

    #[test]
    fn override_options_replace_those_of_audio_and_empty_ones_inherit_them() {
        let level = |r: ResolvedAudio<'_>| {
            r.options
                .get("compression_level")
                .and_then(toml::Value::as_integer)
        };
        let cfg = audio(
            r#"
            mode    = "encode"
            codec   = "libopus"
            bitrate = "192k"
            options = { compression_level = 5 }
            [lossless]
            codec   = "flac"
            options = { compression_level = 12 }
            [codec_rules]
            ac3  = { codec = "aac", options = { cutoff = 18000 } }
            eac3 = { codec = "aac" }
            "#,
        );
        assert_eq!(level(cfg.resolve("truehd", "Dolby TrueHD", true)), Some(12));
        let rule = cfg.resolve("ac3", "Dolby Digital", false);
        assert_eq!(
            rule.options.get("cutoff").and_then(toml::Value::as_integer),
            Some(18000)
        );
        assert_eq!(level(rule), None);
        assert_eq!(
            level(cfg.resolve("eac3", "Dolby Digital Plus", false)),
            Some(5)
        );
        assert_eq!(level(cfg.resolve("aac", "AAC", false)), Some(5));

        let cfg = audio(
            r#"
            options = { compression_level = 5 }
            [lossless]
            codec   = "flac"
            "#,
        );
        assert_eq!(level(cfg.resolve("truehd", "Dolby TrueHD", true)), Some(5));
    }

    #[test]
    fn target_quality_defaults_and_valid() {
        let c: Config =
            toml::from_str("encoder = \"svt-av1\"\n[target_quality]\njod = 9.5").unwrap();
        c.validate().unwrap();
        let tq = c.target_quality.unwrap();
        assert_eq!(
            (
                tq.min_crf,
                tq.max_crf,
                tq.min_probes,
                tq.max_probes,
                tq.probe_preset
            ),
            (1, 70, 2, 7, 13)
        );
        assert_eq!((tq.tolerance, tq.max_encoded_percent), (0.05, 90.0));
        assert_eq!((tq.max_cambi, tq.max_cambi_diff), (None, None));

        let c = Config::from_str_for_test(
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_cambi = 5\nmax_cambi_diff = 1.5",
    )
    .unwrap();
        let tq = c.target_quality.unwrap();
        assert_eq!((tq.max_cambi, tq.max_cambi_diff), (Some(5.0), Some(1.5)));
    }

    #[test]
    fn target_quality_rejects_bad_values() {
        let bad = [
            "encoder = \"svt-av1\"\n[target_quality]\njod = 0",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 11",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_crf = 40\nmax_crf = 30",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_crf = 0",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_crf = 71",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_probes = 1",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_probes = 5\nmax_probes = 3",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nprobe_preset = 14",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_encoded_percent = 0",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_cambi = -1",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmax_cambi_diff = -0.5",
            "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\ntolerance = -0.1",
        ];
        for t in bad {
            let c: Config = toml::from_str(t).unwrap();
            assert!(c.validate().is_err(), "should reject:\n{t}");
        }
    }

    #[test]
    fn a_misspelled_enum_value_is_refused_instead_of_falling_back_to_the_default() {
        for t in [
            "encoder = \"x264\"",
            "encoder = \"svt-av1\"\n[avet]\nvideo = \"kopie\"",
            "encoder = \"svt-av1\"\n[subtitles]\nmode = \"remove\"",
            "encoder = \"svt-av1\"\n[audio]\nmode = \"transcode\"",
            "encoder = \"svt-av1\"\n[scene_detection]\nspeed = \"slow\"",
        ] {
            assert!(Config::from_str_for_test(t).is_err(), "should reject:\n{t}");
        }
    }

    #[test]
    fn a_lossless_override_onto_a_lossy_codec_still_needs_its_bitrate() {
        let profile = |body: &str| format!("encoder = \"svt-av1\"\n[audio.lossless]\n{body}");
        let err = Config::from_str_for_test(&profile("mode = \"encode\"\ncodec = \"libopus\""))
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("audio.lossless"),
            "got: {err:#}"
        );

        Config::from_str_for_test(&profile("mode = \"encode\"\ncodec = \"flac\"")).unwrap();
        Config::from_str_for_test(&profile(
            "mode = \"encode\"\ncodec = \"libopus\"\nbitrate = \"256k\"",
        ))
        .unwrap();
    }

    #[test]
    fn target_quality_requires_encode_video() {
        let c: Config = toml::from_str(
            "encoder = \"svt-av1\"\n[avet]\nvideo = \"copy\"\n[target_quality]\njod = 9.5",
        )
        .unwrap();
        assert!(c.validate().is_err());
    }

    #[test]
    fn a_scaled_encode_takes_a_quality_target() {
        Config::from_str_for_test(
            "encoder = \"svt-av1\"\n[avet]\nscale = 1080\n[target_quality]\njod = 9.5",
        )
        .unwrap();
    }

    #[test]
    fn language_whitelist_matches_both_iso_639_2_spellings() {
        // Matroska tends to carry the bibliographic code, configs the terminological one.
        assert!(language_matches("deu", "ger"));
        assert!(language_matches("ger", "deu"));
        assert!(language_matches("fra", "fre"));
        assert!(language_matches("zho", "chi"));
        assert!(language_matches("deu", "deu"));
        assert!(!language_matches("deu", "eng"));
        // Arabic and Armenian share a two-letter prefix; a prefix match would confuse them.
        assert!(!language_matches("ara", "arm"));
    }

    #[test]
    fn language_whitelist_ignores_case_and_region_suffix() {
        assert!(language_matches("POR", "por-BR"));
        assert!(language_matches("pt", "pt-BR"));
        assert!(language_matches("por", "por"));
        assert!(language_matches(" eng ", "eng"));
        assert!(!language_matches("por", "spa"));
        assert!(language_matches("por-BR", "por"));
        assert!(language_matches("por_BR", "por-PT"));
        assert!(language_matches("deu-DE", "ger"));
        // Same code set on both sides, subtag or not.
        assert!(!language_matches("por", "pt-BR"));
        assert!(!language_matches("de-DE", "ger"));
        assert!(!language_matches("", "eng"));
    }

    #[test]
    fn scene_detection_values_are_checked_before_the_encode_starts() {
        let bad = |toml: &str| Config::from_str_for_test(toml).unwrap_err().to_string();
        let sd = |body: &str| format!("encoder = \"svt-av1\"\n[scene_detection]\n{body}");
        assert!(bad(&sd("min_scene_len = 0")).contains("min_scene_len"));
        assert!(bad(&sd("extra_split = 1")).contains("extra_split"));
        assert!(bad(&sd("downscale_height = 0")).contains("downscale_height"));

        Config::from_str_for_test(&sd("extra_split = 240\ndownscale_height = 720")).unwrap();
    }

    #[test]
    fn a_low_frame_rate_does_not_turn_extra_split_sec_into_single_frame_chunks() {
        let cfg = SceneDetectionConfig {
            extra_split_sec: 1,
            ..Default::default()
        };
        assert_eq!(cfg.effective_extra_split_frames(1.0), Some(24));
        assert_eq!(cfg.effective_extra_split_frames(24.0), Some(24));
        assert_eq!(cfg.effective_extra_split_frames(60.0), Some(60));

        let off = SceneDetectionConfig {
            extra_split_sec: 0,
            ..Default::default()
        };
        assert_eq!(off.effective_extra_split_frames(24.0), None);
    }

    #[test]
    fn extra_split_sec_is_off_below_half_a_frame_and_on_from_half_a_frame() {
        let cfg = SceneDetectionConfig {
            extra_split_sec: 1,
            ..Default::default()
        };
        assert_eq!(cfg.effective_extra_split_frames(0.49), None);
        assert_eq!(cfg.effective_extra_split_frames(0.5), Some(24));
    }

    #[test]
    fn non_finite_target_quality_values_are_rejected() {
        let bad = |toml: &str| Config::from_str_for_test(toml).unwrap_err().to_string();
        let base = "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\n";
        assert!(bad(&format!("{base}max_encoded_percent = nan")).contains("max_encoded_percent"));
        assert!(bad(&format!("{base}max_encoded_percent = inf")).contains("max_encoded_percent"));
        assert!(bad(&format!("{base}tolerance = nan")).contains("tolerance"));
        assert!(bad(&format!("{base}max_cambi = nan")).contains("max_cambi"));
        assert!(bad(&format!("{base}max_cambi_diff = inf")).contains("max_cambi_diff"));
    }

    #[test]
    fn unknown_bitrate_layout_keys_are_rejected() {
        let toml = "encoder = \"svt-av1\"\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\n\
                    bitrate = { stereo = \"192k\", \"5,1\" = \"320k\" }";
        let err = Config::from_str_for_test(toml).unwrap_err().to_string();
        assert!(err.contains("5,1"), "got: {err}");

        Config::from_str_for_test(
            "encoder = \"svt-av1\"\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\n\
             bitrate = { stereo = \"192k\", \"5.1\" = \"320k\", default = \"128k\" }",
        )
        .unwrap();
    }

    #[test]
    fn a_layout_missing_from_the_bitrate_table_takes_its_default() {
        let table = Bitrate::PerLayout(HashMap::from([
            ("stereo".to_string(), "192k".to_string()),
            ("default".to_string(), "128k".to_string()),
        ]));
        assert_eq!(table.resolve_layout("stereo"), Some("192k"));
        assert_eq!(table.resolve_layout("mono"), Some("128k"));
        assert_eq!(table.resolve(Some(2)), Some("192k"));
        assert_eq!(table.resolve(Some(1)), Some("128k"));
        assert_eq!(table.resolve(None), Some("128k"));

        let without_default =
            Bitrate::PerLayout(HashMap::from([("stereo".to_string(), "192k".to_string())]));
        assert_eq!(without_default.resolve_layout("5.1"), None);
    }

    #[test]
    fn a_bitrate_missing_its_k_is_rejected_before_anything_is_encoded() {
        let profile = |bitrate: &str| {
            format!(
                "encoder = \"svt-av1\"\n[audio]\nmode = \"encode\"\ncodec = \"libopus\"\nbitrate = {bitrate}"
            )
        };

        for good in [
            "\"192k\"",
            "\"192000\"",
            "\"1M\"",
            "{ stereo = \"192k\", default = \"320k\" }",
        ] {
            Config::from_str_for_test(&profile(good)).unwrap_or_else(|e| panic!("{good}: {e:#}"));
        }

        // ffmpeg encodes this at 192 bit/s and reports success.
        let err = Config::from_str_for_test(&profile("\"192\""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("192 bit/s"), "got: {err}");

        let err = Config::from_str_for_test(&profile("\"loud\""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("loud"), "got: {err}");

        let err = Config::from_str_for_test(&profile("{ stereo = \"128\" }"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("128 bit/s"), "got: {err}");

        let err = format!(
            "{:#}",
            Config::from_str_for_test(&profile("\"1m\"")).unwrap_err()
        );
        assert!(err.contains("write M"), "got: {err}");
    }

    #[test]
    fn a_language_whitelist_takes_iso_639_2_codes_only() {
        let profile = |section: &str, list: &str| {
            format!("encoder = \"svt-av1\"\n[{section}]\nlanguage_whitelist = {list}\n")
        };
        for good in ["[\"eng\", \"ger\"]", "[\" deu \", \"por-BR\"]", "[]"] {
            Config::from_str_for_test(&profile("audio", good))
                .unwrap_or_else(|e| panic!("{good}: {e:#}"));
        }
        for (section, bad) in [
            ("audio", "[\"en\"]"),
            ("subtitles", "[\"eng\", \"de-DE\"]"),
            ("audio", "[\"\"]"),
            ("subtitles", "[\"english\"]"),
        ] {
            let err = Config::from_str_for_test(&profile(section, bad))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(&format!("{section}.language_whitelist")),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn a_title_template_takes_only_the_placeholders_of_its_table() {
        let profile = |section: &str, template: &str| {
            format!("encoder = \"svt-av1\"\n[{section}]\ntitle = {template:?}\n")
        };
        for (section, good) in [
            ("audio", "{format} {channels} ({codec})"),
            ("audio", "{title} ({codec}, {flags})"),
            ("subtitles", "{format} ({flags})"),
            ("subtitles", ""),
        ] {
            Config::from_str_for_test(&profile(section, good))
                .unwrap_or_else(|e| panic!("{good}: {e:#}"));
        }
        for (section, bad) in [
            ("audio", "{format} {language}"),
            ("audio", "{format"),
            ("subtitles", "{codec}"),
            ("subtitles", "{format}}"),
        ] {
            let err = Config::from_str_for_test(&profile(section, bad))
                .unwrap_err()
                .to_string();
            assert!(err.contains(&format!("{section}.title")), "{bad}: {err}");
        }
    }

    #[test]
    fn und_counts_as_untagged_not_as_a_language() {
        let wl = vec!["eng".to_string()];
        assert!(language_selected(&wl, None));
        assert!(language_selected(&wl, Some("und")));
        assert!(language_selected(&wl, Some("UND")));
        assert!(language_selected(&wl, Some("")));
        assert!(language_selected(&wl, Some("eng")));
        assert!(!language_selected(&wl, Some("ger")));
        assert!(language_selected(&[], Some("ger")));
    }

    #[test]
    fn the_lists_and_limits_take_only_their_own_words() {
        let parse =
            |text: &str| Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n{text}"));
        let config = parse(
            "[avet]\ncopy_codecs = [\"av1\", \"mpeg2video\"]\nnotify = [\"queue\"]\n\
             [audio]\nmax_channels = \"5.1\"\nleave_out = [\"commentary\", \"audio-description\"]\n\
             [audio.lossless]\nmax_channels = \"7.1\"\n\
             [audio.codec_rules]\ndts = { codec = \"aac\" }\n\
             [subtitles]\nleave_out = [\"commentary\"]\n",
        )
        .unwrap();
        let names: Vec<_> = config.avet.copy_codecs.iter().map(|c| c.name()).collect();
        assert_eq!(names, ["av1", "mpeg2video"]);
        assert_eq!(config.avet.notify, [Notify::Queue]);
        assert_eq!(config.audio.leave_out.len(), 2);
        let max = |codec, lossless| config.audio.resolve(codec, "", lossless).max_channels;
        assert_eq!(max("ac3", false), Some(MaxChannels::Surround51));
        assert_eq!(max("flac", true), Some(MaxChannels::Surround71));
        assert_eq!(max("dts", false), Some(MaxChannels::Surround51));

        let default = parse("").unwrap();
        assert!(default.avet.copy_codecs.is_empty());
        assert_eq!(default.avet.notify, [Notify::Done, Notify::Failed]);

        for wrong in [
            "[avet]\ncopy_codecs = [\"h265\"]\n",
            "[avet]\nnotify = [\"all\"]\n",
            "[audio]\nmax_channels = \"2.0\"\n",
            "[encoder_params]\nskip = 10\n",
            "[audio]\nleave_out = [\"dub\"]\n",
            "[subtitles]\nleave_out = [\"audio-description\"]\n",
        ] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
        let error = format!("{:#}", parse("[audio]\nmax_channels = 5.1\n").unwrap_err());
        assert!(error.contains("in quotes (got 5.1)"), "{error}");
    }

    #[test]
    fn notify_is_read_from_a_profile_with_an_error_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("encode.toml");
        let notify = |text: &str| {
            std::fs::write(&path, text).unwrap();
            Config::notify(&path)
        };
        assert_eq!(notify("[avet]\nnotify = []\nscale = 5\ncorp = 1\n"), []);
        assert_eq!(notify("[avet]\nnotify = [\"queue\"]\n"), [Notify::Queue]);
        for other in ["[avet]\n", "[avet\n", "[avet]\nnotify = 1\n"] {
            assert_eq!(notify(other), AvetConfig::default().notify, "{other}");
        }
    }

    #[test]
    fn scale_below_the_minimum_is_rejected() {
        for bad in [0u32, 1, 63] {
            let c: Config =
                toml::from_str(&format!("encoder = \"svt-av1\"\n[avet]\nscale = {bad}\n")).unwrap();
            assert!(c.validate().is_err(), "scale = {bad} should be rejected");
        }
        let c: Config = toml::from_str("encoder = \"svt-av1\"\n[avet]\nscale = 720\n").unwrap();
        assert!(c.validate().is_ok());
    }

    #[test]
    fn an_integer_key_takes_a_float_without_a_fraction() {
        let c = Config::from_str_for_test(
            "encoder = \"svt-av1\"\n[avet]\nscale = 1080.0\nbit_depth = 10.0\n\
         [scene_detection]\nextra_split_sec = 5.0\n[encoder_params]\ncolor-primaries = 9.0\n",
        )
        .unwrap();
        assert_eq!(c.avet.scale, Some(1080));
        assert_eq!(c.avet.bit_depth, Some(10));
        assert_eq!(c.scene_detection.extra_split_sec, 5);
        let c = Config::from_str_for_test(
        "encoder = \"svt-av1\"\n[target_quality]\njod = 9.5\nmin_crf = 10.0\nprobe_preset = 4.0\n",
    )
    .unwrap();
        let tq = c.target_quality.unwrap();
        assert_eq!((tq.min_crf, tq.probe_preset), (10, 4));
    }

    #[test]
    fn an_integer_key_refuses_a_fraction_and_a_value_past_its_type() {
        for bad in [
            "[avet]\nscale = 1080.5",
            "[avet]\nscale = 4294967296",
            "[avet]\nscale = 4294967296.0",
            "[avet]\nscale = \"1080\"",
            "[avet]\nbit_depth = 266.0",
            "[scene_detection]\nextra_split_sec = -1.0",
            "[scene_detection]\nextra_split_sec = inf",
            "[encoder_params]\ncolor-primaries = 9.5",
        ] {
            assert!(
                Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n{bad}\n")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn unknown_keys_are_rejected_rather_than_ignored() {
        assert!(
            toml::from_str::<Config>("encoder = \"svt-av1\"\n[target_qualtiy]\njod = 9.5\n")
                .is_err()
        );
    }

    #[test]
    fn every_table_refuses_a_key_it_does_not_have() {
        for table in [
            "avet",
            "audio",
            "audio.lossless",
            "audio.codec_rules.opus",
            "subtitles",
            "scene_detection",
            "target_quality",
        ] {
            let err = toml::from_str::<Config>(&format!(
                "encoder = \"svt-av1\"\n[{table}]\nmisspelled = 1\n"
            ))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
            assert!(
                err.contains("unknown field `misspelled`"),
                "[{table}] took an unknown key: {err}"
            );
        }
    }

    #[test]
    fn target_quality_refuses_a_bitrate_target() {
        let tq = |params: &str| {
            format!(
                "encoder = \"svt-av1\"\n[encoder_params]\n{params}\n[target_quality]\njod = 9.5\n"
            )
        };
        Config::from_str_for_test(&tq("rc = 0\npreset = 6")).unwrap();
        for bad in [
            "rc = 1",
            "tbr = 3000",
            "rc = \"2\"",
            "cqp = 50",
            "quality = \"high\"",
            "zones = \"0,100,20\"",
        ] {
            let err = Config::from_str_for_test(&tq(bad)).unwrap_err().to_string();
            assert!(
                err.contains("rc, tbr, cqp, quality or zones"),
                "{bad}: {err}"
            );
        }
        Config::from_str_for_test("encoder = \"svt-av1\"\n[encoder_params]\ncqp = 50\n").unwrap();
    }

    #[test]
    fn restored_film_grain_refuses_the_encoders_own() {
        let restored = |params: &str| {
            format!(
                "encoder = \"svt-av1\"\n[encoder_params]\n{params}\n[avet]\nfilm_grain = true\n"
            )
        };
        assert!(
            Config::from_str_for_test(&restored("film-grain = 0\nnoise = 0"))
                .unwrap()
                .avet
                .film_grain
        );
        for (key, value) in [
            ("film-grain", "8"),
            ("film-grain", "-1"),
            ("fgs-table", "\"grain.tbl\""),
            ("noise", "20"),
            ("photon-noise", "400"),
        ] {
            let err = Config::from_str_for_test(&restored(&format!("{key} = {value}")))
                .unwrap_err()
                .to_string();
            assert!(err.contains(&format!("encoder_params.{key}")), "{err}");
        }
        Config::from_str_for_test("encoder = \"svt-av1\"\n[encoder_params]\nfilm-grain = 8\n")
            .unwrap();
    }

    #[test]
    fn quantizer_offsets_only_svt_av1_hdr_can_write_are_refused_for_the_others() {
        let check = |encoder: &str, params: &str| {
            Config::from_str_for_test(&format!(
                "encoder = \"{encoder}\"\n[encoder_params]\n{params}\n"
            ))
            .map_err(|e| e.to_string())
        };
        let equal = "chroma-u-ac-qindex-offset = -5\nchroma-v-ac-qindex-offset = -5";
        let different = [
            "chroma-u-ac-qindex-offset = -5\nchroma-v-ac-qindex-offset = 7",
            "chroma-u-ac-qindex-offset = -5",
            "chroma-v-ac-qindex-offset = 7",
            "chroma-u-dc-qindex-offset = -5",
            "chroma-v-dc-qindex-offset = 7",
            "luma-y-dc-qindex-offset = -1",
        ];
        for encoder in ["svt-av1", "svt-av1-essential"] {
            check(encoder, equal).unwrap();
            check(encoder, "luma-y-dc-qindex-offset = 0").unwrap();
            check(encoder, "chroma-u-dc-qindex-offset = 0").unwrap();
            for params in different {
                let err = check(encoder, params).unwrap_err();
                assert!(err.contains("qindex-offset"), "{encoder}, {params}: {err}");
            }
        }
        for params in different {
            check("svt-av1-hdr", params).unwrap();
        }
    }

    #[test]
    fn target_quality_refuses_film_grain_denoising() {
        let tq = |params: &str| {
            format!(
                "encoder = \"svt-av1\"\n[encoder_params]\n{params}\n[target_quality]\njod = 9.5\n"
            )
        };
        Config::from_str_for_test(&tq("film-grain = 10\nfilm-grain-denoise = 0")).unwrap();
        for bad in [
            "film-grain-denoise = 1",
            "film-grain-denoise = true",
            "film-grain-denoise = \"1\"",
        ] {
            let err = Config::from_str_for_test(&tq(bad)).unwrap_err().to_string();
            assert!(err.contains("film-grain-denoise"), "{bad}: {err}");
        }
        Config::from_str_for_test(
            "encoder = \"svt-av1\"\n[encoder_params]\nfilm-grain-denoise = 1\n",
        )
        .unwrap();
    }

    #[test]
    fn target_quality_refuses_a_color_description_the_source_does_not_have() {
        let tq = |params: &str| {
            format!(
                "encoder = \"svt-av1\"\n[encoder_params]\n{params}\n[target_quality]\njod = 9.5\n"
            )
        };
        Config::from_str_for_test(&tq("chroma-sample-position = 1")).unwrap();
        for key in [
            "color-primaries",
            "transfer-characteristics",
            "matrix-coefficients",
            "color-range",
        ] {
            let err = Config::from_str_for_test(&tq(&format!("{key} = 1")))
                .unwrap_err()
                .to_string();
            assert!(err.contains(key), "{key}: {err}");
            Config::from_str_for_test(&format!(
                "encoder = \"svt-av1\"\n[encoder_params]\n{key} = 1\n"
            ))
            .unwrap();
        }
    }

    #[test]
    fn a_color_key_has_to_be_its_numeric_code() {
        let param = |kv: &str| {
            Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[encoder_params]\n{kv}\n"))
        };
        for good in [
            "color-primaries = 9",
            "transfer-characteristics = \"16\"",
            "matrix-coefficients = 9",
            "color-range = 1",
            "chroma-sample-position = 2",
        ] {
            param(good).unwrap_or_else(|e| panic!("{good}: {e:#}"));
        }
        for (key, bad) in [
            ("color-primaries", "\"bt2020\""),
            ("transfer-characteristics", "\"smpte2084\""),
            ("matrix-coefficients", "\"bt2020-ncl\""),
            ("color-range", "\"full\""),
            ("chroma-sample-position", "\"left\""),
        ] {
            let err = param(&format!("{key} = {bad}")).unwrap_err().to_string();
            assert!(
                err.contains(&format!("encoder_params.{key}")),
                "{key}: {err}"
            );
        }
    }

    #[test]
    fn a_refused_color_key_names_codes_that_key_takes() {
        for (key, codes) in [
            ("color-primaries", &[9][..]),
            ("transfer-characteristics", &[16]),
            ("matrix-coefficients", &[9]),
            ("color-range", &[0, 1]),
            ("chroma-sample-position", &[1, 2]),
        ] {
            let err = Config::from_str_for_test(&format!(
                "encoder = \"svt-av1\"\n[encoder_params]\n{key} = -1\n"
            ))
            .unwrap_err()
            .to_string();
            let example = err
                .split_once("such as ")
                .and_then(|(_, rest)| rest.split_once(" (got"))
                .unwrap()
                .0;
            let named: Vec<u32> = example
                .split_whitespace()
                .filter(|word| word.chars().all(|c| c.is_ascii_digit()))
                .map(|word| word.parse().unwrap())
                .collect();
            assert_eq!(named, codes, "{key}: {err}");
        }
    }

    #[test]
    fn a_crf_has_to_be_a_number() {
        let crf = |value: &str| {
            Config::from_str_for_test(&format!(
                "encoder = \"svt-av1\"\n[encoder_params]\ncrf = {value}\n"
            ))
        };
        for good in ["30", "27.5", "\"30\""] {
            crf(good).unwrap();
        }
        for bad in ["nan", "inf", "\"thirty\"", "true"] {
            let err = crf(bad).unwrap_err().to_string();
            assert!(err.contains("encoder_params.crf"), "{bad}: {err}");
        }
    }

    #[test]
    fn every_documented_value_of_an_enum_key_is_accepted() {
        for t in [
            "encoder = \"svt-av1-hdr\"",
            "encoder = \"svt-av1-essential\"",
            "[avet]\nvideo = \"copy\"",
            "encoder = \"svt-av1\"\n[subtitles]\nmode = \"strip\"",
            "encoder = \"svt-av1\"\n[scene_detection]\nspeed = \"fast\"",
            "encoder = \"svt-av1\"\n[audio]\nmode = \"encode\"\ncodec = \"flac\"",
        ] {
            Config::from_str_for_test(t).unwrap_or_else(|e| panic!("should accept:\n{t}\n{e:#}"));
        }
    }

    #[test]
    fn strip_takes_title_tags_and_attachments_as_a_list() {
        let avet = |body: &str| {
            Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[avet]\n{body}\n"))
        };
        let config = avet("strip = [\"title\", \"tags\", \"attachments\"]").unwrap();
        assert_eq!(
            config.avet.strip,
            [Strip::Title, Strip::Tags, Strip::Attachments]
        );
        assert!(avet("strip = []").unwrap().avet.strip.is_empty());
        assert!(avet("strip = [\"chapters\"]").is_err());
        assert!(avet("strip = \"title\"").is_err());
    }

    #[test]
    fn switches_and_tables_take_only_their_own_type() {
        let avet = |body: &str| {
            Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[avet]\n{body}\n"))
        };
        for key in ["crop", "keyint", "keep_temp"] {
            avet(&format!("{key} = true")).unwrap();
            assert!(avet(&format!("{key} = \"yes\"")).is_err(), "{key}");
        }

        let audio = |body: &str| {
            Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[audio]\n{body}\n"))
        };
        audio("options = { compression_level = 12 }").unwrap();
        assert!(audio("options = \"compression_level=12\"").is_err());

        let subtitles = |body: &str| {
            Config::from_str_for_test(&format!("encoder = \"svt-av1\"\n[subtitles]\n{body}\n"))
        };
        subtitles("language_whitelist = [\"eng\", \"ger\"]").unwrap();
        assert!(subtitles("language_whitelist = [\"en\"]").is_err());

        let sd = |body: &str| {
            Config::from_str_for_test(&format!(
                "encoder = \"svt-av1\"\n[scene_detection]\n{body}\n"
            ))
        };
        sd("extra_split_sec = 0").unwrap();
        assert!(sd("extra_split_sec = -1").is_err());
    }

    #[test]
    fn dv_is_on_unless_turned_off() {
        let dv = |profile: &str| Config::from_str_for_test(profile).unwrap().avet.dv;
        assert!(dv("encoder = \"svt-av1\"\n"));
        assert!(dv("encoder = \"svt-av1\"\n[avet]\ncrop = true\n"));
        assert!(!dv("encoder = \"svt-av1\"\n[avet]\ndv = false\n"));
        assert!(Config::from_str_for_test("encoder = \"svt-av1\"\n[avet]\nhdr = true\n").is_err());
    }

    #[test]
    fn missing_jod_is_named_as_missing() {
        let c: Config =
            toml::from_str("encoder = \"svt-av1\"\n[target_quality]\nmin_crf = 10\n").unwrap();
        let err = c.validate().unwrap_err().to_string();
        assert!(err.contains("jod is required"), "got: {err}");

        let err = Config::from_str_for_test("encoder = \"svt-av1\"\n[target_quality]\njod = 0\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("must be above 0 and below 10 (got 0)"),
            "got: {err}"
        );
    }

    #[test]
    fn a_jod_set_to_nan_is_reported_as_out_of_range_not_as_missing() {
        let profile =
            |value: &str| format!("encoder = \"svt-av1\"\n[target_quality]\njod = {value}\n");
        for value in ["nan", "+nan", "-nan"] {
            let err = format!(
                "{:#}",
                Config::from_str_for_test(&profile(value)).unwrap_err()
            );
            assert!(
                err.contains("target_quality.jod must be above 0 and below 10 (got nan)"),
                "{value}: {err}"
            );
            assert!(!err.contains("is required"), "{value}: {err}");
        }
        for value in ["inf", "-inf", "0", "10"] {
            assert!(
                Config::from_str_for_test(&profile(value)).is_err(),
                "{value}"
            );
        }
        for value in ["9", "9.5", "0.01", "9.99"] {
            Config::from_str_for_test(&profile(value)).unwrap_or_else(|e| panic!("{value}: {e:#}"));
        }
    }

    #[test]
    fn target_quality_accepts_its_boundary_values() {
        let tq =
            |body: &str| format!("encoder = \"svt-av1\"\n[target_quality]\njod = 9.99\n{body}");
        for body in [
            "min_crf = 69\nmax_crf = 70",
            "min_probes = 2\nmax_probes = 2",
            "tolerance = 0",
            "probe_preset = 0",
            "max_encoded_percent = 250",
            "max_cambi = 0\nmax_cambi_diff = 0",
        ] {
            Config::from_str_for_test(&tq(body)).unwrap_or_else(|e| panic!("{body}: {e:#}"));
        }
        Config::from_str_for_test(
            "encoder = \"svt-av1\"\n[scene_detection]\nmin_scene_len = 1\nextra_split = 24\n",
        )
        .unwrap();
    }

    #[test]
    fn a_bitrate_of_the_wrong_type_says_what_is_expected() {
        let err = format!(
            "{:#}",
            Config::from_str_for_test("encoder = \"svt-av1\"\n[audio]\nbitrate = 192\n")
                .unwrap_err()
        );
        assert!(err.contains("a bitrate such as"), "got: {err}");

        // Only a bare number is missing its k.
        let err = Config::from_str_for_test("encoder = \"svt-av1\"\n[audio]\nbitrate = \"0.5k\"\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("500 bit/s") && !err.contains("0.5kk"),
            "got: {err}"
        );
    }

    #[test]
    fn target_quality_keeps_one_superblock_size() {
        let bounds = |encoder: &str, params: &str, bounds: &str| {
            let tq = Config::from_str_for_test(&format!(
            "encoder = \"{encoder}\"\n[encoder_params]\n{params}\n[target_quality]\njod = 9.5\n{bounds}\n"
        ))
        .unwrap()
        .target_quality
        .unwrap();
            (tq.min_crf, tq.max_crf)
        };
        let max_crf = |encoder: &str, params: &str, set: &str| bounds(encoder, params, set).1;
        assert_eq!(bounds("svt-av1", "preset = 4", "min_crf = 57"), (58, 70));
        assert_eq!(max_crf("svt-av1", "preset = 5", ""), 57);
        assert_eq!(max_crf("svt-av1", "preset = 4", "max_crf = 50"), 50);
        assert_eq!(max_crf("svt-av1", "preset = 4", "min_crf = 60"), 70);
        assert_eq!(max_crf("svt-av1", "preset = 6", ""), 70);
        assert_eq!(max_crf("svt-av1", "", ""), 70);
        let boost = "preset = 4\nenable-variance-boost = ";
        assert_eq!(max_crf("svt-av1", &format!("{boost}1"), ""), 70);
        assert_eq!(max_crf("svt-av1-hdr", "preset = 4", ""), 70);
        assert_eq!(max_crf("svt-av1-hdr", &format!("{boost}0"), ""), 57);
        assert_eq!(max_crf("svt-av1-essential", "preset = 4", ""), 70);
    }
}
