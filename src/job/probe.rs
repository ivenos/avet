use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use super::deliver::format_duration;
use super::failure::{ATTEMPTS, Transient, is_transient};
use super::remux::first_video_pts;
use super::timing::parse_fps;
use crate::ffms2::PacketSize;
use crate::source;

/// Size and mtime are checked every 3 s: NFS caches attributes for `acregmin`, so a
/// shorter look at the size alone reads the same value twice.
/// `others_wait` leaves a growing file at once.
pub(super) fn wait_for_stable(path: &Path, stem: &str, others_wait: bool) -> Result<bool> {
    const TIMEOUT_SECS: u64 = 60;
    let interval_ms: u64 = std::env::var("AVET_STABLE_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);

    let missing = || {
        anyhow::Error::new(Transient)
            .context(format!("file is empty or missing: {}", path.display()))
    };

    // Two in a row, not one: rsync's delta pass and a stalled download both hold the size
    // still for longer than a single interval.
    const STABLE_SAMPLES: u32 = 2;

    let mut state = file_state(path);
    if state.0 == 0 {
        return Err(missing());
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(TIMEOUT_SECS);
    let mut waiting = None;
    let mut unchanged = 0;

    loop {
        std::thread::sleep(std::time::Duration::from_millis(interval_ms));
        if ATTEMPTS.stopping() {
            return Ok(false);
        }
        let next = file_state(path);
        // Moved away mid-wait it reads as (0, None) twice, which compares as stable.
        if next.0 == 0 {
            return Err(missing());
        }
        if next == state {
            unchanged += 1;
            if unchanged >= STABLE_SAMPLES {
                return copied(path, state, stem);
            }
        } else {
            if others_wait {
                return Ok(false);
            }
            unchanged = 0;
            if waiting.is_none() {
                tracing::info!("[{stem}] file is still being written - waiting...");
                waiting = Some(crate::status::doing("waiting for the copy to finish"));
            }
            state = next;
        }

        // A copy that takes its time is no failure, and must not be made to wait like one.
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
    }
}

type FileState = (u64, Option<std::time::SystemTime>);

/// Neither the mtime nor its age tells a stalled copy from a finished file: `rsync --partial` leaves 1970.
pub(super) fn copied(path: &Path, state: FileState, stem: &str) -> Result<bool> {
    static SEEN: Mutex<std::collections::BTreeMap<PathBuf, (FileState, Instant)>> =
        Mutex::new(std::collections::BTreeMap::new());
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    let Ok(Some(why)) = crate::container::unfinished(path) else {
        seen.remove(path);
        return Ok(true);
    };
    let since = match seen.get(path) {
        Some(&(then, since)) if then == state => since,
        _ => {
            seen.insert(path.to_path_buf(), (state, Instant::now()));
            Instant::now()
        }
    };
    let limit_ms: u64 = std::env::var("AVET_STALLED_COPY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3_600_000);
    let stalled = since.elapsed().as_millis() >= u128::from(limit_ms);
    let unchanged_for = format_duration(limit_ms / 1000);
    match why {
        crate::container::Unfinished::Zeros | crate::container::Unfinished::Gaps
            if stalled && crate::container::zeros_in_data(path).unwrap_or(false) =>
        {
            bail!(
                "{} {} where its data should be and hasn't changed for {unchanged_for}: finish the copy, or copy it again",
                path.display(),
                why.reason()
            )
        }
        crate::container::Unfinished::Zeros if stalled => {
            tracing::info!(
                "[{stem}] {} has ended in zeros for {unchanged_for} without changing - taken as finished",
                path.display()
            );
            Ok(true)
        }
        crate::container::Unfinished::Gaps if stalled => {
            tracing::info!(
                "[{stem}] {} has had gaps for {unchanged_for} without changing, all where its container allows zeros, as after a copy with --sparse - taken as finished",
                path.display()
            );
            Ok(true)
        }
        crate::container::Unfinished::Short if stalled => bail!(
            "{} ends before its container says and hasn't changed for {unchanged_for}: finish the copy, or remux what there is first",
            path.display()
        ),
        _ => {
            crate::scanner::report(format!(
                "[{stem}] {} {} - waiting for the copy to finish",
                path.display(),
                why.reason()
            ));
            Ok(false)
        }
    }
}

/// The pair that has to hold still for a copy to be done.
fn file_state(path: &Path) -> FileState {
    match std::fs::metadata(path) {
        Ok(m) => (m.len(), m.modified().ok()),
        Err(_) => (0, None),
    }
}

/// Cumulative source bytes by frame; empty when it cannot be trusted, which disables the
/// size cap for the whole job rather than silently for its tail.
pub(super) fn probe_source_byte_index(
    source: &Path,
    index: &Path,
    frames: u64,
    stem: &str,
) -> Result<Vec<u64>> {
    let noted = std::fs::read(source::packets_path(index))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Vec<PacketSize>>(&raw).ok());
    let packets = match noted {
        Some(packets) => packets,
        None => match probe_packets(source) {
            Ok(packets) => packets,
            Err(e) if is_transient(&e) => {
                return Err(e).context("probe the source's packet sizes");
            }
            Err(e) => {
                tracing::warn!(
                    "[{stem}] source packet-size probe failed: {e:#} - size cap disabled"
                );
                return Ok(Vec::new());
            }
        },
    };

    // An edit list marks the packets it hides.
    let shown: Vec<PacketSize> = packets.into_iter().filter(|p| !p.discarded).collect();
    if shown.len() as u64 != frames {
        tracing::warn!(
            "[{stem}] the source has {} video packets but {frames} frames - size cap disabled",
            shown.len()
        );
        return Ok(Vec::new());
    }

    match cumulative_packet_bytes(&shown) {
        Some(cum) => Ok(cum),
        None => {
            tracing::warn!(
                "[{stem}] only some of the source's video packets are timestamped - size cap disabled"
            );
            Ok(Vec::new())
        }
    }
}

fn probe_packets(source: &Path) -> Result<Vec<PacketSize>> {
    #[derive(serde::Deserialize)]
    struct Packets {
        #[serde(default)]
        packets: Vec<Packet>,
    }
    #[derive(serde::Deserialize)]
    struct Packet {
        #[serde(default)]
        size: Option<String>,
        #[serde(default)]
        pts: Option<i64>,
        #[serde(default)]
        flags: String,
    }
    let probe: Packets = crate::ext::ffprobe_json_with_timeout(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=size,pts,flags",
            "-of",
            "json",
        ],
        source,
        crate::ext::whole_file_timeout(source, 3600),
    )?;
    Ok(probe
        .packets
        .into_iter()
        .map(|p| PacketSize {
            pts: p.pts,
            size: p.size.and_then(|s| s.parse().ok()).unwrap_or(0),
            discarded: p.flags.contains('D'),
        })
        .collect())
}

fn cumulative_packet_bytes(packets: &[PacketSize]) -> Option<Vec<u64>> {
    let timestamped = packets.iter().filter(|p| p.pts.is_some()).count();
    if timestamped != 0 && timestamped * 2 <= packets.len() {
        return None;
    }

    let mut sorted: Vec<(i64, u64)> = packets
        .iter()
        .filter_map(|pk| Some((pk.pts?, pk.size)))
        .collect();
    sorted.sort_by_key(|&(pts, _)| pts);
    let mut sorted = sorted.into_iter().map(|(_, bytes)| bytes);

    let mut cum = Vec::with_capacity(packets.len() + 1);
    let mut acc = 0u64;
    cum.push(0);
    for pk in packets {
        acc += if pk.pts.is_some() {
            sorted.next().unwrap_or(0)
        } else {
            pk.size
        };
        cum.push(acc);
    }
    Some(cum)
}

/// What the video stream needs beyond its frames to play back where and how it did.
#[derive(Debug, PartialEq)]
pub(super) struct SourceVideo {
    pub(super) fps_num: u32,
    pub(super) fps_den: u32,
    pub(super) r_frame_rate: Option<(u32, u32)>,
    /// First frame after the container start, which ffmpeg rebases the audio to.
    pub(super) offset_ms: i64,
    /// mkvmerge reads a Matroska source's own tracks and chapters without that rebase.
    pub(super) matroska_start_ms: i64,
    pub(super) chapter_start_ms: i64,
    pub(super) sar: Option<(u32, u32)>,
    pub(super) container: String,
    pub(super) codec: String,
}

impl SourceVideo {
    pub(super) fn display_args(&self, width: u32, height: u32) -> Vec<String> {
        let mut args = Vec::new();
        if let Some((n, d)) = self.sar.filter(|&(n, d)| n > 0 && d > 0 && n != d) {
            let display_width = (u64::from(width) * u64::from(n) + u64::from(d) / 2) / u64::from(d);
            args.extend([
                "--display-dimensions".into(),
                format!("0:{display_width}x{height}"),
            ]);
        }
        args
    }
}

#[derive(serde::Deserialize)]
struct VideoProbe {
    streams: Vec<VideoProbeStream>,
    #[serde(default)]
    format: VideoProbeFormat,
}

#[derive(serde::Deserialize)]
struct VideoProbeStream {
    #[serde(default)]
    codec_name: String,
    avg_frame_rate: String,
    #[serde(default)]
    r_frame_rate: String,
    start_time: Option<String>,
    sample_aspect_ratio: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct VideoProbeFormat {
    #[serde(default)]
    format_name: String,
    start_time: Option<String>,
}

pub(super) fn probe_source_video(source: &Path) -> Result<SourceVideo> {
    let mut probe: VideoProbe = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,avg_frame_rate,r_frame_rate,start_time,sample_aspect_ratio",
            "-show_entries",
            "format=format_name,start_time",
            "-of",
            "json",
        ],
        source,
    )
    .context("probe the source video stream")?;
    // ffprobe gives a video that starts after the 5 to 7 s it reads the start of the container.
    if let Some(stream) = probe.streams.first_mut()
        && stream.start_time == probe.format.start_time
    {
        let start = |s: &String| s.parse::<f64>().ok();
        let first = first_video_pts(source)?;
        if first > stream.start_time.as_ref().and_then(start) {
            stream.start_time = first.map(|s| s.to_string());
        }
    }
    SourceVideo::from_probe(probe)
}

impl SourceVideo {
    fn from_probe(probe: VideoProbe) -> Result<Self> {
        let stream = probe
            .streams
            .into_iter()
            .next()
            .context("ffprobe found no video stream")?;
        // ffprobe leaves avg_frame_rate at 0/0 where it cannot average, e.g. a one-picture
        // MPEG-TS; r_frame_rate is its guess from the timestamps, for H.264 often the field rate.
        let (fps_num, fps_den) = parse_fps(&stream.avg_frame_rate)
            .or_else(|e| parse_fps(&stream.r_frame_rate).map_err(|_| e))
            .context("ffprobe reported no usable frame rate for the source")?;

        let ms = |t: Option<&str>| {
            t.and_then(|t| t.parse::<f64>().ok())
                .map(|s| (s * 1000.0).round() as i64)
        };
        let container_start = ms(probe.format.start_time.as_deref()).unwrap_or(0);
        let video_start = ms(stream.start_time.as_deref()).unwrap_or(container_start);
        let matroska = probe.format.format_name.contains("matroska");

        let sar = stream
            .sample_aspect_ratio
            .as_deref()
            .and_then(|r| r.split_once(':'))
            .and_then(|(n, d)| Some((n.parse().ok()?, d.parse().ok()?)));

        Ok(SourceVideo {
            fps_num,
            fps_den,
            r_frame_rate: parse_fps(&stream.r_frame_rate).ok(),
            offset_ms: (video_start - container_start).max(0),
            matroska_start_ms: if matroska { container_start } else { 0 },
            chapter_start_ms: if matroska {
                container_start
            } else {
                container_start.max(0)
            },
            sar,
            container: probe.format.format_name,
            codec: stream.codec_name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packets(json: &str) -> Vec<PacketSize> {
        let raw: serde_json::Value = serde_json::from_str(json).unwrap();
        raw["packets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| PacketSize {
                pts: p["pts"].as_i64(),
                size: p["size"].as_str().unwrap().parse().unwrap(),
                discarded: false,
            })
            .collect()
    }

    fn source_video(json: &str) -> SourceVideo {
        SourceVideo::from_probe(serde_json::from_str(json).unwrap()).unwrap()
    }

    #[test]
    fn a_source_that_disappears_mid_wait_is_transient() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("film.mkv");
        std::fs::write(&path, b"data").unwrap();

        let gone = path.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            std::fs::remove_file(&gone).unwrap();
        });

        let err = wait_for_stable(&path, "film", false).unwrap_err();
        assert!(is_transient(&err), "got: {err:#}");
    }

    #[test]
    fn the_size_cap_gives_up_on_a_partly_timestamped_source() {
        let ordered = packets(
            r#"{"packets": [{"size": "100", "pts": 3}, {"size": "10", "pts": 1}, {"size": "1", "pts": 2}]}"#,
        );
        assert_eq!(cumulative_packet_bytes(&ordered).unwrap(), [0, 10, 11, 111]);

        // No timestamps anywhere: decode order is all there is, and it is kept.
        let none = packets(r#"{"packets": [{"size": "100"}, {"size": "10"}]}"#);
        assert_eq!(cumulative_packet_bytes(&none).unwrap(), [0, 100, 110]);

        let mixed = packets(r#"{"packets": [{"size": "100"}, {"size": "10", "pts": 90000}]}"#);
        assert_eq!(cumulative_packet_bytes(&mixed), None);
    }

    #[test]
    fn a_few_packets_without_a_time_keep_their_decode_position_and_the_size_cap() {
        let few = packets(
            r#"{"packets": [{"size": "1", "pts": 0}, {"size": "2"}, {"size": "4", "pts": 30},
                            {"size": "8", "pts": 10}, {"size": "16", "pts": 20}]}"#,
        );
        assert_eq!(
            cumulative_packet_bytes(&few).unwrap(),
            [0, 1, 3, 11, 27, 31]
        );

        let most_missing =
            packets(r#"{"packets": [{"size": "1", "pts": 0}, {"size": "2"}, {"size": "4"}]}"#);
        assert_eq!(cumulative_packet_bytes(&most_missing), None);
    }

    #[test]
    fn stream_offsets_are_measured_from_the_container_start() {
        let ts = source_video(
            r#"{"streams": [{"avg_frame_rate": "25/1", "start_time": "1.721000"}],
            "format": {"format_name": "mpegts", "start_time": "1.400000"}}"#,
        );
        assert_eq!((ts.offset_ms, ts.matroska_start_ms), (321, 0));

        // mkvmerge keeps a Matroska source's own timeline, so its start has to be undone.
        let mkv = source_video(
            r#"{"streams": [{"avg_frame_rate": "24/1", "start_time": "5.300000"}],
            "format": {"format_name": "matroska,webm", "start_time": "5.000000"}}"#,
        );
        assert_eq!((mkv.offset_ms, mkv.matroska_start_ms), (300, 5000));

        let bare = source_video(r#"{"streams": [{"avg_frame_rate": "24000/1001"}]}"#);
        assert_eq!(
            (
                bare.fps_num,
                bare.fps_den,
                bare.offset_ms,
                bare.matroska_start_ms
            ),
            (24000, 1001, 0, 0)
        );
    }

    #[test]
    fn a_source_without_an_average_frame_rate_takes_r_frame_rate() {
        let one_picture =
            source_video(r#"{"streams": [{"avg_frame_rate": "0/0", "r_frame_rate": "25/1"}]}"#);
        assert_eq!((one_picture.fps_num, one_picture.fps_den), (25, 1));
    }

    #[test]
    fn the_aspect_ratio_becomes_an_mkvmerge_option() {
        let anamorphic = source_video(
            r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "64:45"}]}"#,
        );
        assert_eq!(
            anamorphic.display_args(720, 576),
            ["--display-dimensions", "0:1024x576"]
        );
        assert_eq!(
            anamorphic.display_args(360, 288),
            ["--display-dimensions", "0:512x288"]
        );

        let square = source_video(
            r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "1:1"}]}"#,
        );
        assert!(square.display_args(1920, 1080).is_empty());
        let unknown = source_video(
            r#"{"streams": [{"avg_frame_rate": "25/1", "sample_aspect_ratio": "0:1"}]}"#,
        );
        assert!(unknown.display_args(1920, 1080).is_empty());
    }
}
