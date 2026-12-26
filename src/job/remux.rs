use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

use super::failure::Transient;
use crate::resume::TempDir;
use crate::source::{OpenOpts, VideoSource};
use crate::{encode, source};

/// An index from another FFmpeg version no longer opens; indexing again keeps the chunks.
pub(super) fn open_indexed(video_file: &Path, index: &Path, stem: &str) -> Result<VideoSource> {
    if index.exists() {
        tracing::debug!("[{stem}] reusing existing index");
        match VideoSource::open(video_file, index, OpenOpts::default()) {
            Ok(vs) => return Ok(vs),
            Err(e) => {
                tracing::warn!("[{stem}] the existing index does not open - indexing again: {e:#}")
            }
        }
    }
    tracing::debug!("[{stem}] indexing");
    let _doing = crate::status::doing("indexing");
    source::write_index(video_file, index)?;
    tracing::debug!("[{stem}] indexing done");
    VideoSource::open(video_file, index, OpenOpts::default())
}

/// FFVship reads other frames of AVI video with B-frames, which has decode times only. With
/// timestamps generated into a Matroska copy it does not.
pub(super) fn frame_accurate_source(
    source: &Path,
    temp: &TempDir,
    stem: &str,
    copied: bool,
) -> Result<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
        #[serde(default)]
        format: Format,
    }
    #[derive(serde::Deserialize)]
    struct Stream {
        #[serde(default)]
        codec_name: String,
        #[serde(default)]
        has_b_frames: u32,
    }
    #[derive(serde::Deserialize, Default)]
    struct Format {
        #[serde(default)]
        format_name: String,
    }

    let probe: Probe = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,has_b_frames:format=format_name",
            "-of",
            "json",
        ],
        source,
    )
    .context("probe the container for B-frames")?;
    let Some(video) = probe.streams.first() else {
        return Ok(source.to_path_buf());
    };
    if probe.format.format_name != "avi" || video.has_b_frames == 0 {
        return Ok(source.to_path_buf());
    }
    if temp.remux_path.exists() {
        return Ok(temp.remux_path.clone());
    }

    tracing::info!("[{stem}] AVI with B-frames: working from a Matroska copy of the video");
    if copied && video.codec_name == "mpeg4" {
        let unpacked = unpack_b_frames(source, temp)?;
        let copy = matroska_copy(&unpacked, temp);
        let _ = std::fs::remove_file(&unpacked);
        return copy;
    }
    matroska_copy(source, temp)
}

/// Xvid and DivX can pack a B-frame into the packet before it, which Matroska has no times for.
fn unpack_b_frames(source: &Path, temp: &TempDir) -> Result<PathBuf> {
    let unpacked = temp.path.join("unpacked.avi");
    let mut cmd = std::process::Command::new(crate::ext::external_bin("ffmpeg"));
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(source)
        .args(["-map", "0:v:0", "-c", "copy"])
        .args(["-bsf:v", "mpeg4_unpack_bframes"])
        .arg(&unpacked);
    let out = crate::ext::output_with_timeout(
        &mut cmd,
        crate::ext::whole_file_timeout(source, 3600),
        "ffmpeg remux",
    )?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg remux",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    Ok(unpacked)
}

pub(super) fn matroska_copy(source: &Path, temp: &TempDir) -> Result<PathBuf> {
    let _doing = crate::status::doing("remuxing the video");
    let _ = std::fs::remove_file(&temp.index_path);
    let part = temp.remux_path.with_extension("mkv.part");
    let mut cmd = std::process::Command::new(crate::ext::external_bin("ffmpeg"));
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-fflags",
        "+genpts",
        "-i",
    ])
    .arg(source)
    // AVI and MPEG-TS have no default flag, which ffmpeg's Matroska muxer writes as "no".
    .args(["-map", "0:v:0", "-c", "copy", "-disposition:v:0", "default"])
    .args(["-f", "matroska"])
    .arg(&part);
    let out = crate::ext::output_with_timeout(
        &mut cmd,
        crate::ext::whole_file_timeout(source, 3600),
        "ffmpeg remux",
    )?;
    if !out.status.success() {
        return Err(crate::ext::tool_error(
            "ffmpeg remux",
            out.status,
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    std::fs::File::open(&part)
        .and_then(|f| f.sync_all())
        .and_then(|()| std::fs::rename(&part, &temp.remux_path))
        .with_context(|| format!("move {} to {}", part.display(), temp.remux_path.display()))?;
    Ok(temp.remux_path.clone())
}

/// mkvmerge's time zero for a copied FLV, MP4 edit list or wrapping MPEG-TS is not ffmpeg's,
/// which the audio and extracted subtitles are on.
pub(super) fn realign_copied_video(
    source: &Path,
    video: &Path,
    temp: &TempDir,
    stem: &str,
    from_tracks: Option<&[bool]>,
) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Format {
        #[serde(default)]
        format: FormatStart,
    }
    #[derive(serde::Deserialize, Default)]
    struct FormatStart {
        start_time: Option<String>,
    }

    let format: Format = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-show_entries",
            "format=start_time",
            "-of",
            "json",
        ],
        source,
    )
    .context("probe the source start time")?;
    let source_start = format
        .format
        .start_time
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let first = if video == source {
        first_video_pts(source)?
    } else {
        Some(avi_copy_start(video)?)
    };
    let (Some(first), Some(actual)) = (first, first_video_pts(&temp.mux_path)?) else {
        return Ok(());
    };
    // Can be negative: frames an MP4 edit list skips still play from the copied stream.
    let expected = first - source_start;
    let lead = (-expected).max(0.0);
    // mkvmerge drops what comes before a cut source's first key frame; of MPEG-2 it drops some frames and retimes the rest.
    let (expected, actual) = match (first_key_frame(source)?, first_key_frame(&temp.mux_path)?) {
        (Some((key, false)), Some((muxed_key, _))) => (key - source_start, muxed_key),
        _ => (expected, actual),
    };
    let video_ms = ((expected + lead - actual) * 1000.0).round() as i64;
    let others_ms = (lead * 1000.0).round() as i64;
    if video_ms.abs() <= 1 && others_ms == 0 {
        return Ok(());
    }
    tracing::info!(
        "[{stem}] mkvmerge retimed the copied video: moving it by {video_ms} ms and the other tracks by {others_ms} ms to keep the source's offsets"
    );

    let muxed = track_types(&temp.mux_path)?;
    let extracted = match from_tracks {
        None if temp.tracks_path.exists() => track_types(&temp.tracks_path)?.len(),
        _ => 0,
    };
    let videos = muxed.iter().take_while(|t| *t == "video").count();

    let realigned = temp.path.join("realigned.mkv");
    let mut cmd = crate::ext::mkvmerge();
    cmd.arg("-o").arg(&realigned);
    for id in 0..muxed.len() {
        let extracted_track = from_tracks.map_or(id >= videos && id < videos + extracted, |f| {
            f.get(id) == Some(&true)
        });
        let ms = if extracted_track { others_ms } else { video_ms };
        cmd.arg("--sync").arg(format!("{id}:{ms}"));
    }
    if others_ms != 0 && crate::audio::has_chapters(&temp.mux_path)? {
        cmd.arg("--chapter-sync").arg(others_ms.to_string());
    }
    cmd.arg(&temp.mux_path);
    crate::ext::mkvmerge_output(
        &mut cmd,
        crate::ext::whole_file_timeout(&temp.mux_path, 3600),
        "mkvmerge",
    )?;
    std::fs::rename(&realigned, &temp.mux_path).with_context(|| {
        format!(
            "move {} to {}",
            realigned.display(),
            temp.mux_path.display()
        )
    })
}

pub(super) fn first_video_pts(path: &Path) -> Result<Option<f64>> {
    Ok(first_video_times(path)?.first().copied())
}

/// ffprobe gives a video that starts late in an AVI the start of the container, its Matroska copy has the time.
pub(super) fn avi_copy_start(copy: &Path) -> Result<f64> {
    Ok(start_without_delay(&first_video_times(copy)?))
}

/// An AVI has decode times alone, so B-frames alone make the first frame of the copy one frame late.
fn start_without_delay(times: &[f64]) -> f64 {
    let mut steps: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    steps.sort_by(f64::total_cmp);
    let step = steps.get(steps.len() / 2).copied().unwrap_or(0.0);
    times
        .first()
        .copied()
        .filter(|first| *first > 1.5 * step)
        .unwrap_or(0.0)
}

/// The times of the first packets in order; AVI gives presentation times to B-frames alone.
fn first_video_times(path: &Path) -> Result<Vec<f64>> {
    #[derive(serde::Deserialize)]
    struct Packets {
        #[serde(default)]
        packets: Vec<Packet>,
    }
    #[derive(serde::Deserialize)]
    struct Packet {
        pts_time: Option<String>,
        dts_time: Option<String>,
    }

    let probe: Packets = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-read_intervals",
            "%+#32",
            "-show_entries",
            "packet=pts_time,dts_time",
            "-of",
            "json",
        ],
        path,
    )
    .with_context(|| format!("probe the first video timestamps of {}", path.display()))?;
    let shown = probe.packets.iter().all(|p| p.pts_time.is_some());
    let mut times: Vec<f64> = probe
        .packets
        .iter()
        .map(|p| if shown { &p.pts_time } else { &p.dts_time })
        .filter_map(|time| time.as_ref()?.parse().ok())
        .collect();
    times.sort_by(f64::total_cmp);
    Ok(times)
}

/// The time of the first key frame, and whether the video starts on it.
fn first_key_frame(path: &Path) -> Result<Option<(f64, bool)>> {
    #[derive(serde::Deserialize)]
    struct Packets {
        #[serde(default)]
        packets: Vec<Packet>,
    }
    #[derive(serde::Deserialize)]
    struct Packet {
        pts_time: Option<String>,
        #[serde(default)]
        flags: String,
    }

    let probe: Packets = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-read_intervals",
            "%+#1000",
            "-show_entries",
            "packet=pts_time,flags",
            "-of",
            "json",
        ],
        path,
    )
    .context("probe the first key frame")?;
    let key = |p: &Packet| p.flags.starts_with('K');
    let starts_on_key = probe.packets.first().is_some_and(key);
    Ok(probe
        .packets
        .iter()
        .find(|p| key(p))
        .and_then(|p| p.pts_time.as_deref()?.parse::<f64>().ok())
        .map(|t| (t, starts_on_key)))
}

pub(super) fn track_types(path: &Path) -> Result<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Identify {
        tracks: Vec<Track>,
    }
    #[derive(serde::Deserialize)]
    struct Track {
        #[serde(rename = "type")]
        track_type: String,
    }

    let mut cmd = crate::ext::mkvmerge();
    cmd.args(["--identify", "--identification-format", "json"])
        .arg(path);
    let out = crate::ext::mkvmerge_output(&mut cmd, 300, "mkvmerge identify")?;
    let identify: Identify =
        serde_json::from_slice(&out.stdout).context("parse mkvmerge identify output")?;
    Ok(identify.tracks.into_iter().map(|t| t.track_type).collect())
}

/// A copy that ends early at the same place twice is no read error.
pub(super) fn refuse_short_copy(source: &Path, temp: &TempDir) -> Result<()> {
    let marker = temp.path.join("short-copy");
    let Some((copied, expected)) = encode::copy_ends_early(&temp.mux_path, source)? else {
        return Ok(());
    };
    let short = format!("the copied video holds {copied:.1} of the source's {expected:.1} seconds");
    if std::fs::read_to_string(&marker).is_ok_and(|before| before == short) {
        let _ = std::fs::remove_file(&marker);
        bail!("{short}, twice in a row: mkvmerge can't read this file to its end, remux it first");
    }
    crate::resume::write_atomic(&marker, short.as_bytes()).context("note the short copy")?;
    Err(anyhow::anyhow!(short).context(Transient))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_late_video_of_an_avi_keeps_the_time_its_copy_starts_at() {
        assert_eq!(start_without_delay(&[0.042, 0.084, 0.125, 0.167]), 0.0);
        assert_eq!(start_without_delay(&[0.617, 0.658, 0.7, 0.742]), 0.617);
        assert_eq!(start_without_delay(&[]), 0.0);
    }
}
