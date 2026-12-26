use anyhow::{Result, bail};
use std::path::Path;
use std::sync::Mutex;

use crate::ext::external_bin;
use crate::source::Crop;

const SAMPLE_THREADS: &str = "2";

/// "crop=W:H:X:Y", or None if the frame has nothing to cut. Cached in the job's temp dir.
pub fn detect(
    source_file: &Path,
    duration_secs: f64,
    cache_path: &Path,
    stem: &str,
    (orig_w, orig_h): (u32, u32),
    keyframes: Option<Result<Option<Crop>>>,
) -> Result<Option<String>> {
    // Read as "no black bars", an unreadable cache would change the fingerprint and discard the chunks.
    match std::fs::read_to_string(cache_path) {
        Ok(cached) if cached.trim().is_empty() => {
            tracing::info!("[{stem}] auto-crop: no black bars (cached)");
            return Ok(None);
        }
        Ok(cached) => {
            let inside_frame = |c: Crop| (c.normalized(orig_w, orig_h) == Some(c)).then_some(c);
            if let Some(c) = Crop::from_str(cached.trim()).and_then(inside_frame) {
                tracing::info!("[{stem}] auto-crop: {} (cached)", c.to_filter());
                return Ok(Some(c.to_filter()));
            }
            tracing::warn!(
                "[{stem}] auto-crop: {} holds no crop of this source ({:?}) - measuring again",
                cache_path.display(),
                cached.trim()
            );
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(
            "[{stem}] auto-crop: cannot read {} ({e}) - measuring again",
            cache_path.display()
        ),
    }

    tracing::debug!("[{stem}] auto-crop: running cropdetect...");
    let _doing = crate::status::doing("detecting crop");

    // The keyframes of the whole file catch what the windows miss, such as a film's IMAX scenes.
    let windows =
        [5u64, 20, 40, 60, 80, 95].map(|pct| Some((duration_secs * pct as f64 / 100.0) as u64));
    let seeks: Vec<_> = std::iter::once(None)
        .filter(|_| keyframes.is_none())
        .chain(windows)
        .collect();
    let megapixels = f64::from(orig_w) * f64::from(orig_h) / 1_000_000.0;
    let at_once = samples_at_once(crate::workers::available_ram_gib(), megapixels, seeks.len());
    tracing::debug!("[{stem}] auto-crop: {at_once} cropdetect samples at once");
    let queue = Mutex::new(seeks.into_iter());
    let finished = Mutex::new(keyframes.map(Ok).into_iter().collect::<Vec<_>>());
    std::thread::scope(|s| {
        for _ in 0..at_once {
            s.spawn(|| {
                loop {
                    let Some(seek) = queue.lock().unwrap().next() else {
                        break;
                    };
                    let result = std::panic::catch_unwind(|| run_cropdetect(source_file, seek));
                    finished.lock().unwrap().push(result);
                }
            });
        }
    });
    let results = finished.into_inner().unwrap();

    let mut samples: Vec<Crop> = Vec::new();
    let mut failed = 0usize;
    let mut transient = false;
    let mut killed = false;
    for result in results {
        match result {
            Ok(Ok(Some(c))) => samples.push(c),
            Ok(Ok(None)) => {}
            Ok(Err(e)) => {
                failed += 1;
                transient |= e.downcast_ref::<crate::job::Transient>().is_some();
                killed |= e.downcast_ref::<crate::job::Killed>().is_some();
                tracing::warn!("[{stem}] cropdetect sample failed: {e:#}");
            }
            Err(_) => {
                failed += 1;
                tracing::warn!("[{stem}] cropdetect sample panicked");
            }
        }
    }

    // A failure is not evidence of "no black bars", and the crop is in the fingerprint.
    if transient {
        let err = anyhow::Error::new(crate::job::Transient);
        let err = if killed {
            err.context(crate::job::Killed)
        } else {
            err
        };
        return Err(err.context(format!("auto-crop: {failed} cropdetect sample(s) failed")));
    }
    if samples.is_empty() {
        if failed > 0 {
            bail!("auto-crop: all {failed} cropdetect samples failed");
        }
        tracing::warn!(
            "[{stem}] auto-crop: no sample produced a crop box - leaving the video as it is"
        );
        return Ok(None);
    }

    // Union, not majority: a narrower agreement cuts content only one sample saw.
    let union = samples
        .into_iter()
        .reduce(Crop::union)
        .and_then(|c| c.normalized(orig_w, orig_h));

    let (detected, mut cacheable) = classify(union, orig_w, orig_h);
    if !cacheable {
        tracing::warn!(
            "[{stem}] auto-crop: ignoring implausible {} for a {orig_w}x{orig_h} source",
            union.map(|c| c.to_filter()).unwrap_or_default()
        );
    }
    // A cached box outlives the retry that would measure the missing samples.
    if failed > 0 {
        tracing::warn!("[{stem}] auto-crop: {failed} sample(s) failed - measuring again next time");
        cacheable = false;
    }

    let result = detected.map(Crop::to_filter);
    if cacheable {
        cache_result(cache_path, result.as_deref().unwrap_or(""), stem);
    }

    match &result {
        Some(c) => tracing::info!("[{stem}] auto-crop: detected {c}"),
        None => tracing::info!("[{stem}] auto-crop: no black bars detected"),
    }

    Ok(result)
}

/// GiB at the peak of one cropdetect sample at SAMPLE_THREADS, plus a margin.
fn ram_per_sample(megapixels: f64) -> f64 {
    0.1 + megapixels * 0.06
}

/// As many of `samples` as fit the free memory, and one always runs.
fn samples_at_once(ram_gib: f64, megapixels: f64, samples: usize) -> usize {
    ((ram_gib / ram_per_sample(megapixels)).floor() as usize).clamp(1, samples)
}

/// `(crop, cacheable)`. cropdetect boxes what is not black, so an all-dark scene boxes
/// the only lit part; caching that would keep it for the whole film.
fn classify(union: Option<Crop>, src_w: u32, src_h: u32) -> (Option<Crop>, bool) {
    let src_area = u64::from(src_w) * u64::from(src_h);
    let area = |c: &Crop| u64::from(c.w) * u64::from(c.h);
    match union {
        Some(c) if area(&c) * 100 < src_area * 40 => (None, false),
        Some(c) if !is_bars(&c, src_w, src_h) => (None, false),
        Some(c) if area(&c) * 100 >= src_area * 99 => (None, true),
        other => (other, true),
    }
}

/// Bars sit roughly opposite each other; a box offset to one side is the lit part of a dark
/// scene. The margin is wide because a transfer's bars are often a few lines apart.
fn is_bars(c: &Crop, src_w: u32, src_h: u32) -> bool {
    let centered = |near: u32, far: u32, total: u32| {
        let slack = (total / 20).max(8);
        near.abs_diff(far) <= slack
    };
    centered(c.x, src_w.saturating_sub(c.x + c.w), src_w)
        && centered(c.y, src_h.saturating_sub(c.y + c.h), src_h)
}

pub fn keyframes(source_file: &Path) -> Result<Option<Crop>> {
    run_cropdetect(source_file, None)
}

/// The last box, which cropdetect accumulates: ten seconds from `seek_secs`, or every keyframe.
fn run_cropdetect(source_file: &Path, seek_secs: Option<u64>) -> Result<Option<Crop>> {
    let mut cmd = std::process::Command::new(external_bin("ffmpeg"));
    let timeout = match seek_secs {
        Some(seek) => {
            cmd.args(["-ss", &seek.to_string(), "-t", "10"]);
            300
        }
        None => {
            cmd.args(["-skip_frame", "nokey"]);
            crate::ext::whole_file_timeout(source_file, 1800)
        }
    };
    cmd.args(crate::ext::WITHOUT_FILM_GRAIN)
        // ffmpeg's own count follows the visible CPUs, not the container's quota, and each thread holds a frame.
        .args(["-threads", SAMPLE_THREADS])
        .arg("-i")
        .arg(source_file)
        // The track avet encodes; ffmpeg's own pick is by resolution.
        .args(["-map", "0:v:0"])
        // Below 1.0 ffmpeg scales the limit by the bit depth; round=16 would report
        // 640x352 for a clean 640x360 source.
        .args(["-vf", "cropdetect=0.094:2:0:skip=0", "-f", "null", "-"]);
    let what = seek_secs.map_or_else(
        || "ffmpeg cropdetect on the keyframes".to_string(),
        |s| format!("ffmpeg cropdetect at {s}s"),
    );
    let output = crate::ext::output_with_timeout(&mut cmd, timeout, &what)?;

    if !output.status.success() {
        return Err(crate::ext::tool_error(
            &what,
            output.status,
            &String::from_utf8_lossy(&output.stderr),
        ));
    }

    Ok(String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| {
            let pos = line.find("crop=")?;
            Crop::from_str(line[pos..].split_whitespace().next()?)
        })
        .next_back())
}

fn cache_result(path: &Path, content: &str, stem: &str) {
    if let Err(e) = crate::resume::write_atomic(path, content.as_bytes()) {
        tracing::warn!(
            "[{stem}] could not write crop cache {}: {e:#}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests;
