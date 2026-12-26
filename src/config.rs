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
        }
    }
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
    #[cfg_attr(test, schemars(regex(pattern = SUBTITLE_TITLE)))]
    pub title: Option<String>,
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
    #[serde(default)]
    #[cfg_attr(test, schemars(with = "HashMap::<String, serde_json::Value>"))]
    pub options: HashMap<String, toml::Value>,
    #[serde(default)]
    #[cfg_attr(test, schemars(inner(regex(pattern = LANGUAGE_CODE))))]
    pub language_whitelist: Vec<String>,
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
            options: &self.options,
        }
    }

    fn overlay<'a>(&'a self, ov: &'a AudioProfile) -> ResolvedAudio<'a> {
        ResolvedAudio {
            mode: ov.mode.unwrap_or(self.mode),
            codec: ov.codec.as_deref().or(self.codec.as_deref()),
            bitrate: ov.bitrate.as_ref().or(self.bitrate.as_ref()),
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
mod tests;
