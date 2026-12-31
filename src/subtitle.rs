use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::audio::Languages;
use crate::config::{SubtitleConfig, SubtitleKind, SubtitleMode};

const MATROSKA_SUBTITLES: &[&str] = &[
    "subrip",
    "text",
    "ass",
    "webvtt",
    "dvd_subtitle",
    "dvb_subtitle",
    "hdmv_pgs_subtitle",
    "hdmv_text_subtitle",
];

#[derive(Default)]
pub struct SubtitlePlan {
    pub extract: Vec<(usize, Option<&'static str>)>,
    /// Stream index and mkvmerge track ID.
    pub from_source: Vec<(usize, u64)>,
    pub titles: HashMap<usize, String>,
    pub keeps_ass: bool,
}

pub fn plan(source: &Path, config: &SubtitleConfig, stem: &str) -> Result<SubtitlePlan> {
    if config.mode == SubtitleMode::Strip {
        return Ok(SubtitlePlan::default());
    }

    #[derive(Deserialize)]
    struct Probe {
        streams: Vec<Stream>,
        #[serde(default)]
        format: Format,
    }
    #[derive(Deserialize, Default)]
    struct Format {
        #[serde(default)]
        format_name: String,
    }
    #[derive(Deserialize)]
    struct Stream {
        id: Option<String>,
        codec_type: Option<String>,
        codec_name: Option<String>,
        codec_tag_string: Option<String>,
        #[serde(default)]
        tags: Tags,
        #[serde(default)]
        disposition: Disposition,
    }
    #[derive(Deserialize, Default)]
    struct Tags {
        language: Option<String>,
        title: Option<String>,
        name: Option<String>,
    }
    #[derive(Deserialize, Default)]
    struct Disposition {
        #[serde(default)]
        forced: i32,
        #[serde(default)]
        hearing_impaired: i32,
        #[serde(default)]
        comment: i32,
    }

    let mut probe: Probe = crate::ext::ffprobe_json(
        &[
            crate::audio::STREAMS_ONLY,
            &[
                "-v",
                "error",
                "-show_entries",
                "stream=id,codec_type,codec_name,codec_tag_string:stream_tags=language,title,name:stream_disposition=forced,hearing_impaired,comment:format=format_name",
                "-of",
                "json",
            ],
        ]
        .concat(),
        source,
    )
    .context("probe subtitle streams")?;
    // ffmpeg takes WebVTT in an MP4 for data, and mkvmerge doesn't list it.
    for stream in &probe.streams {
        if stream.codec_tag_string.as_deref() == Some("wvtt") {
            tracing::warn!(
                "[{stem}] subtitle stream {} is WebVTT in an MP4, which ffmpeg and mkvmerge cannot read - skipped",
                stream.id.as_deref().unwrap_or("?")
            );
        }
    }
    probe
        .streams
        .retain(|s| s.codec_type.as_deref() == Some("subtitle"));
    let streams = probe.streams.len();
    // mkvmerge starts the tracks it takes from an MPEG-TS at its own zero, not at the container start.
    let transport_stream = probe.format.format_name == "mpegts";

    let selected = |language: Option<&str>| {
        crate::config::language_selected(&config.language_whitelist, language)
    };
    let left_out = |index: usize, language: Option<&str>| {
        tracing::info!(
            "[{stem}] subtitle track {index} ({}) left out by the language whitelist",
            language.unwrap_or("und")
        );
    };
    let skipped = |id: Option<&str>, codec: &str| {
        tracing::warn!(
            "[{stem}] subtitle stream {} ({codec}) cannot be stored in Matroska - skipped",
            id.unwrap_or("?")
        );
    };
    let mut plan = SubtitlePlan::default();
    let mut unsupported = Vec::new();
    let mut languages = Vec::new();
    let mut read = None;
    // ffmpeg has no name for the WebVTT tracks mkvmerge writes.
    let named = if config.title.is_some()
        && probe
            .streams
            .iter()
            .any(|s| s.codec_name.as_deref().is_none_or(|c| c == "unknown"))
    {
        identify(source, "subtitles")?
    } else {
        Vec::new()
    };
    for (index, stream) in probe.streams.into_iter().enumerate() {
        let title = stream.tags.title.as_deref().or(stream.tags.name.as_deref());
        let disposition = crate::title::Disposition {
            forced: stream.disposition.forced != 0,
            hearing_impaired: stream.disposition.hearing_impaired != 0,
            comment: stream.disposition.comment != 0,
            visual_impaired: false,
        };
        let flags = crate::title::flag_list(crate::title::Kind::Subtitles, disposition, title);
        if config.leave_out.contains(&SubtitleKind::Commentary)
            && flags.contains(&crate::title::COMMENTARY)
        {
            tracing::info!(
                "[{stem}] subtitle track {index} ({}) left out as commentary",
                stream.tags.language.as_deref().unwrap_or("und")
            );
            continue;
        }
        languages.push(stream.tags.language.clone().unwrap_or_else(|| "und".into()));
        let codec = stream.codec_name.unwrap_or_else(|| "unknown".into());
        let format = match codec.as_str() {
            "unknown" => same_track(&named, |t| t.number, index, stream.id.as_deref(), streams)
                .first()
                .map_or("unknown", |t| t.codec.as_str()),
            named => named,
        };
        if let Some(template) = &config.title {
            let written = match &route(&codec) {
                Route::ExtractWithFfmpeg(Some(convert)) => convert,
                _ => format,
            };
            let name = crate::title::expand(
                template,
                &[
                    ("format", &crate::title::subtitle_format(written)),
                    ("flags", &flags.join(", ")),
                    ("title", title.map(str::trim).unwrap_or_default()),
                ],
            );
            plan.titles.insert(index, name);
        } else if let Some(title) = title {
            plan.titles.insert(index, title.to_owned());
        }
        match route(&codec) {
            Route::ExtractWithFfmpeg(convert) => {
                let legacy = || Ok(Languages::cached(&mut read, source)?.legacy_subtitle(index));
                if crate::audio::language_selected(
                    &config.language_whitelist,
                    stream.tags.language.as_deref(),
                    legacy,
                )
                .with_context(|| {
                    format!("match subtitle stream {index} against the language whitelist")
                })? {
                    plan.keeps_ass |= is_ass(&codec);
                    plan.extract.push((index, convert));
                } else {
                    left_out(index, stream.tags.language.as_deref());
                }
            }
            Route::FromSourceWithMkvmerge if transport_stream => {
                skipped(stream.id.as_deref(), &codec);
            }
            Route::FromSourceWithMkvmerge => {
                unsupported.push((index, stream.id, codec));
            }
        }
    }
    if !unsupported.is_empty() {
        let tracks = identify(source, "subtitles")?;
        for (index, id, codec) in unsupported {
            let matched = same_track(&tracks, |t| t.number, index, id.as_deref(), streams);
            for track in &matched {
                if selected(track.language.as_deref()) {
                    plan.keeps_ass |= is_ass(&codec);
                    plan.from_source.push((index, track.id));
                } else {
                    left_out(index, track.language.as_deref());
                }
            }
            if matched.is_empty() {
                skipped(id.as_deref(), &codec);
            }
        }
    }

    if !config.language_whitelist.is_empty()
        && !languages.is_empty()
        && plan.extract.is_empty()
        && plan.from_source.is_empty()
        && !languages.iter().any(|l| selected(Some(l)))
    {
        tracing::warn!(
            "[{stem}] the language whitelist {:?} matched none of the subtitle tracks ({}) - all of them are left out",
            config.language_whitelist,
            languages.join(", ")
        );
    }
    Ok(plan)
}

/// By mkvmerge's track number where ffprobe reports a stream id. The matroska demuxer does not,
/// so there the Nth of `streams` streams is the Nth track, if mkvmerge lists as many.
pub fn same_track<'a, T>(
    tracks: &'a [T],
    number: impl Fn(&T) -> Option<u64>,
    index: usize,
    id: Option<&str>,
    streams: usize,
) -> Vec<&'a T> {
    match id.and_then(|id| u64::from_str_radix(id.trim_start_matches("0x"), 16).ok()) {
        Some(n) => tracks.iter().filter(|t| number(t) == Some(n)).collect(),
        None => tracks
            .get(index)
            .filter(|_| tracks.len() == streams)
            .into_iter()
            .collect(),
    }
}

fn is_ass(codec: &str) -> bool {
    matches!(codec, "ass" | "ssa")
}

pub fn is_text(codec: &str) -> bool {
    matches!(codec, "subrip" | "text" | "ass" | "webvtt" | "mov_text")
}

#[derive(Debug, PartialEq)]
enum Route {
    ExtractWithFfmpeg(Option<&'static str>),
    FromSourceWithMkvmerge,
}

fn route(codec: &str) -> Route {
    match codec {
        c if MATROSKA_SUBTITLES.contains(&c) => Route::ExtractWithFfmpeg(None),
        "mov_text" => Route::ExtractWithFfmpeg(Some("srt")),
        _ => Route::FromSourceWithMkvmerge,
    }
}

pub struct Identified {
    pub id: u64,
    pub codec: String,
    pub number: Option<u64>,
    pub language: Option<String>,
}

pub fn identify(source: &Path, track_type: &str) -> Result<Vec<Identified>> {
    let mut cmd = crate::ext::mkvmerge();
    cmd.args(["--identify", "--identification-format", "json"])
        .arg(source);
    let out = crate::ext::mkvmerge_output(&mut cmd, 300, "mkvmerge identify")?;

    #[derive(Deserialize)]
    struct Identify {
        tracks: Vec<Track>,
    }
    #[derive(Deserialize)]
    struct Track {
        id: u64,
        #[serde(default)]
        codec: String,
        #[serde(rename = "type")]
        track_type: String,
        #[serde(default)]
        properties: Properties,
    }
    #[derive(Deserialize, Default)]
    struct Properties {
        number: Option<u64>,
        language: Option<String>,
    }

    let identified: Identify =
        serde_json::from_slice(&out.stdout).context("parse mkvmerge identify output")?;

    Ok(identified
        .tracks
        .into_iter()
        .filter(|t| t.track_type == track_type)
        .map(|t| Identified {
            id: t.id,
            codec: t.codec.to_lowercase(),
            number: t.properties.number,
            language: t.properties.language,
        })
        .collect())
}

pub struct Captions {
    pub path: PathBuf,
    pub title: Option<String>,
    pub sync_ms: i64,
}

pub fn closed_captions(
    source: &Path,
    config: &SubtitleConfig,
    srt: &Path,
    sync_ms: i64,
    duration_secs: f64,
    stem: &str,
) -> Result<Option<Captions>> {
    if config.mode == SubtitleMode::Strip {
        return Ok(None);
    }
    if !srt.exists() {
        if !carries_captions(source, duration_secs).context("look for closed captions")? {
            return Ok(None);
        }
        let Some(path) = source.to_str() else {
            tracing::warn!(
                "[{stem}] the video carries closed captions, which ffmpeg cannot take from a file name that is not UTF-8 - left out"
            );
            return Ok(None);
        };
        extract_captions(path, srt, stem)?;
    }
    if std::fs::metadata(srt)?.len() == 0 {
        return Ok(None);
    }
    let title = config.title.as_ref().map(|template| {
        let disposition = crate::title::Disposition {
            hearing_impaired: true,
            ..Default::default()
        };
        let flags = crate::title::flags(crate::title::Kind::Subtitles, disposition, None);
        crate::title::expand(
            template,
            &[
                ("format", &crate::title::subtitle_format("subrip")),
                ("flags", &flags),
                ("title", ""),
            ],
        )
    });
    Ok(Some(Captions {
        path: srt.to_path_buf(),
        title,
        sync_ms,
    }))
}

fn carries_captions(source: &Path, duration_secs: f64) -> Result<bool> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        frames: Vec<Frame>,
    }
    #[derive(Deserialize)]
    struct Frame {
        #[serde(default)]
        side_data_list: Vec<SideData>,
    }
    #[derive(Deserialize)]
    struct SideData {
        #[serde(default)]
        side_data_type: String,
    }

    for share in [0.0, 0.2, 0.5, 0.8] {
        let interval = if share > 0.0 {
            format!("+{:.3}%+#300", duration_secs * share)
        } else {
            "%+#300".to_string()
        };
        let probe: Result<Probe> = crate::ext::ffprobe_json(
            &[
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-read_intervals",
                &interval,
                "-show_entries",
                "frame_side_data=side_data_type",
                "-of",
                "json",
            ],
            source,
        );
        let probe = match probe {
            Ok(p) => p,
            Err(e) if share == 0.0 || crate::job::is_transient(&e) => return Err(e),
            // ffprobe ends with an error on a demuxer that cannot seek.
            Err(_) => continue,
        };
        if probe
            .frames
            .iter()
            .flat_map(|f| &f.side_data_list)
            .any(|s| s.side_data_type == "ATSC A53 Part 4 Closed Captions")
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn extract_captions(source: &str, srt: &Path, stem: &str) -> Result<()> {
    let _doing = crate::status::doing("taking the closed captions from the video");
    let part = srt.with_extension("srt.part");
    let mut cmd = std::process::Command::new(crate::ext::external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i"])
        .arg(movie_with_captions(source))
        .args(["-map", "0:s", "-c:s", "srt", "-f", "srt"])
        .arg(&part);
    let out = crate::ext::output_with_timeout(
        &mut cmd,
        crate::ext::whole_file_timeout(Path::new(source), 3600),
        "ffmpeg taking the closed captions",
    )?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg taking the closed captions",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    let text =
        std::fs::read_to_string(&part).with_context(|| format!("read {}", part.display()))?;
    let _ = std::fs::remove_file(&part);
    let plain = plain_captions(&text);
    match plain.lines().filter(|l| l.contains(" --> ")).count() {
        0 => tracing::info!("[{stem}] the video carries closed-caption data, but no captions"),
        n => tracing::info!("[{stem}] {n} closed captions from the video: an SRT subtitle track"),
    }
    crate::resume::write_atomic(srt, plain.as_bytes())
}

/// ffmpeg reads a filter graph twice, the graph first and then the filter's options, and each removes a level of escaping.
fn movie_with_captions(path: &str) -> String {
    let escape = |text: &str, special: &str| {
        text.chars().fold(String::new(), |mut out, c| {
            if special.contains(c) {
                out.push('\\');
            }
            out.push(c);
            out
        })
    };
    let options = format!(
        "filename={}:s={}",
        escape(path, "\\':="),
        escape("v:0", "\\':=")
    );
    format!("movie={}[out0+subcc]", escape(&options, "\\'[],;"))
}

/// ffmpeg's caption decoder gives every caption a top-left anchor and a monospace font.
fn plain_captions(srt: &str) -> String {
    const FACE: &str = "<font face=\"Monospace\">";
    let mut text = srt.to_string();
    while let Some(start) = text.find(FACE) {
        let body = start + FACE.len();
        if let Some(close) = closing_font(&text[body..]) {
            text.replace_range(body + close..body + close + "</font>".len(), "");
        }
        text.replace_range(start..body, "");
    }
    while let Some(start) = text.find("{\\an") {
        match text[start..].find('}') {
            Some(end) => text.replace_range(start..start + end + 1, ""),
            None => break,
        }
    }
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn closing_font(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = 0;
    loop {
        let close = at + text[at..].find("</font>")?;
        match text[at..].find("<font").map(|i| at + i) {
            Some(open) if open < close => {
                depth += 1;
                at = open + "<font".len();
            }
            _ if depth == 0 => return Some(close),
            _ => {
                depth -= 1;
                at = close + "</font>".len();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_matroska_track_is_matched_by_position_because_ffprobe_reports_no_id() {
        let track = |id, number| Identified {
            id,
            codec: String::new(),
            number: Some(number),
            language: None,
        };
        let tracks = vec![track(2, 3), track(3, 4)];
        let matched = |index, id, streams| {
            same_track(&tracks, |t| t.number, index, id, streams)
                .iter()
                .map(|t| t.id)
                .collect::<Vec<_>>()
        };

        // MP4 and MPEG-TS: ffprobe prints the id, and the number decides.
        assert_eq!(matched(0, Some("0x4"), 2), [3]);
        assert_eq!(matched(1, Some("0x3"), 2), [2]);
        assert_eq!(matched(0, Some("0x4"), 3), [3]);

        // Matroska: no id at all, so the second subtitle stream is the second track.
        assert_eq!(matched(1, None, 2), [3]);
        assert_eq!(matched(0, None, 2), [2]);
        assert!(matched(2, None, 2).is_empty());

        // An id mkvmerge does not list stays unmatched rather than falling back.
        assert!(matched(0, Some("0x99"), 2).is_empty());
    }

    #[test]
    fn no_track_is_matched_by_position_when_the_tools_list_a_different_number() {
        let tracks = [
            Identified {
                id: 2,
                codec: String::new(),
                number: Some(3),
                language: None,
            },
            Identified {
                id: 3,
                codec: String::new(),
                number: Some(4),
                language: None,
            },
        ];
        assert!(same_track(&tracks, |t| t.number, 0, None, 3).is_empty());
        assert!(same_track(&tracks, |t| t.number, 1, None, 1).is_empty());
    }

    #[test]
    fn only_what_ffmpeg_can_write_into_matroska_is_extracted() {
        for codec in [
            "subrip",
            "ass",
            "webvtt",
            "dvd_subtitle",
            "hdmv_pgs_subtitle",
            "dvb_subtitle",
        ] {
            assert_eq!(
                route(codec),
                Route::ExtractWithFfmpeg(None),
                "{codec} should be extracted as it is"
            );
        }
        assert_eq!(route("mov_text"), Route::ExtractWithFfmpeg(Some("srt")));

        for codec in ["ttml", "dvb_teletext", "eia_608", "unknown"] {
            assert_eq!(
                route(codec),
                Route::FromSourceWithMkvmerge,
                "{codec} should go through mkvmerge"
            );
        }
    }

    #[test]
    fn a_file_name_reaches_the_movie_filter_through_both_levels_of_escaping() {
        assert_eq!(
            movie_with_captions(r"/in/a'b:c,d[e]f;g\h=i ü %s.ts"),
            r"movie=filename=/in/a\\\'b\\:c\,d\[e\]f\;g\\\\h\\=i ü %s.ts:s=v\\:0[out0+subcc]"
        );
    }

    #[test]
    fn captions_lose_the_top_left_anchor_and_monospace_font_and_keep_italics() {
        let decoded = "1\n00:00:00,934 --> 00:00:03,003\n<font face=\"Monospace\">{\\an7}(<i> chatter</i> )\n>> Safety first </font>\n\n";
        assert_eq!(
            plain_captions(decoded),
            "1\n00:00:00,934 --> 00:00:03,003\n(<i> chatter</i> )\n>> Safety first\n\n"
        );
    }

    #[test]
    fn a_caption_keeps_its_color() {
        let decoded = "1\n00:00:01,301 --> 00:00:03,303\n<font face=\"Monospace\">{\\an7}<font color=\"#00ff00\">HELLO </font>\nthere </font>\n\n2\n00:00:04,000 --> 00:00:05,000\n<font face=\"Monospace\">{\\an7}WORLD </font>\n\n";
        assert_eq!(
            plain_captions(decoded),
            "1\n00:00:01,301 --> 00:00:03,303\n<font color=\"#00ff00\">HELLO </font>\nthere\n\n2\n00:00:04,000 --> 00:00:05,000\nWORLD\n\n"
        );
    }
}
