use anyhow::{Context, Result, bail};
use std::path::Path;

use crate::resume::SceneEntry;

/// Frames the index counts before the first one ffmpeg decodes, such as the open-GOP leftovers at
/// the start of a cut. The scene detector numbers its frames from after them.
pub(super) fn leading_frames(source: &Path, timestamps_ms: &[f64], gap: u64) -> Result<u64> {
    #[derive(serde::Deserialize)]
    struct Probe {
        #[serde(default)]
        frames: Vec<Frame>,
    }
    #[derive(serde::Deserialize)]
    struct Frame {
        best_effort_timestamp_time: Option<String>,
    }

    let packets = format!("%+#{}", gap + 100);
    let probe: Probe = crate::ext::ffprobe_json(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-read_intervals",
            &packets,
            "-show_entries",
            "frame=best_effort_timestamp_time",
            "-of",
            "json",
        ],
        source,
    )
    .context("probe the first decoded frame")?;
    let Some(first_ms) = probe
        .frames
        .first()
        .and_then(|f| f.best_effort_timestamp_time.as_deref()?.parse::<f64>().ok())
        .map(|s| s * 1000.0)
    else {
        return Ok(0);
    };
    Ok(frames_before_first_shown(timestamps_ms, first_ms))
}

/// ffmpeg's `-ss -c copy` into Matroska stamps the leading frames with the first shown one's time.
fn frames_before_first_shown(timestamps_ms: &[f64], first_ms: f64) -> u64 {
    let before = timestamps_ms
        .iter()
        .take_while(|&&t| t < first_ms - 0.5)
        .count();
    let same = timestamps_ms[before..]
        .iter()
        .take_while(|&&t| t <= first_ms + 0.5)
        .count();
    (before + same.saturating_sub(1)) as u64
}

#[derive(serde::Deserialize)]
pub(super) struct TsPacket {
    pub(super) pts_time: Option<String>,
}

impl TsPacket {
    fn pts(&self) -> Option<f64> {
        self.pts_time.as_deref()?.parse().ok()
    }
}

pub(super) fn transport_stream_packets(source: &Path) -> Result<Vec<TsPacket>> {
    #[derive(serde::Deserialize)]
    struct Probe {
        #[serde(default)]
        packets: Vec<TsPacket>,
    }

    let probe: Probe = crate::ext::ffprobe_json_with_timeout(
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time",
            "-of",
            "json",
        ],
        source,
        crate::ext::whole_file_timeout(source, 3600),
    )
    .context("probe the source's packet times")?;
    Ok(probe.packets)
}

pub(super) fn transport_stream_needs_copy(
    packets: &[TsPacket],
    ts: &[f64],
    fps_num: u32,
    fps_den: u32,
) -> bool {
    let times: Vec<f64> = packets.iter().filter_map(TsPacket::pts).collect();
    let frame_ms = 1000.0 * fps_den as f64 / fps_num as f64;
    stretched_transport_stream(ts, &times, frame_ms)
}

/// The index takes its time-jump threshold from an MPEG-TS's first two PTS, so a one-tick step makes every B-frame a jump.
fn stretched_transport_stream(ts: &[f64], packet_times_s: &[f64], frame_ms: f64) -> bool {
    let (Some(first), Some(last)) = (ts.first(), ts.last()) else {
        return false;
    };
    let constant_span_ms = ts.len().saturating_sub(1) as f64 * frame_ms;
    if spans_match(last - first, constant_span_ms, frame_ms) {
        return false;
    }
    let times = || packet_times_s.iter().copied();
    let packet_span_ms =
        (times().fold(f64::MIN, f64::max) - times().fold(f64::MAX, f64::min)) * 1000.0;
    packet_span_ms > 0.0 && !spans_match(last - first, packet_span_ms, frame_ms)
}

fn spans_match(span_ms: f64, wanted_ms: f64, frame_ms: f64) -> bool {
    (span_ms - wanted_ms).abs() <= (2.0 * frame_ms).max(wanted_ms * 0.005)
}

/// ffmpeg rebases audio to the container start; a stream starts at its key frame, which leading frames are shown before.
pub(super) fn shown_offset_ms(source: &Path, first_ms: f64) -> Result<i64> {
    #[derive(serde::Deserialize)]
    struct Probe {
        #[serde(default)]
        format: Format,
    }
    #[derive(serde::Deserialize, Default)]
    struct Format {
        start_time: Option<String>,
    }

    let probe: Probe = crate::ext::ffprobe_json(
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
    .context("probe the container start time")?;
    let start_s = probe
        .format
        .start_time
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    Ok((first_ms - start_s * 1000.0).round() as i64)
}

pub(super) fn shift_scenes(scenes: &mut [SceneEntry], by: u64) {
    for s in scenes {
        s.start_frame += by;
        s.end_frame += by;
    }
}

/// `total_frames` is summed from this list and `validate_output` checks the finished file
/// against that sum, so a gap between two chunks would pass as a complete encode.
pub(super) fn validate_scene_list(
    scenes: &[SceneEntry],
    first_frame: u64,
    frames: u64,
) -> Result<()> {
    let mut next = first_frame;
    for s in scenes {
        if s.end_frame < s.start_frame {
            bail!(
                "chunk {} ends at frame {} before its start {}",
                s.index,
                s.end_frame,
                s.start_frame
            );
        }
        if s.start_frame != next {
            bail!(
                "chunk {} starts at frame {}, but the one before it ended at {next}. The \
                 chunk list has a gap or an overlap - delete the job's temp dir to detect \
                 the scenes again.",
                s.index,
                s.start_frame
            );
        }
        next = s.end_frame + 1;
    }
    if next != frames {
        bail!(
            "the chunk list covers {next} frames, the source has {frames}. Delete the job's \
             temp dir to detect the scenes again."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(index: usize, start: u64, end: u64) -> SceneEntry {
        SceneEntry {
            index,
            start_frame: start,
            end_frame: end,
        }
    }

    #[test]
    fn leading_frames_with_the_time_of_the_first_shown_one_are_counted() {
        assert_eq!(
            frames_before_first_shown(&[104.0, 104.0, 104.0, 146.0, 187.0], 104.0),
            2
        );
        assert_eq!(
            frames_before_first_shown(&[0.0, 41.0, 83.0, 125.0, 166.0], 125.0),
            3
        );
        assert_eq!(frames_before_first_shown(&[0.0, 41.0, 83.0], 0.0), 0);
    }

    #[test]
    fn spans_match_within_two_frames_or_half_a_percent() {
        let frame_ms = 1000.0 / 24.0;
        assert!(spans_match(7_250.0 + 2.0 * frame_ms, 7_250.0, frame_ms));
        assert!(!spans_match(7_250.0 + 3.0 * frame_ms, 7_250.0, frame_ms));
        assert!(spans_match(100_490.0, 100_000.0, frame_ms));
        assert!(!spans_match(100_600.0, 100_000.0, frame_ms));
    }

    #[test]
    fn leading_frames_stay_out_of_the_first_chunk_and_every_cut_moves() {
        let mut scenes = vec![scene(0, 0, 24), scene(1, 25, 99), scene(2, 100, 324)];
        shift_scenes(&mut scenes, 6);
        let bounds: Vec<(u64, u64)> = scenes
            .iter()
            .map(|s| (s.start_frame, s.end_frame))
            .collect();
        assert_eq!(bounds, [(6, 30), (31, 105), (106, 330)]);
    }

    #[test]
    fn a_chunk_list_with_a_gap_is_refused_instead_of_encoded_short() {
        assert!(validate_scene_list(&[scene(0, 0, 99), scene(1, 100, 239)], 0, 240).is_ok());

        let gap = validate_scene_list(&[scene(0, 0, 99), scene(1, 120, 239)], 0, 240).unwrap_err();
        assert!(
            format!("{gap:#}").contains("gap or an overlap"),
            "got: {gap:#}"
        );

        let overlap =
            validate_scene_list(&[scene(0, 0, 99), scene(1, 90, 239)], 0, 240).unwrap_err();
        assert!(
            format!("{overlap:#}").contains("gap or an overlap"),
            "got: {overlap:#}"
        );

        assert!(validate_scene_list(&[scene(0, 1, 239)], 0, 240).is_err());
        assert!(validate_scene_list(&[scene(0, 0, 238)], 0, 240).is_err());
        assert!(validate_scene_list(&[scene(0, 0, 240)], 0, 240).is_err());
        assert!(validate_scene_list(&[], 0, 240).is_err());
    }

    #[test]
    fn a_chunk_list_may_start_after_the_leading_frames_it_was_told_about() {
        assert!(validate_scene_list(&[scene(0, 6, 99), scene(1, 100, 239)], 6, 240).is_ok());
        assert!(validate_scene_list(&[scene(0, 6, 99), scene(1, 100, 239)], 0, 240).is_err());
        assert!(validate_scene_list(&[scene(0, 0, 99), scene(1, 100, 239)], 6, 240).is_err());
    }
}
