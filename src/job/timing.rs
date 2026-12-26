use anyhow::{Context, Result, bail};
use std::path::Path;

/// ffmpeg writes a reduced frame rate into the Y4M it hands the encoder.
pub(super) fn reduced_rate(num: u32, den: u32) -> (u32, u32) {
    let (mut a, mut b) = (num, den);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    if a == 0 {
        (num, den)
    } else {
        (num / a, den / a)
    }
}

/// Frames per second over the time they play, when above the 60 that the supported sources allow.
pub(super) fn above_60_fps(ts: &[f64]) -> Option<f64> {
    let playing_ms: f64 = ts.windows(2).map(|w| w[1] - w[0]).sum();
    let fps = ts.len().saturating_sub(1) as f64 * 1000.0 / playing_ms;
    (playing_ms > 0.0 && fps > 60.5).then_some(fps)
}

/// Frames per second over the time they play, to a thousandth.
fn shown_rate(ts: &[f64]) -> Option<(u32, u32)> {
    let playing_ms = ts.last()? - ts.first()?;
    (playing_ms > 0.0).then(|| {
        let fps = ts.len().saturating_sub(1) as f64 * 1000.0 / playing_ms;
        ((fps * 1000.0).round() as u32, 1000)
    })
}

/// The rate the frames play at, where ffprobe's `avg_frame_rate` is a wrong one.
pub(super) fn corrected_rate(
    fps_num: u32,
    fps_den: u32,
    counts_fields: bool,
    ts: &[f64],
) -> Option<(u32, u32)> {
    let stated = fps_num as f64 / fps_den as f64;
    // ffmpeg's AVI muxer states a 1 ms frame duration for a copy of variable frame rate video, and
    // ffprobe counts the packets of an MP4, which can hold one per field.
    shown_rate(ts).filter(|&(num, den)| {
        stated > 60.5 || counts_fields && stated > 1.01 * num as f64 / den as f64
    })
}

/// Rebased to 0, or None while every frame is within half a frame of the encoder's rate.
pub(super) fn vfr_timestamps(
    ts: &[f64],
    fps_num: u32,
    fps_den: u32,
    stem: &str,
) -> Option<Vec<f64>> {
    let first = *ts.first()?;
    if fits_rate(ts, fps_num, fps_den) {
        return None;
    }
    let rebased: Vec<f64> = ts.iter().map(|t| t - first).collect();
    if rebased.windows(2).any(|w| w[1] < w[0]) {
        tracing::warn!(
            "[{stem}] source timestamps are not increasing - using a constant frame rate"
        );
        return None;
    }
    let mut last = f64::NEG_INFINITY;
    Some(
        rebased
            .into_iter()
            .map(|t| {
                last = if t > last { t } else { last + 1.0 };
                last
            })
            .collect(),
    )
}

fn fits_rate(ts: &[f64], fps_num: u32, fps_den: u32) -> bool {
    let Some(&first) = ts.first() else {
        return true;
    };
    let frame_ms = 1000.0 * fps_den as f64 / fps_num as f64;
    ts.iter()
        .enumerate()
        .all(|(i, t)| (t - first - i as f64 * frame_ms).abs() <= frame_ms / 2.0)
}

/// Runs of soft telecine's three and two fields per frame, from and to a frame of three, which only film has.
pub(super) fn pulldown_runs(ts: &[f64]) -> Vec<(usize, usize)> {
    const MIN_FRAMES: usize = 8;
    let d: Vec<f64> = ts.windows(2).map(|w| w[1] - w[0]).collect();
    let three_to_two = |a: f64, b: f64| {
        let (long, short) = if a > b { (a, b) } else { (b, a) };
        short > 0.0 && (long / short - 1.5).abs() < 0.1
    };
    let mut runs = Vec::new();
    let mut first = 0;
    while first + 1 < d.len() {
        let mut last = first;
        while last + 1 < d.len()
            && three_to_two(d[last], d[last + 1])
            && (last == first || (d[last + 1] - d[last - 1]).abs() <= 0.1 * d[last - 1])
        {
            last += 1;
        }
        if last > first {
            let start = if d[first] < d[first + 1] {
                first + 1
            } else {
                first
            };
            let end = if d[last] < d[last - 1] {
                last - 1
            } else {
                last
            };
            if end + 1 >= start + MIN_FRAMES {
                runs.push((start, end));
            }
        }
        first = last + 1;
    }
    runs
}

pub(super) fn even_out(ts: &mut [f64], runs: &[(usize, usize)]) {
    for &(first, last) in runs {
        let n = last + 1 - first;
        let (start, end) = (ts[first], ts[last + 1]);
        for m in 1..n {
            ts[first + m] = start + (end - start) * m as f64 / n as f64;
        }
    }
}

/// The film's rate, when every frame of the video fits it once the runs are evened out.
pub(super) fn film_rate(ts: &[f64], runs: &[(usize, usize)]) -> Option<(u32, u32)> {
    let fields: usize = runs
        .iter()
        .map(|&(first, last)| 5 * ((last - first) / 2) + 3)
        .sum();
    let span: f64 = runs
        .iter()
        .map(|&(first, last)| ts[last + 1] - ts[first])
        .sum();
    let frame_ms = 2.5 * span / fields as f64;
    let off = |&(num, den): &(u32, u32)| (1000.0 * den as f64 / num as f64 - frame_ms).abs();
    let (num, den) = [(24000, 1001), (24, 1)]
        .into_iter()
        .min_by(|a, b| off(a).total_cmp(&off(b)))
        .filter(|rate| off(rate) < 0.005 * frame_ms)?;
    let mut even = ts.to_vec();
    even_out(&mut even, runs);
    fits_rate(&even, num, den).then_some((num, den))
}

/// An MP4's avg_frame_rate is its frames over its duration, which a dropped frame lowers; Matroska rounds steps to whole ms.
pub(super) fn header_rate(
    ts: &[f64],
    steps_at: Option<(u32, u32)>,
    average: (u32, u32),
) -> (u32, u32) {
    steps_at
        .filter(|&(num, den)| {
            let frame_ms = 1000.0 * den as f64 / num as f64;
            let fitting = ts
                .windows(2)
                .filter(|w| (w[1] - w[0] - frame_ms).abs() <= 1.0)
                .count();
            2 * fitting > ts.len().saturating_sub(1)
        })
        .unwrap_or(average)
}

/// mkvmerge rounds the default duration it takes from a timestamps file to whole milliseconds.
pub(super) fn set_default_duration(path: &Path, (num, den): (u32, u32)) -> Result<()> {
    let ns = (1_000_000_000 * u64::from(den) + u64::from(num) / 2) / u64::from(num);
    let mut cmd = crate::ext::mkvpropedit();
    cmd.arg(path)
        .args(["--edit", "track:v1", "--set"])
        .arg(format!("default-duration={ns}"));
    crate::ext::mkvmerge_output(&mut cmd, 300, "mkvpropedit")?;
    Ok(())
}

pub(super) fn write_timestamps(path: &Path, ts: &[f64], offset_ms: i64) -> Result<()> {
    use std::fmt::Write;
    let mut text = String::from("# timestamp format v2\n");
    for t in ts {
        let _ = writeln!(text, "{:.3}", t + offset_ms as f64);
    }
    crate::resume::write_atomic(path, text.as_bytes())
}

pub(super) fn parse_fps(rate: &str) -> Result<(u32, u32)> {
    if let Some((n, d)) = rate.split_once('/') {
        let n: u32 = n.trim().parse().context("parse fps numerator")?;
        let d: u32 = d.trim().parse().context("parse fps denominator")?;
        if d > 0 && n > 0 {
            Ok((n, d))
        } else {
            bail!("invalid fps: {n}/{d}")
        }
    } else {
        let n: u32 = rate.trim().parse().context("parse fps")?;
        if n > 0 {
            Ok((n, 1))
        } else {
            bail!("invalid fps: {n}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frame times in whole milliseconds, as Matroska stores them, from fields per frame at 60000/1001 fields.
    fn shown_for(fields: impl IntoIterator<Item = u32>) -> Vec<f64> {
        let mut t = 0;
        let mut ts = Vec::new();
        for f in fields {
            ts.push((t as f64 * 1001.0 / 60.0).round());
            t += f;
        }
        ts
    }

    fn pulldown(frames: usize) -> impl Iterator<Item = u32> {
        [3, 2].into_iter().cycle().take(frames)
    }

    #[test]
    fn only_timestamps_that_drift_from_the_frame_rate_are_kept() {
        // 23.976 fps in a millisecond timebase: rounding, not a variable rate.
        let cfr: Vec<f64> = (0..10_000)
            .map(|i| (i as f64 * 1001.0 / 24.0).round() + 80.0)
            .collect();
        assert_eq!(vfr_timestamps(&cfr, 24000, 1001, "t"), None);

        let vfr: Vec<f64> = (0..30)
            .map(|i| i as f64 * 1000.0 / 30.0)
            .chain((0..60).map(|i| 1000.0 + i as f64 * 1000.0 / 60.0))
            .map(|t| t + 500.0)
            .collect();
        let kept = vfr_timestamps(&vfr, 45, 1, "t").expect("variable rate not detected");
        assert_eq!(kept[0], 0.0);
        assert!((kept[30] - 1000.0).abs() < 1e-9);

        let mut backwards = vfr.clone();
        backwards.swap(40, 41);
        assert_eq!(vfr_timestamps(&backwards, 45, 1, "t"), None);
        assert_eq!(vfr_timestamps(&[], 24, 1, "t"), None);
    }

    #[test]
    fn the_track_header_takes_the_rate_most_frames_step_at() {
        let at = |fps: f64, frames: usize| -> Vec<f64> {
            (0..frames).map(|i| i as f64 * 1000.0 / fps).collect()
        };
        let mut dropped = at(24000.0 / 1001.0, 144);
        dropped.remove(100);
        let mp4_average = (691200, 29029);
        assert_eq!(
            header_rate(&dropped, Some((24000, 1001)), mp4_average),
            (24000, 1001)
        );
        let whole_ms: Vec<f64> = dropped.iter().map(|t| t.round()).collect();
        assert_eq!(
            header_rate(&whole_ms, Some((24000, 1001)), mp4_average),
            (24000, 1001)
        );
        assert_eq!(header_rate(&dropped, None, mp4_average), mp4_average);

        let field_rate = Some((50, 1));
        assert_eq!(header_rate(&at(25.0, 100), field_rate, (25, 1)), (25, 1));
        let half_at_60: Vec<f64> = at(30.0, 60)
            .into_iter()
            .chain(at(60.0, 60).into_iter().map(|t| t + 2000.0))
            .collect();
        assert_eq!(header_rate(&half_at_60, Some((60, 1)), (40, 1)), (40, 1));
        assert_eq!(header_rate(&[], Some((24, 1)), (25, 1)), (25, 1));
    }

    #[test]
    fn only_more_than_60_frames_per_second_over_the_time_they_play_is_refused() {
        let at = |fps: f64, frames: usize| -> Vec<f64> {
            (0..frames).map(|i| i as f64 * 1000.0 / fps).collect()
        };
        assert_eq!(above_60_fps(&at(60000.0 / 1001.0, 600)), None);
        assert_eq!(above_60_fps(&at(60.0, 600)), None);
        assert_eq!(above_60_fps(&at(60.4, 600)), None);
        let refused =
            |ts: &[f64], fps: f64| above_60_fps(ts).is_some_and(|f| (f - fps).abs() < 1e-6);
        assert!(refused(&at(60.6, 600), 60.6));
        assert!(refused(&at(120.0, 24), 120.0));
        assert!(refused(&at(120000.0 / 1001.0, 1199), 120000.0 / 1001.0));

        let every_fifth_of_119_88: Vec<f64> =
            (0..240).map(|i| (5 * i) as f64 * 1001.0 / 120.0).collect();
        assert_eq!(above_60_fps(&every_fifth_of_119_88), None);
        let burst_in_slower_video: Vec<f64> = at(24.0, 48)
            .into_iter()
            .chain(at(90.0, 180).into_iter().map(|t| t + 2000.0))
            .collect();
        assert_eq!(above_60_fps(&burst_in_slower_video), None);

        assert_eq!(above_60_fps(&[]), None);
        assert_eq!(above_60_fps(&[40.0]), None);
        assert_eq!(above_60_fps(&[40.0, 40.0, 40.0]), None);
    }

    #[test]
    fn a_repeated_timestamp_is_raised_and_the_variable_rate_stays() {
        let mut vfr: Vec<f64> = (0..30)
            .map(|i| i as f64 * 1000.0 / 30.0)
            .chain((0..60).map(|i| 1000.0 + i as f64 * 1000.0 / 60.0))
            .collect();
        vfr[50] = vfr[49];
        let kept = vfr_timestamps(&vfr, 45, 1, "t")
            .expect("a repeated value fell back to a constant rate");
        assert_eq!(kept.len(), vfr.len());
        assert_eq!(kept[50], vfr[49] + 1.0);
        assert_eq!(kept[51], vfr[51]);
        assert!(kept.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn a_run_of_repeats_pushes_on_only_as_far_as_it_has_to() {
        let ts = [0.0, 100.0, 100.0, 100.0, 101.5, 300.0, 400.0];
        assert_eq!(
            vfr_timestamps(&ts, 24, 1, "t").expect("variable rate not detected"),
            [0.0, 100.0, 101.0, 102.0, 103.0, 300.0, 400.0]
        );
    }

    #[test]
    fn a_rate_that_counts_the_fields_of_an_mp4_is_corrected() {
        let ts: Vec<f64> = (0..250).map(|n| n as f64 * 40.0).collect();
        assert_eq!(corrected_rate(50, 1, true, &ts), Some((25_000, 1000)));
        assert_eq!(corrected_rate(25, 1, true, &ts), None);
        assert_eq!(corrected_rate(50, 1, false, &ts), None);
        assert_eq!(corrected_rate(1000, 1, false, &ts), Some((25_000, 1000)));
    }

    #[test]
    fn soft_telecine_film_plays_at_23_976_fps() {
        let ts = shown_for(pulldown(240));
        let runs = pulldown_runs(&ts);
        assert_eq!(runs, [(0, 238)]);
        assert_eq!(film_rate(&ts, &runs), Some((24000, 1001)));

        let at_60: Vec<f64> = shown_for(pulldown(240))
            .iter()
            .map(|t| t * 1000.0 / 1001.0)
            .collect();
        assert_eq!(film_rate(&at_60, &pulldown_runs(&at_60)), Some((24, 1)));
    }

    #[test]
    fn film_between_video_gets_even_times_and_the_video_keeps_its_own() {
        let ts = shown_for([2; 30].into_iter().chain(pulldown(101)).chain([2; 60]));
        let runs = pulldown_runs(&ts);
        assert_eq!(runs, [(30, 130)]);
        assert_eq!(film_rate(&ts, &runs), None);

        let mut even = ts.clone();
        even_out(&mut even, &runs);
        assert_eq!(even[..=30], ts[..=30]);
        assert_eq!(even[131..], ts[131..]);
        let film = (ts[131] - ts[30]) / 101.0;
        assert!((film - 1001.0 / 24.0).abs() < 0.2, "{film}");
        assert!(
            even[30..=131]
                .windows(2)
                .all(|w| (w[1] - w[0] - film).abs() < 1e-9)
        );
    }

    #[test]
    fn a_run_starts_and_ends_on_three_fields_and_needs_eight_frames() {
        let ts = shown_for(
            [2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2]
                .into_iter()
                .chain([2; 10])
                .chain([3, 2, 3, 2, 3, 2])
                .chain([2; 10]),
        );
        assert_eq!(pulldown_runs(&ts), [(1, 9)]);
    }

    #[test]
    fn steady_and_variable_rates_without_the_pattern_are_no_pulldown() {
        let ntsc: Vec<f64> = (0..500)
            .map(|i| (i as f64 * 1001.0 / 24.0).round())
            .collect();
        let field_rate = shown_for([2; 500]);
        let doubled = shown_for([1; 100].into_iter().chain([2; 100]));
        let dropped = shown_for([2; 50].into_iter().chain([4]).chain([2; 50]));
        for ts in [ntsc, field_rate, doubled, dropped] {
            assert!(pulldown_runs(&ts).is_empty());
        }
    }

    #[test]
    fn the_encoder_rate_is_a_reduced_fraction() {
        assert_eq!(reduced_rate(300, 2), (150, 1));
        assert_eq!(reduced_rate(1000, 4), (250, 1));
        assert_eq!(reduced_rate(240_000, 2002), (120_000, 1001));
        assert_eq!(reduced_rate(24_000, 1001), (24_000, 1001));
        assert_eq!(reduced_rate(25, 1), (25, 1));
    }
}
